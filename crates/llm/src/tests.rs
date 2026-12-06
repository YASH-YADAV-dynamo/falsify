use super::*;
use crate::provider::{Shape, classify, extract_anthropic, extract_openai};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

type Calls = Rc<RefCell<Vec<String>>>;

struct Fake {
    name: &'static str,
    result: std::result::Result<String, CallError>,
    calls: Calls,
}

impl Provider for Fake {
    fn name(&self) -> &str {
        self.name
    }
    fn call(&self, _system: &str, _user: &str) -> std::result::Result<String, CallError> {
        self.calls.borrow_mut().push(self.name.to_string());
        self.result.clone()
    }
}

fn fake(name: &'static str, result: std::result::Result<&str, ErrorKind>, calls: &Calls) -> Box<dyn Provider> {
    let result = result.map(String::from).map_err(|k| CallError::new(k, "boom"));
    Box::new(Fake { name, result, calls: calls.clone() })
}

fn env_of(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn specs(pairs: &[(&str, &str)]) -> (Vec<provider::Spec>, Vec<String>) {
    let map = env_of(pairs);
    specs_from_env(&|k| map.get(k).cloned())
}

#[test]
fn classification_table() {
    let cases = [
        (401, "", ErrorKind::Auth),
        (403, "", ErrorKind::Auth),
        (402, "", ErrorKind::Credits),
        (400, "Your credit balance is too low", ErrorKind::Credits),
        (429, "You exceeded your current quota", ErrorKind::Credits),
        (400, "Insufficient Balance", ErrorKind::Credits),
        (200, "billing issue", ErrorKind::Credits),
        (429, "slow down", ErrorKind::RateLimit),
        (500, "", ErrorKind::Server),
        (503, "overloaded", ErrorKind::Server),
        (400, "max_tokens too large", ErrorKind::BadRequest),
        (404, "no such model", ErrorKind::BadRequest),
    ];
    for (status, body, want) in cases {
        assert_eq!(classify(status, body), want, "{status} {body}");
    }
}

#[test]
fn falls_through_in_order_and_records_skips() {
    let calls: Calls = Rc::default();
    let mut router = Router::with_providers(vec![
        fake("a", Err(ErrorKind::Credits), &calls),
        fake("b", Err(ErrorKind::RateLimit), &calls),
        fake("c", Ok("hi"), &calls),
        fake("d", Ok("never"), &calls),
    ]);
    let reply = router.complete("s", "u").unwrap();
    assert_eq!(reply.provider, "c");
    assert_eq!(reply.text, "hi");
    assert_eq!(reply.skipped.len(), 2);
    assert_eq!(reply.skipped[0], ("a".to_string(), "out of credits".to_string()));
    assert_eq!(*calls.borrow(), ["a", "b", "c"]);
}

#[test]
fn exhausted_provider_is_tried_last_next_time_but_rate_limit_is_not() {
    let calls: Calls = Rc::default();
    let mut router = Router::with_providers(vec![
        fake("a", Err(ErrorKind::Auth), &calls),
        fake("b", Err(ErrorKind::RateLimit), &calls),
        fake("c", Ok("ok"), &calls),
    ]);
    router.complete("s", "u").unwrap();
    calls.borrow_mut().clear();
    router.complete("s", "u").unwrap();
    assert_eq!(*calls.borrow(), ["b", "c"]);
    assert_eq!(router.providers(), ["a", "b", "c"]);
}

#[test]
fn bad_request_is_a_hard_error() {
    let calls: Calls = Rc::default();
    let mut router = Router::with_providers(vec![
        fake("a", Err(ErrorKind::BadRequest), &calls),
        fake("b", Ok("ok"), &calls),
    ]);
    let err = router.complete("s", "u").unwrap_err();
    assert!(matches!(err, Error::Llm(_)));
    assert_eq!(*calls.borrow(), ["a"]);
}

#[test]
fn all_failing_lists_every_reason() {
    let calls: Calls = Rc::default();
    let mut router = Router::with_providers(vec![
        fake("a", Err(ErrorKind::Credits), &calls),
        fake("b", Err(ErrorKind::Network), &calls),
    ]);
    let Error::Llm(msg) = router.complete("s", "u").unwrap_err() else {
        panic!("wrong error variant");
    };
    assert!(msg.contains("a: out of credits"), "{msg}");
    assert!(msg.contains("b: unreachable"), "{msg}");
}

#[test]
fn env_default_order_and_models() {
    let (specs, notes) = specs(&[
        ("LOCAL_BASE_URL", "http://127.0.0.1:8080/v1/"),
        ("DEEPSEEK_API_KEY", "k"),
        ("ANTHROPIC_API_KEY", "k"),
    ]);
    assert!(notes.is_empty());
    let names: Vec<_> = specs.iter().map(|s| s.name).collect();
    assert_eq!(names, ["anthropic", "deepseek", "local"]);
    assert_eq!(specs[0].model, "claude-sonnet-5-5");
    assert_eq!(specs[0].url, "https://api.anthropic.com/v1/messages");
    assert_eq!(specs[0].shape, Shape::Anthropic);
    assert_eq!(specs[1].url, "https://api.deepseek.com/chat/completions");
    assert_eq!(specs[1].model, "deepseek-chat");
    assert_eq!(specs[2].url, "http://127.0.0.1:8080/v1/chat/completions");
    assert_eq!(specs[2].key, None);
    assert_eq!(specs[2].model, "local");
}

#[test]
fn env_custom_order_and_openai_needs_model() {
    let (specs, notes) = specs(&[
        ("LLM_ORDER", "local, openai ,anthropic"),
        ("LOCAL_BASE_URL", "http://x/v1"),
        ("OPENAI_API_KEY", "k"),
        ("ANTHROPIC_API_KEY", "k"),
    ]);
    let names: Vec<_> = specs.iter().map(|s| s.name).collect();
    assert_eq!(names, ["local", "anthropic"]);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("OPENAI_MODEL"));
}

#[test]
fn env_openai_with_model_and_base_url() {
    let (specs, _) = specs(&[
        ("OPENAI_API_KEY", "k"),
        ("OPENAI_MODEL", "m"),
        ("OPENAI_BASE_URL", "https://proxy/v1/"),
    ]);
    assert_eq!(specs[0].url, "https://proxy/v1/chat/completions");
    assert_eq!(specs[0].model, "m");
}

#[test]
fn from_lookup_errors_friendly_when_nothing_configured() {
    let map = env_of(&[("OPENAI_API_KEY", "k"), ("ANTHROPIC_API_KEY", "  ")]);
    let Err(Error::Config(msg)) = Router::from_lookup(&|k| map.get(k).cloned()) else {
        panic!("expected config error");
    };
    for var in ["ANTHROPIC_API_KEY", "OPENAI_MODEL", "DEEPSEEK_API_KEY", "LOCAL_BASE_URL"] {
        assert!(msg.contains(var), "{var} missing in {msg}");
    }
}

#[test]
fn from_lookup_builds_router_in_order() {
    let map = env_of(&[("DEEPSEEK_API_KEY", "k"), ("LOCAL_BASE_URL", "http://x/v1")]);
    let router = Router::from_lookup(&|k| map.get(k).cloned()).unwrap();
    assert_eq!(router.providers(), ["deepseek", "local"]);
}

#[test]
fn extracts_anthropic_text_blocks() {
    let body = r#"{"content":[{"type":"text","text":"Hello "},{"type":"tool_use"},{"type":"text","text":"world"}]}"#;
    assert_eq!(extract_anthropic(body).unwrap(), "Hello world");
    assert!(extract_anthropic(r#"{"content":[]}"#).is_err());
    assert!(extract_anthropic("nope").is_err());
}

#[test]
fn extracts_openai_message() {
    let body = r#"{"choices":[{"message":{"role":"assistant","content":"hi there"}}]}"#;
    assert_eq!(extract_openai(body).unwrap(), "hi there");
    assert!(extract_openai(r#"{"choices":[]}"#).is_err());
}

#[test]
fn strips_fences() {
    assert_eq!(strip_code_fences("```rust\nfn a() {}\n```"), "fn a() {}");
    assert_eq!(strip_code_fences("Here:\n```\nlet x = 1;\n```\nDone."), "let x = 1;");
    assert_eq!(strip_code_fences("  fn b() {}\n"), "fn b() {}");
    assert_eq!(strip_code_fences("```rust\nfn c() {}"), "fn c() {}");
}

/// Answers one HTTP request with `status` and a body that echoes the request headers back,
/// the way some proxies and debug servers do.
fn echo_server(status: u16) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            headers.push_str(line.trim_end());
            headers.push(' ');
        }
        let body = format!("{{\"error\":\"bad request, you sent: {}\"}}", headers.replace('"', "'"));
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    format!("http://{addr}")
}

#[test]
fn api_key_echoed_by_the_server_never_reaches_the_error_message() {
    const KEY: &str = "sk-test-SECRET-0123456789";
    for (shape, status) in [(Shape::OpenAi, 400), (Shape::Anthropic, 400), (Shape::OpenAi, 500)] {
        let spec = provider::Spec {
            name: "openai",
            shape,
            url: echo_server(status),
            key: Some(KEY.to_string()),
            model: "m".into(),
        };
        let mut router = Router::with_providers(vec![Box::new(provider::HttpProvider::new(spec).unwrap())]);
        let message = router.complete("s", "u").unwrap_err().to_string();
        assert!(message.contains("HTTP"), "the server's answer should still be shown: {message}");
        assert!(!message.contains("SECRET"), "key leaked: {message}");
    }
}

#[test]
fn redact_scrubs_every_copy_of_the_key() {
    assert_eq!(provider::redact("a k1 b k1", Some("k1")), "a [redacted key] b [redacted key]");
    assert_eq!(provider::redact("nothing", None), "nothing");
    assert_eq!(provider::redact("x", Some("")), "x");
}
