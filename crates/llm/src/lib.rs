//! One interface over Anthropic, OpenAI, DeepSeek and a local OpenAI-compatible server.
//! PUBLIC API IS A CONTRACT: fill in bodies; do not change signatures.

mod idea;
mod prompts;
mod provider;

pub use idea::{Msg, idea_finalize, idea_step};
use falsify_core::{Error, Result};
use provider::{CallError, Env, ErrorKind, HttpProvider, Provider, specs_from_env};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct Reply {
    pub text: String,
    /// Provider that answered, e.g. "anthropic".
    pub provider: String,
    /// Providers skipped before this one, with the reason: ("anthropic", "out of credits").
    pub skipped: Vec<(String, String)>,
}

/// Tries providers in priority order and moves on when one is out of credits, rate limited,
/// unauthorised, down, or unreachable.
pub struct Router {
    providers: Vec<Box<dyn Provider>>,
    exhausted: HashSet<String>,
}

const NONE_CONFIGURED: &str = "no LLM provider is configured. Set at least one in .env (see .env.example):\n  \
    ANTHROPIC_API_KEY (optional ANTHROPIC_MODEL)\n  \
    OPENAI_API_KEY and OPENAI_MODEL\n  \
    DEEPSEEK_API_KEY (optional DEEPSEEK_MODEL)\n  \
    LOCAL_BASE_URL, e.g. http://127.0.0.1:8080/v1 (optional LOCAL_MODEL), see scripts/local-model.sh";

impl Router {
    /// Reads provider keys and order from the environment (see `.env.example`).
    /// Errors with a friendly message if no provider is configured.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(&|key| std::env::var(key).ok())
    }

    fn from_lookup(env: Env) -> Result<Self> {
        let (specs, notes) = specs_from_env(env);
        let mut providers: Vec<Box<dyn Provider>> = Vec::new();
        for spec in specs {
            let provider = HttpProvider::new(spec).map_err(Error::Config)?;
            providers.push(Box::new(provider));
        }
        if providers.is_empty() {
            let extra: String = notes.iter().map(|n| format!("\n  note: {n}")).collect();
            return Err(Error::Config(format!("{NONE_CONFIGURED}{extra}")));
        }
        Ok(Self::with_providers(providers))
    }

    pub(crate) fn with_providers(providers: Vec<Box<dyn Provider>>) -> Self {
        Self { providers, exhausted: HashSet::new() }
    }

    /// Names of configured providers, in the order they will be tried.
    pub fn providers(&self) -> Vec<String> {
        self.providers.iter().map(|p| p.name().to_string()).collect()
    }

    pub fn complete(&mut self, system: &str, user: &str) -> Result<Reply> {
        let mut skipped: Vec<(String, String)> = Vec::new();
        for index in self.attempt_order() {
            let name = self.providers[index].name().to_string();
            match self.providers[index].call(system, user) {
                Ok(text) => return Ok(Reply { text, provider: name, skipped }),
                Err(err) if err.kind.should_failover() => {
                    self.remember(&name, &err);
                    skipped.push((name, skip_reason(&err)));
                }
                Err(err) => return Err(Error::Llm(format!("{name}: {}", err.msg))),
            }
        }
        Err(Error::Llm(all_failed_message(&skipped)))
    }

    /// Provider indexes, with those known to be out of credits or unauthorised tried last.
    fn attempt_order(&self) -> Vec<usize> {
        let (spent, fresh): (Vec<usize>, Vec<usize>) =
            (0..self.providers.len()).partition(|&i| self.exhausted.contains(self.providers[i].name()));
        fresh.into_iter().chain(spent).collect()
    }

    fn remember(&mut self, name: &str, err: &CallError) {
        if err.kind.is_permanent() {
            self.exhausted.insert(name.to_string());
        }
    }
}

fn skip_reason(err: &CallError) -> String {
    match err.kind {
        ErrorKind::Network | ErrorKind::Server => format!("{} ({})", err.kind.label(), err.msg),
        _ => err.kind.label().to_string(),
    }
}

fn all_failed_message(skipped: &[(String, String)]) -> String {
    let reasons: Vec<String> = skipped.iter().map(|(p, r)| format!("{p}: {r}")).collect();
    format!("every provider failed ({})", reasons.join("; "))
}

/// Short critique of a strategy and its backtest summary: classic mistakes, what to test next.
pub fn review(router: &mut Router, strategy_source: &str, summary: &str) -> Result<Reply> {
    let user = format!(
        "Strategy file:\n```rust\n{strategy_source}\n```\n\nBacktest summary:\n{summary}\n"
    );
    router.complete(prompts::REVIEW_SYSTEM, &user)
}

/// Turns a written idea (markdown) into a Rust strategy file that follows `template_rs`.
/// `Reply.text` is ONLY the Rust source, with any code fences removed.
pub fn import_idea(router: &mut Router, idea_md: &str, template_rs: &str) -> Result<Reply> {
    let user = format!("Template:\n```rust\n{template_rs}\n```\n\nIdea:\n{idea_md}\n");
    let mut reply = router.complete(prompts::IMPORT_SYSTEM, &user)?;
    reply.text = strip_code_fences(&reply.text);
    Ok(reply)
}

/// Returns the body of the first fenced block, or the trimmed text when there is no fence.
fn strip_code_fences(text: &str) -> String {
    let mut lines = text.lines().skip_while(|l| !l.trim_start().starts_with("```"));
    if lines.next().is_none() {
        return text.trim().to_string();
    }
    let body: Vec<&str> = lines.take_while(|l| l.trim() != "```").collect();
    body.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests;
