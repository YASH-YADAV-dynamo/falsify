//! A chat that turns a spoken idea, in any language, into the idea file `falsify import` reads.

use crate::{Reply, Router, prompts};
use falsify_core::Result;

#[derive(Debug, Clone)]
pub struct Msg {
    pub from_user: bool,
    pub text: String,
}

impl Msg {
    pub fn user(text: &str) -> Self {
        Self { from_user: true, text: text.trim().to_string() }
    }
    pub fn assistant(text: &str) -> Self {
        Self { from_user: false, text: text.trim().to_string() }
    }
}

const READY: &str = "READY";

pub fn transcript(msgs: &[Msg]) -> String {
    let lines: Vec<String> = msgs
        .iter()
        .map(|m| format!("{}: {}", if m.from_user { "USER" } else { "ASSISTANT" }, m.text))
        .collect();
    lines.join("\n\n")
}

/// True when the assistant says the idea is complete. The marker is stripped from `text`.
pub fn take_ready(text: &str) -> (String, bool) {
    let trimmed = text.trim();
    match trimmed.strip_prefix(READY) {
        Some(rest) => (rest.trim_start_matches([':', ' ', '\n']).trim().to_string(), true),
        None => (trimmed.to_string(), false),
    }
}

/// One assistant turn: a follow-up question, a short review, or READY when nothing is missing.
pub fn idea_step(router: &mut Router, msgs: &[Msg]) -> Result<(Reply, bool)> {
    let mut reply = router.complete(prompts::IDEA_CHAT_SYSTEM, &transcript(msgs))?;
    let (text, ready) = take_ready(&reply.text);
    reply.text = text;
    Ok((reply, ready))
}

/// The finished idea file (markdown, headings of `templates/idea.md`) with a review section.
pub fn idea_finalize(router: &mut Router, msgs: &[Msg]) -> Result<Reply> {
    let mut reply = router.complete(prompts::IDEA_FINAL_SYSTEM, &transcript(msgs))?;
    reply.text = strip_markdown_fence(&reply.text);
    Ok(reply)
}

fn strip_markdown_fence(text: &str) -> String {
    let t = text.trim();
    let inner = t.strip_prefix("```markdown").or_else(|| t.strip_prefix("```md")).or_else(|| t.strip_prefix("```"));
    match inner {
        Some(rest) => rest.trim().trim_end_matches("```").trim().to_string(),
        None => t.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_labels_speakers() {
        let t = transcript(&[Msg::user("  hi "), Msg::assistant("which coin?")]);
        assert_eq!(t, "USER: hi\n\nASSISTANT: which coin?");
    }

    #[test]
    fn ready_marker_is_detected_and_removed() {
        assert_eq!(take_ready("READY: all set"), ("all set".to_string(), true));
        assert_eq!(take_ready("READY\nall set"), ("all set".to_string(), true));
        assert_eq!(take_ready("Which coin?"), ("Which coin?".to_string(), false));
        assert_eq!(take_ready("Already READY?"), ("Already READY?".to_string(), false));
    }

    #[test]
    fn markdown_fence_is_removed() {
        assert_eq!(strip_markdown_fence("```markdown\n# A\n```"), "# A");
        assert_eq!(strip_markdown_fence("# A"), "# A");
    }
}
