use serde_json::{Value, json};
use std::time::Duration;

const MAX_TOKENS: u32 = 4096;
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Credits,
    Auth,
    RateLimit,
    Server,
    Network,
    BadRequest,
}

impl ErrorKind {
    /// Credits and auth problems will not fix themselves during this process.
    pub fn is_permanent(self) -> bool {
        matches!(self, ErrorKind::Credits | ErrorKind::Auth)
    }

    pub fn should_failover(self) -> bool {
        self != ErrorKind::BadRequest
    }

    pub fn label(self) -> &'static str {
        match self {
            ErrorKind::Credits => "out of credits",
            ErrorKind::Auth => "bad or unauthorised key",
            ErrorKind::RateLimit => "rate limited",
            ErrorKind::Server => "server error",
            ErrorKind::Network => "unreachable or timed out",
            ErrorKind::BadRequest => "bad request",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CallError {
    pub kind: ErrorKind,
    pub msg: String,
}

impl CallError {
    pub fn new(kind: ErrorKind, msg: impl Into<String>) -> Self {
        Self { kind, msg: msg.into() }
    }
}

pub(crate) trait Provider {
    fn name(&self) -> &str;
    fn call(&self, system: &str, user: &str) -> Result<String, CallError>;
}

const CREDIT_WORDS: [&str; 5] = ["credit", "quota", "billing", "insufficient", "balance"];

pub(crate) fn classify(status: u16, body: &str) -> ErrorKind {
    let lower = body.to_lowercase();
    match status {
        401 | 403 => ErrorKind::Auth,
        402 => ErrorKind::Credits,
        _ if CREDIT_WORDS.iter().any(|w| lower.contains(w)) => ErrorKind::Credits,
        429 => ErrorKind::RateLimit,
        500..=599 => ErrorKind::Server,
        _ => ErrorKind::BadRequest,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    Anthropic,
    OpenAi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spec {
    pub name: &'static str,
    pub shape: Shape,
    pub url: String,
    pub key: Option<String>,
    pub model: String,
}

pub(crate) struct HttpProvider {
    spec: Spec,
    client: reqwest::blocking::Client,
}

impl HttpProvider {
    pub fn new(spec: Spec) -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { spec, client })
    }

    fn request(&self, system: &str, user: &str) -> reqwest::blocking::RequestBuilder {
        let post = self.client.post(&self.spec.url);
        match (self.spec.shape, &self.spec.key) {
            (Shape::Anthropic, key) => post
                .header("x-api-key", key.as_deref().unwrap_or_default())
                .header("anthropic-version", "2023-06-01")
                .json(&anthropic_body(&self.spec.model, system, user)),
            (Shape::OpenAi, Some(key)) => post
                .bearer_auth(key)
                .json(&openai_body(&self.spec.model, system, user)),
            (Shape::OpenAi, None) => post.json(&openai_body(&self.spec.model, system, user)),
        }
    }
}

impl Provider for HttpProvider {
    fn name(&self) -> &str {
        self.spec.name
    }

    /// Every error message leaves through here with the key scrubbed out, so a proxy or
    /// server that echoes request headers back cannot leak it onto the screen.
    fn call(&self, system: &str, user: &str) -> Result<String, CallError> {
        self.call_raw(system, user).map_err(|e| CallError::new(e.kind, redact(&e.msg, self.spec.key.as_deref())))
    }
}

/// Replaces every occurrence of the key in `text`.
pub(crate) fn redact(text: &str, key: Option<&str>) -> String {
    match key {
        Some(k) if !k.is_empty() => text.replace(k, "[redacted key]"),
        _ => text.to_string(),
    }
}

impl HttpProvider {
    fn call_raw(&self, system: &str, user: &str) -> Result<String, CallError> {
        let response = self
            .request(system, user)
            .send()
            .map_err(|e| CallError::new(ErrorKind::Network, e.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|e| CallError::new(ErrorKind::Network, e.to_string()))?;
        if !(200..300).contains(&status) {
            let kind = classify(status, &body);
            return Err(CallError::new(kind, format!("HTTP {status}: {}", short(&body))));
        }
        let extract = match self.spec.shape {
            Shape::Anthropic => extract_anthropic,
            Shape::OpenAi => extract_openai,
        };
        extract(&body).map_err(|e| CallError::new(ErrorKind::Server, e))
    }
}

fn short(body: &str) -> String {
    body.chars().take(300).collect()
}

fn anthropic_body(model: &str, system: &str, user: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "system": system,
        "messages": [{"role": "user", "content": user}],
    })
}

fn openai_body(model: &str, system: &str, user: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    })
}

pub(crate) fn extract_anthropic(body: &str) -> Result<String, String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("invalid JSON reply: {e}"))?;
    let blocks = json["content"].as_array().ok_or("reply has no content")?;
    let text: String = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    non_empty(text)
}

pub(crate) fn extract_openai(body: &str) -> Result<String, String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("invalid JSON reply: {e}"))?;
    let text = json["choices"][0]["message"]["content"]
        .as_str()
        .ok_or("reply has no choices[0].message.content")?;
    non_empty(text.to_string())
}

fn non_empty(text: String) -> Result<String, String> {
    if text.trim().is_empty() {
        Err("reply text was empty".into())
    } else {
        Ok(text)
    }
}

pub(crate) type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn get(env: Env, key: &str) -> Option<String> {
    env(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn base(env: Env, key: &str, default: &str) -> String {
    get(env, key).unwrap_or_else(|| default.to_string()).trim_end_matches('/').to_string()
}

pub(crate) fn configured_spec(env: Env, name: &str) -> Result<Option<Spec>, String> {
    match name {
        "anthropic" => Ok(get(env, "ANTHROPIC_API_KEY").map(|key| Spec {
            name: "anthropic",
            shape: Shape::Anthropic,
            url: format!("{}/v1/messages", base(env, "ANTHROPIC_BASE_URL", "https://api.anthropic.com")),
            key: Some(key),
            model: get(env, "ANTHROPIC_MODEL").unwrap_or_else(|| "claude-sonnet-5-5".into()),
        })),
        "openai" => match (get(env, "OPENAI_API_KEY"), get(env, "OPENAI_MODEL")) {
            (Some(key), Some(model)) => Ok(Some(Spec {
                name: "openai",
                shape: Shape::OpenAi,
                url: chat_url(&base(env, "OPENAI_BASE_URL", "https://api.openai.com/v1")),
                key: Some(key),
                model,
            })),
            (Some(_), None) => Err("openai: OPENAI_API_KEY is set but OPENAI_MODEL is not".into()),
            _ => Ok(None),
        },
        "deepseek" => Ok(get(env, "DEEPSEEK_API_KEY").map(|key| Spec {
            name: "deepseek",
            shape: Shape::OpenAi,
            url: chat_url(&base(env, "DEEPSEEK_BASE_URL", "https://api.deepseek.com")),
            key: Some(key),
            model: get(env, "DEEPSEEK_MODEL").unwrap_or_else(|| "deepseek-chat".into()),
        })),
        "local" => Ok(get(env, "LOCAL_BASE_URL").map(|url| Spec {
            name: "local",
            shape: Shape::OpenAi,
            url: chat_url(url.trim_end_matches('/')),
            key: None,
            model: get(env, "LOCAL_MODEL").unwrap_or_else(|| "local".into()),
        })),
        other => Err(format!("unknown provider '{other}' in LLM_ORDER")),
    }
}

fn chat_url(base: &str) -> String {
    format!("{base}/chat/completions")
}

pub(crate) const DEFAULT_ORDER: &str = "anthropic,openai,deepseek,local";

/// Configured specs in priority order, plus notes about misconfigured providers.
pub(crate) fn specs_from_env(env: Env) -> (Vec<Spec>, Vec<String>) {
    let order = get(env, "LLM_ORDER").unwrap_or_else(|| DEFAULT_ORDER.to_string());
    let mut specs: Vec<Spec> = Vec::new();
    let mut notes = Vec::new();
    for name in order.split(',').map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()) {
        match configured_spec(env, &name) {
            Ok(Some(spec)) if !specs.iter().any(|s| s.name == spec.name) => specs.push(spec),
            Ok(_) => {}
            Err(note) => notes.push(note),
        }
    }
    (specs, notes)
}
