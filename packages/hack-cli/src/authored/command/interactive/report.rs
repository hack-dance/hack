//! Only the private channel carries completion and cleanup evidence. A line
//! printed by the user's command on its terminal cannot become a receipt.
use super::super::{ENV_CHANGED, Kind, progress};
pub(super) use crate::output::Diagnostics;
use serde::Deserialize;
use serde_json::Value;

pub(super) enum Report {
    Completed(u8),
    Refused {
        code: String,
        holder: Option<String>,
        retained: bool,
    },
}

fn token(value: &str, holder: bool) -> bool {
    let limit = if holder { 32 } else { 64 };
    (1..=limit).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|b| {
            b.is_ascii_lowercase()
                || if holder {
                    b == b'-'
                } else {
                    b == b'_' || b.is_ascii_digit()
                }
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    version: u8,
    event: String,
    holder: String,
}

fn wait_event(line: &[u8]) -> Option<String> {
    let event: Event = serde_json::from_slice(line).ok()?;
    (event.version == 1 && event.event == "lease-wait" && token(&event.holder, true))
        .then_some(event.holder)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    exit_code: u8,
    session: String,
    // Cleanup may lag a known exit. Require this field without using it
    // to turn a validated completion into a refusal.
    #[serde(rename = "retained")]
    _retained: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "outcome", rename_all = "lowercase")]
enum Wire {
    Completed {
        version: u8,
        completion: Completion,
    },
    Refused {
        version: u8,
        code: String,
        session: Value,
        #[serde(default, deserialize_with = "present")]
        holder: Option<String>,
    },
}

// An absent holder is ordinary. An explicit null is not a valid token.
fn present<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

fn parse(bytes: &[u8], expected: &str) -> Option<Report> {
    match serde_json::from_slice(bytes).ok()? {
        Wire::Completed {
            version: 1,
            completion,
        } if completion.session == expected => Some(Report::Completed(completion.exit_code)),
        Wire::Refused {
            version: 1,
            code,
            session,
            holder,
        } if token(&code, false)
            && (session.is_null() || session == expected)
            && holder
                .as_ref()
                .is_none_or(|s| code == "provider_busy" && token(s, true)) =>
        {
            Some(Report::Refused {
                code,
                holder,
                retained: !session.is_null(),
            })
        }
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Decoder<'a> {
    messages: Option<&'a Diagnostics>,
    received: usize,
    pending: Vec<u8>,
    report: Vec<u8>,
    reported: bool,
}
impl<'a> Decoder<'a> {
    pub fn new(messages: &'a Diagnostics) -> Self {
        Self {
            messages: Some(messages),
            ..Self::default()
        }
    }

    /// Bound the entire stream, including empty lines and repeated events.
    pub fn push(&mut self, bytes: &[u8]) -> bool {
        self.received += bytes.len();
        if self.received > 4096 {
            return false;
        }
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            self.pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.line();
            }
        }
        true
    }

    fn line(&mut self) {
        if let Some(holder) = wait_event(&self.pending) {
            if !self.reported {
                self.reported = true;
                if let Some(messages) = self.messages {
                    messages.line(progress(&holder));
                }
            }
        } else {
            self.report.extend_from_slice(&self.pending);
        }
        self.pending.clear();
    }

    pub fn finish(mut self, id: &str) -> Option<Report> {
        self.line();
        (self.received <= 4096).then_some(())?;
        parse(&self.report, id)
    }
}

pub(super) fn refusal(code: &str, holder: Option<&str>, retained: bool) -> String {
    if !retained {
        let cause = match code {
            "graph_authored_run_lease_busy" => "graph_authored_exec_lease_busy",
            other => other,
        };
        if let Some(message) = Kind::Exec.before_start(cause, holder) {
            return message;
        }
    }
    match code {
        "graph_service_exec_environment_changed" => ENV_CHANGED.into(),
        "interactive_exec_environment_required" | "graph_service_exec_launcher" => format!(
            "Interactive exec needs the current managed-environment launcher ({code}). Use HACK_NO_INTERACTIVE=1 hack exec for finite exec, or restart the service."
        ),
        _ => format!(
            "Interactive exec could not confirm admission or completion ({code}); no request was replayed. Check hack ps, or use HACK_NO_INTERACTIVE=1 hack exec for a new finite invocation."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const ID: &str = "12345678-1234-4234-8234-123456789abc";
    #[test]
    fn only_one_complete_matching_report_can_supply_the_exit() {
        let ok = json!({"outcome":"completed","version":1,"completion":{"exit_code":0,"session":ID,"retained":true}});
        let line = format!("{ok}\n");
        for i in 0..=line.len() {
            let mut decoder = Decoder::default();
            assert!(decoder.push(&line.as_bytes()[..i]));
            assert!(decoder.push(&line.as_bytes()[i..]));
            assert!(matches!(decoder.finish(ID), Some(Report::Completed(0))));
        }
        let mut decoder = Decoder::default();
        assert!(decoder.push(line.as_bytes()) && decoder.push(line.as_bytes()));
        assert!(decoder.finish(ID).is_none());
        let mut decoder = Decoder::default();
        assert!(decoder.push(&vec![b'\n'; 4096 - line.len()]));
        assert!(decoder.push(line.as_bytes()));
        assert!(!decoder.push(b"\n"));
        assert!(decoder.finish(ID).is_none());
        for (name, value) in [
            ("exit_code", json!(256)),
            ("exit_code", json!(-1)),
            ("exit_code", json!("0")),
            ("session", json!("00000000-0000-4000-8000-000000000000")),
            ("retained", Value::Null),
            ("extra", json!(true)),
        ] {
            let mut invalid = ok.clone();
            invalid["completion"][name] = value;
            assert!(parse(&serde_json::to_vec(&invalid).unwrap(), ID).is_none());
        }
        assert!(
            parse(
                br#"{"outcome":"completed","version":1,"completion":null}"#,
                ID
            )
            .is_none()
        );
    }

    #[test]
    fn refusals_require_an_explicit_receipt_status_and_a_closed_diagnostic() {
        let busy = json!({"version":1,"outcome":"refused","session":null,"code":"provider_busy","holder":"project-stop"});
        let decode = |v: &Value| parse(&serde_json::to_vec(v).unwrap(), ID);
        assert!(matches!(
            decode(&busy),
            Some(Report::Refused {
                retained: false,
                ..
            })
        ));
        let mut invalid = busy.clone();
        invalid.as_object_mut().unwrap().remove("session");
        assert!(decode(&invalid).is_none());
        for (name, value) in [
            ("holder", Value::Null),
            ("holder", json!("not a token")),
            ("code", json!("not_a_lease")),
            ("session", json!("other")),
            ("detail", json!("hidden")),
        ] {
            let mut invalid = busy.clone();
            invalid[name] = value;
            assert!(decode(&invalid).is_none(), "{name}");
        }
        assert!(refusal("provider_busy", Some("project-stop"), false).contains("nothing ran"));
        assert!(!refusal("provider_busy", Some("project-stop"), true).contains("nothing ran"));
        assert!(
            refusal("provider_busy", Some("unexpected"), false).contains("Holder: unavailable.")
        );
        assert!(refusal("graph_service_exec_launcher", None, false).contains("nothing ran"));
        assert!(refusal("graph_service_exec_launcher", None, true).contains("HACK_NO_INTERACTIVE"));
    }
}
