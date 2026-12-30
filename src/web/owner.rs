//! Who may use the page: the person whose Tailscale account this computer is on.
//! `tailscale serve` says in a header who asks, and takes that header away from
//! what a client sends itself.

use std::ffi::OsString;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::command_runner::{CommandError, run_bounded};

const STATUS_TIMEOUT: Duration = Duration::from_secs(3);
/// The status lists every device on the tailnet.
const MAX_STATUS_BYTES: usize = 8 * 1024 * 1024;
/// How long a login holds before it is read again: the account can change.
const LOGIN_LIFETIME: Duration = Duration::from_secs(300);
/// How often a stranger can make agtk ask Tailscale again.
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// How this computer is on the tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tailscale {
    NotInstalled,
    /// Why it is not connected, in words for the user.
    Off(String),
    On {
        login: String,
        /// The address of this computer.
        address: String,
    },
}

/// Asks Tailscale, which can take a moment.
pub fn tailscale() -> Tailscale {
    let program = std::env::var_os("AGTK_TAILSCALE_BIN").unwrap_or_else(|| "tailscale".into());
    read_status(program)
}

/// The login name of the owner of this computer, while it is on the tailnet.
pub fn owner_login() -> Option<String> {
    match tailscale() {
        Tailscale::On { login, .. } => Some(login),
        Tailscale::NotInstalled | Tailscale::Off(_) => None,
    }
}

fn read_status(program: OsString) -> Tailscale {
    let mut command = Command::new(program);
    command.args(["status", "--json"]);
    match run_bounded(command, STATUS_TIMEOUT, MAX_STATUS_BYTES) {
        // It also fails while it is logged out, and then says so in its output.
        Ok(output) => parse_status(&output.stdout)
            .unwrap_or_else(|| Tailscale::Off("Tailscale gives no status".to_owned())),
        Err(CommandError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Tailscale::NotInstalled
        }
        Err(error) => Tailscale::Off(format!("Tailscale gives no status: {error}")),
    }
}

fn parse_status(status: &str) -> Option<Tailscale> {
    let status: Value = serde_json::from_str(status).ok()?;
    let reason = match status["BackendState"].as_str()? {
        "Running" => {
            let this = &status["Self"];
            // A device with a tag belongs to nobody, so there is no owner to know.
            if this["Tags"].as_array().is_some_and(|tags| !tags.is_empty()) {
                let reason = "This computer has a tag in Tailscale, so it has no owner";
                return Some(Tailscale::Off(reason.to_owned()));
            }
            let user = this["UserID"].as_u64()?.to_string();
            return Some(Tailscale::On {
                login: status["User"][&user]["LoginName"].as_str()?.to_owned(),
                address: this["DNSName"].as_str()?.trim_end_matches('.').to_owned(),
            });
        }
        "NeedsLogin" => "Tailscale is logged out. Run “tailscale up” to log in.",
        "Stopped" => "Tailscale is off. Run “tailscale up” to turn it on.",
        "NeedsMachineAuth" => "An admin of the tailnet has to approve this computer",
        _ => "Tailscale is not connected yet",
    };
    Some(Tailscale::Off(reason.to_owned()))
}

/// Remembers whose computer this is.
pub(super) struct Owner {
    look_up: fn() -> Option<String>,
    known: Mutex<Option<Known>>,
}

struct Known {
    login: Option<String>,
    at: Instant,
}

impl Owner {
    pub(super) const fn new(look_up: fn() -> Option<String>) -> Self {
        Self {
            look_up,
            known: Mutex::new(None),
        }
    }

    pub(super) fn is(&self, login: &str) -> bool {
        let mut known = self
            .known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = |known: &Known| {
            let owner = known.login.as_deref();
            owner.is_some_and(|owner| !owner.is_empty() && owner.eq_ignore_ascii_case(login))
        };
        if let Some(known) = known.as_ref() {
            let lifetime = if matches(known) {
                LOGIN_LIFETIME
            } else {
                RETRY_INTERVAL
            };
            if known.at.elapsed() < lifetime {
                return matches(known);
            }
        }
        let read = Known {
            login: (self.look_up)(),
            at: Instant::now(),
        };
        let is_owner = matches(&read);
        *known = Some(read);
        is_owner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(state: &str, tags: Value) -> String {
        json!({
            "BackendState": state,
            "Self": {"UserID": 12, "DNSName": "laptop.tail1.ts.net.", "Tags": tags},
            "User": {
                "12": {"LoginName": "me@example.com"},
                "13": {"LoginName": "other@example.com"},
            },
        })
        .to_string()
    }

    #[test]
    fn the_owner_is_the_account_this_computer_is_on() {
        assert_eq!(
            parse_status(&status("Running", Value::Null)),
            Some(Tailscale::On {
                login: "me@example.com".to_owned(),
                address: "laptop.tail1.ts.net".to_owned(),
            })
        );
    }

    #[test]
    fn a_computer_that_is_not_connected_has_no_owner() {
        for (state, tags) in [
            ("NeedsLogin", Value::Null),
            ("Stopped", Value::Null),
            ("Running", json!(["tag:server"])),
        ] {
            assert!(
                matches!(parse_status(&status(state, tags)), Some(Tailscale::Off(_))),
                "{state}"
            );
        }
        assert_eq!(parse_status("Logged out."), None);
        assert_eq!(
            read_status("/nonexistent/tailscale".into()),
            Tailscale::NotInstalled
        );
    }

    #[test]
    fn only_the_owner_is_the_owner() {
        let owner = Owner::new(|| Some("Me@example.com".to_owned()));
        assert!(owner.is("me@example.com"));
        assert!(!owner.is("other@example.com"));
        assert!(!owner.is(""));
        assert!(!Owner::new(|| None).is(""));
        assert!(!Owner::new(|| Some(String::new())).is(""));
    }
}
