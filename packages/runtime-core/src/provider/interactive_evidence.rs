//! The public interactive-session report. Neither the linked CLI nor a
//! runtime client needs the exec ID or any of the private binding fields.
use super::environment_recovery;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(super) const LIMIT: usize = 1024;
const UNAVAILABLE: &str = "Native session evidence is unavailable; nothing was cleared.";
const INVALID: &str = "Native session evidence is invalid; values omitted.";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub session: String,
    pub run: String,
    pub service: String,
    pub has_exec: bool,
}

pub fn valid_run(run: &str) -> bool {
    run.len() == 32
        && run
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn valid_service(service: &str) -> bool {
    (1..=128).contains(&service.len())
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

#[derive(Debug, Serialize)]
pub struct Listing {
    version: u8,
    pub sessions: Vec<Session>,
    pub reconciled: Option<bool>,
}

impl Listing {
    /// Only the protected store can produce a linked report. The store
    /// validates both record kinds, rejects duplicates and bounds the count.
    #[cfg(any(target_os = "macos", test))]
    pub fn read(
        candidate: &crate::Candidate,
        reconciled: Option<bool>,
    ) -> Result<Self, crate::CandidateError> {
        let sessions = super::interactive_session::retained(candidate)?
            .into_iter()
            .map(|r| Session {
                session: r.session,
                run: r.binding.run,
                service: r.binding.service,
                has_exec: r.exec.is_some(),
            })
            .collect();
        Ok(Self {
            version: 1,
            sessions,
            reconciled,
        })
    }

    /// Reconciliation runs in a separately bounded process. Rebuild its
    /// report from the public vocabulary before either text or JSON output.
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        use serde_json::Value;
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|_| "Native runtime returned an invalid control response.")?;
        let Some(object) = value.as_object() else {
            return Err(UNAVAILABLE);
        };
        let rows = value["sessions"].as_array().ok_or(UNAVAILABLE)?;
        if object.len() != 3 || value["version"].as_f64() != Some(1.0) || rows.len() > LIMIT {
            return Err(UNAVAILABLE);
        }
        let reconciled = match object.get("reconciled") {
            Some(Value::Null) => None,
            Some(Value::Bool(flag)) => Some(*flag),
            _ => return Err(UNAVAILABLE),
        };
        let mut sessions = Vec::with_capacity(rows.len());
        for row in rows {
            let row = Session::deserialize(row).map_err(|_| INVALID)?;
            if !environment_recovery::uuid(&row.session)
                || !valid_run(&row.run)
                || !valid_service(&row.service)
            {
                return Err(INVALID);
            }
            sessions.push(row);
        }
        let mut seen = HashSet::with_capacity(sessions.len());
        if sessions.iter().any(|s| !seen.insert(&s.session)) {
            return Err("Native session evidence contains duplicate identities.");
        }
        Ok(Self {
            version: 1,
            sessions,
            reconciled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn listing() -> Value {
        json!({"version":1,"reconciled":null,"sessions":[{
            "session":"00000000-0000-4000-8000-000000000001",
            "run":"a".repeat(32),"service":"web.2","has_exec":true
        }]})
    }

    fn parse(value: &Value) -> Result<Listing, &'static str> {
        Listing::parse(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn session_reports_are_closed_and_require_explicit_reconciliation_state() {
        for state in [Value::Null, json!(true), json!(false)] {
            let mut doc = listing();
            doc["reconciled"] = state;
            assert_eq!(serde_json::to_value(parse(&doc).unwrap()).unwrap(), doc);
        }
        let mut missing = listing();
        missing.as_object_mut().unwrap().remove("reconciled");
        assert_eq!(parse(&missing).unwrap_err(), UNAVAILABLE);
        missing["unknown"] = json!(false);
        assert_eq!(parse(&missing).unwrap_err(), UNAVAILABLE);
        for (field, value) in [
            ("version", json!(2)),
            ("sessions", json!({})),
            ("reconciled", json!(0)),
            ("other", json!("x")),
        ] {
            let mut doc = listing();
            doc[field] = value;
            assert_eq!(parse(&doc).unwrap_err(), UNAVAILABLE);
        }
        for (field, value) in [
            ("has_exec", json!("true")),
            ("extra", json!("x")),
            ("service", json!("line\n")),
            ("service", json!("")),
            ("service", json!("a".repeat(129))),
            ("run", json!("A".repeat(32))),
            ("run", json!("a".repeat(31))),
            ("session", json!("00000000-0000-4000-8000-00000000000A")),
        ] {
            let mut doc = listing();
            doc["sessions"][0][field] = value;
            assert_eq!(parse(&doc).unwrap_err(), INVALID);
        }
    }

    #[test]
    fn report_cannot_repeat_an_identity_or_exceed_the_home_limit() {
        let mut doc = listing();
        let sample = &doc["sessions"][0];
        doc["sessions"] = json!(vec![sample; 2]);
        assert!(parse(&doc).unwrap_err().contains("duplicate"));
        let mut rows = Vec::new();
        for index in 0..=LIMIT {
            let mut row = listing()["sessions"][0].take();
            row["session"] = json!(format!("00000000-0000-4000-8000-{index:012x}"));
            rows.push(row);
        }
        doc["sessions"] = Value::Array(rows);
        assert_eq!(parse(&doc).unwrap_err(), UNAVAILABLE);
        doc["sessions"].as_array_mut().unwrap().pop();
        assert_eq!(parse(&doc).unwrap().sessions.len(), LIMIT);
    }
}
