//! Decode read-only setup observations from a separately selected runtime.
//! Report only known status codes. Never echo a helper's message or pin URL.
use super::Runtime;
use hack_runtime_core::provider::setup::InstallationState;
use serde_json::Value;
use std::{path::Path, time::Duration};
use url::Url;

pub(crate) struct Status {
    pub state: InstallationState,
    pub installation: InstallationState,
    pub builder: Option<Builder>,
}

pub(crate) struct Builder {
    pub state: String,
    pub paths: Option<(String, String)>,
}

impl Runtime<'_> {
    pub(crate) fn setup_status(&self, root: &Path) -> Option<Status> {
        let reply = self.read(
            &["runtime", "setup", "inspect", "--json"],
            Some(root),
            Duration::from_secs(30),
        )?;
        status(&reply)
    }
}

fn builder_path(v: &Value) -> bool {
    let Some(name) = v
        .as_str()
        .and_then(|s| s.strip_prefix(".hack-local/providers/"))
    else {
        return false;
    };
    name.len() <= 128
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn pin_url(pin: &Value) -> Option<Url> {
    let digest = pin["archive_sha256"].as_str()?;
    let url = Url::parse(pin["url"].as_str()?).ok()?;
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (1..=9_007_199_254_740_991).contains(&pin["size_bytes"].as_u64()?)
        && digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
    .then_some(url)
}

fn status(v: &Value) -> Option<Status> {
    use InstallationState::*;
    let supported = v["supported_host"].as_bool()?;
    let pins = v["pins"].as_array()?;
    let state: InstallationState = serde_json::from_value(v["state"].clone()).ok()?;
    let installation: InstallationState =
        serde_json::from_value(v["installation_state"].clone()).ok()?;
    if v["protocol_version"] != 1
        || !v["setup_only"].is_boolean()
        || !(1..=16).contains(&pins.len())
        || state.code() != v["code"]
        || installation == UnsupportedHost
        || state == Ready && installation != Ready
        || !supported && !matches!(state, UnsupportedHost | UnsafeHome | Unavailable)
    {
        return None;
    }
    let urls = pins.iter().map(pin_url).collect::<Option<Vec<_>>>()?;
    if let Some(builder) = v.get("builder") {
        let file = builder["file"].as_str()?;
        if !matches!(
            builder["state"].as_str(),
            Some("prepared" | "not_prepared" | "changed")
        ) || !urls
            .iter()
            .any(|url| url.path().trim_end_matches('/').rsplit('/').next() == Some(file))
            || ["directory", "record"]
                .iter()
                .any(|key| builder.get(*key).is_some_and(|path| !builder_path(path)))
        {
            return None;
        }
    }
    Some(Status {
        state,
        installation,
        builder: v.get("builder").map(|b| Builder {
            state: b["state"].as_str().expect("validated builder").into(),
            paths: b["directory"]
                .as_str()
                .zip(b["record"].as_str())
                .map(|(directory, record)| (directory.into(), record.into())),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn setup_never_claims_readiness_from_an_inconsistent_reply() {
        let input = json!({"protocol_version":1,"state":"ready","code":"native_setup_ready",
        "installation_state":"ready","supported_host":true,"setup_only":false,
        "pins":[{"url":"https://example.invalid/engine","size_bytes":11,"archive_sha256":"a".repeat(64)}],
        "builder":{"file":"engine","state":"prepared","record":".hack-local/providers/build.json"}});
        assert_eq!(status(&input).unwrap().state, InstallationState::Ready);
        for (key, bad) in [
            ("/protocol_version", json!(2)),
            ("/state", json!("unknown")),
            ("/installation_state", json!("not_set_up")),
            ("/supported_host", json!(false)),
            ("/code", json!("arbitrary")),
            ("/setup_only", Value::Null),
            ("/pins/0/size_bytes", json!(0)),
            ("/pins/0/archive_sha256", json!("A".repeat(64))),
            ("/pins/0/url", json!("https://example.invalid/engine?x")),
            ("/builder/record", json!(".hack-local/providers/../bad")),
            ("/builder/file", json!("other")),
            ("/builder", Value::Null),
            ("/pins", json!([])),
        ] {
            let mut v = input.clone();
            *v.pointer_mut(key).unwrap() = bad;
            assert!(status(&v).is_none(), "{key}");
        }
    }
}
