use falsify_core::Error;

/// A failure the user can read: one message, optionally one hint.
#[derive(Debug)]
pub struct CliError {
    pub message: String,
    pub hint: Option<String>,
}

pub type Res<T> = Result<T, CliError>;

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), hint: None }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

impl From<Error> for CliError {
    fn from(e: Error) -> Self {
        let hint = match &e {
            Error::Config(_) => Some("add a key to .env (copy .env.example), or see `falsify init`"),
            Error::Http(_) => Some("check your internet connection and try again"),
            _ => None,
        };
        let mut out = CliError::new(e.to_string());
        out.hint = hint.map(str::to_string);
        out
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError::new(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_errors_get_a_hint() {
        let e: CliError = Error::Config("no LLM provider configured".into()).into();
        assert!(e.hint.is_some());
        let e: CliError = Error::Invalid("nope".into()).into();
        assert!(e.hint.is_none());
    }
}
