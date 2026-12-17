//! The error type shared by every tool built with w2t.
//!
//! Library crates return [`Error`] so the CLI and the MCP server report a
//! failure the same way. An [`Error`] displays as the reason alone; the tool
//! adds [`Error::next`], one concrete next step, through [`Error::failure`].

use std::fmt;
use std::path::PathBuf;

/// A failure anywhere in a tool built with w2t.
///
/// Each message is the *reason*: one short sentence with no tool name. The
/// next step comes from [`Error::next`].
///
/// Callers must never put a password, cookie, token or session into any
/// message: errors reach stderr, logs and the MCP client.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No session is stored, or the app refused it.
    #[error("The session is missing or has expired")]
    SessionExpired,
    /// No system key store is available. The kit never falls back to a plain
    /// file.
    #[error("No system key store is available")]
    NoKeyStore,
    /// The system key store refused a read or write.
    #[error("Keychain error: {0}")]
    Keychain(String),
    /// Driving the browser for sign-in failed.
    #[error("Browser sign-in failed: {0}")]
    Browser(String),
    /// Chrome ran, but sign-in did not finish or could not be kept safely
    /// (timeout, window closed, a missing key, an unsafe profile folder).
    /// The caller supplies the next step, since it depends on what went wrong.
    #[error("{reason}")]
    SignIn {
        /// What went wrong, as one short sentence. Never holds a captured value.
        reason: String,
        /// The one thing to do about it.
        next: String,
    },
    /// A request failed for a reason other than an expired session.
    #[error("Request failed: {0}")]
    Http(String),
    /// The app answered 403: it understood the request and refused it. This is
    /// not an expired session, so signing in again will not help.
    #[error("The app refused the request (status {status}): {reason}")]
    Refused {
        /// The HTTP status, normally 403.
        status: u16,
        /// Facts about the response (status, content type, `server` header,
        /// a short error word or the page title), ASCII and cut short. Never a
        /// cookie, a header of the request, the URL's query or the body.
        reason: String,
    },
    /// A response did not have the shape we expected.
    #[error("Unexpected response from {what}: {detail}")]
    Decode {
        /// Which endpoint or page answered.
        what: String,
        /// What was wrong with it.
        detail: String,
    },
    /// The caller's input could not be used, e.g. a date that does not parse.
    #[error("{0}")]
    Input(String),
    /// `update` could not check for or install a newer build. The caller
    /// supplies the next step, since it depends on what went wrong.
    #[error("{reason}")]
    Update {
        /// What went wrong, as one short sentence.
        reason: String,
        /// The one thing to do about it.
        next: String,
    },
    /// `w2t-index` could not record. The caller supplies the next step.
    #[error("{reason}")]
    Index {
        /// What went wrong, as one short sentence. Never holds a value from the app.
        reason: String,
        /// The one thing to do about it.
        next: String,
    },
    /// A local file could not be read or written.
    #[error("File error at {}: {source}", path.display())]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
}

/// Shorthand for results that fail with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// A stable snake_case name for this kind of failure, for scripts and
    /// agents to match on.
    #[must_use]
    pub fn class(&self) -> &'static str {
        match self {
            Self::SessionExpired => "session_expired",
            Self::NoKeyStore => "no_key_store",
            Self::Keychain(_) => "keychain",
            Self::Browser(_) => "browser",
            Self::SignIn { .. } => "sign_in",
            Self::Http(_) => "http",
            Self::Refused { .. } => "refused",
            Self::Decode { .. } => "decode",
            Self::Input(_) => "input",
            Self::Update { .. } => "update",
            Self::Index { .. } => "index",
            Self::Io { .. } => "io",
        }
    }

    /// One concrete next step for a person or agent, naming `tool`'s commands
    /// where they help.
    #[must_use]
    pub fn next(&self, tool: &str) -> String {
        match self {
            Self::SessionExpired => format!(
                "Run `{tool} auth login` and sign in in the window that opens, then try again."
            ),
            Self::NoKeyStore => format!(
                "Unlock or set up the system key store (the macOS Keychain, or a Secret \
                 Service keyring on Linux), then run `{tool} auth login`."
            ),
            Self::Keychain(_) => format!(
                "Allow the Keychain prompt if one appeared, then try again. If it keeps \
                 failing, run `{tool} auth logout`, then `{tool} auth login`."
            ),
            Self::Browser(_) => format!(
                "Check that Google Chrome is installed, then run `{tool} auth login` again."
            ),
            Self::SignIn { next, .. } => next.clone(),
            Self::Http(_) => "Check the network connection, then try again once.".to_owned(),
            Self::Refused { .. } => "Signing in again will not help. Check that the account \
                 can see this in the app, or try again later."
                .to_owned(),
            Self::Decode { .. } => format!(
                "The app may have changed. Tell the user instead of guessing; \
                 `{tool} update` may have a fix."
            ),
            Self::Input(_) => {
                format!("Check the arguments against `{tool} --help`, then try again.")
            }
            Self::Update { next, .. } | Self::Index { next, .. } => next.clone(),
            Self::Io { .. } => {
                "Check that the folder exists and can be written, then try again.".to_owned()
            }
        }
    }

    /// This error as a [`Failure`]: class, reason and next step together.
    #[must_use]
    pub fn failure(&self, tool: &str) -> Failure {
        Failure {
            class: self.class(),
            reason: self.to_string(),
            next: self.next(tool),
        }
    }
}

/// What a front end shows for an [`Error`]: what kind it was, why it
/// happened, and what to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The stable name from [`Error::class`].
    pub class: &'static str,
    /// The reason, from the error's message.
    pub reason: String,
    /// The next step, from [`Error::next`].
    pub next: String,
}

impl fmt::Display for Failure {
    /// The reason, a full stop, then the next step. A reason that already
    /// ends in a full stop gets no second one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stop = if self.reason.ends_with('.') { "" } else { "." };
        write!(f, "{}{stop} {}", self.reason, self.next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    fn io_error() -> Error {
        Error::Io {
            path: PathBuf::from("/tmp/x"),
            source: std::io::Error::other("disk full"),
        }
    }

    fn all() -> Vec<(Error, &'static str)> {
        vec![
            (Error::SessionExpired, "session_expired"),
            (Error::NoKeyStore, "no_key_store"),
            (Error::Keychain("denied".into()), "keychain"),
            (Error::Browser("no chrome".into()), "browser"),
            (
                Error::SignIn {
                    reason: "Timed out".into(),
                    next: "Sign in again.".into(),
                },
                "sign_in",
            ),
            (Error::Http("timeout".into()), "http"),
            (
                Error::Refused {
                    status: 403,
                    reason: "status 403; server edge".into(),
                },
                "refused",
            ),
            (
                Error::Decode {
                    what: "the week page".into(),
                    detail: "no events".into(),
                },
                "decode",
            ),
            (Error::Input("bad date".into()), "input"),
            (
                Error::Update {
                    reason: "The source folder is gone".into(),
                    next: "Reinstall from a clone.".into(),
                },
                "update",
            ),
            (
                Error::Index {
                    reason: "Chrome closed too soon".into(),
                    next: "Run w2t-index again.".into(),
                },
                "index",
            ),
            (io_error(), "io"),
        ]
    }

    #[test]
    fn every_class_is_the_expected_name_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for (err, want) in all() {
            assert_eq!(err.class(), want);
            assert!(seen.insert(err.class()), "duplicate class {want}");
        }
        assert_eq!(seen.len(), 12);
    }

    #[test]
    fn every_next_is_non_empty_and_session_ones_name_auth_login() {
        for (err, _) in all() {
            assert!(!err.next("mytool").is_empty());
        }
        for err in [
            Error::SessionExpired,
            Error::NoKeyStore,
            Error::Browser("x".into()),
        ] {
            assert!(err.next("mytool").contains("`mytool auth login`"));
        }
        assert!(
            Error::Keychain("x".into())
                .next("mytool")
                .contains("`mytool auth login`")
        );
    }

    #[test]
    fn refused_says_signing_in_again_will_not_help() {
        let f = Error::Refused {
            status: 403,
            reason: "status 403; server edge".into(),
        }
        .failure("mytool");
        assert_eq!(f.class, "refused");
        assert!(f.reason.contains("status 403; server edge"));
        assert!(f.next.contains("will not help"));
        assert!(!f.next.contains("auth login"));
    }

    #[test]
    fn failure_copies_class_reason_and_next() {
        for (err, _) in all() {
            let f = err.failure("mytool");
            assert_eq!(f.class, err.class());
            assert_eq!(f.reason, err.to_string());
            assert_eq!(f.next, err.next("mytool"));
        }
    }

    #[test]
    fn failure_display_joins_with_exactly_one_full_stop() {
        let f = Error::SessionExpired.failure("mytool");
        assert_eq!(
            f.to_string(),
            "The session is missing or has expired. Run `mytool auth login` and sign in in \
             the window that opens, then try again."
        );
        let dotted = Failure {
            class: "input",
            reason: "Bad date.".into(),
            next: "Try again.".into(),
        };
        assert_eq!(dotted.to_string(), "Bad date. Try again.");
    }

    #[test]
    fn update_error_shows_its_reason_and_its_own_next_step() {
        let f = Error::Update {
            reason: "Local changes".into(),
            next: "Commit them.".into(),
        }
        .failure("mytool");
        assert_eq!(f.to_string(), "Local changes. Commit them.");
    }

    #[test]
    fn sign_in_error_shows_its_reason_and_its_own_next_step() {
        let f = Error::SignIn {
            reason: "The Chrome window was closed".into(),
            next: "Run `mytool auth login` again.".into(),
        }
        .failure("mytool");
        assert_eq!(f.class, "sign_in");
        assert_eq!(
            f.to_string(),
            "The Chrome window was closed. Run `mytool auth login` again."
        );
        // Unlike Browser, it does not tell the user to check the Chrome install.
        assert!(!f.next.contains("installed"));
    }

    #[test]
    fn io_keeps_its_source() {
        let err = io_error();
        let source = err.source().map(ToString::to_string);
        assert_eq!(source.as_deref(), Some("disk full"));
        assert!(err.to_string().contains("/tmp/x"));
        assert!(Error::NoKeyStore.source().is_none());
    }
}
