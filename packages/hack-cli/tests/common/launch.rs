//! Synthetic saved launch evidence for the fixture Docker client.
use super::common::Fixture;
use serde_json::{Value, json};
use std::fs;

pub fn state(f: &Fixture, entries: &[Value]) {
    let internal = f.path.join(".hack/.internal");
    fs::create_dir_all(&internal).unwrap();
    fs::write(
        internal.join("runtime-state.json"),
        json!({"entries":entries}).to_string(),
    )
    .unwrap();
}

pub fn launch_with_endpoint(f: &Fixture, context: &str, endpoint: Value) -> Value {
    use hack_runtime_core::Hex;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    let fingerprint = |value: &str| {
        let mut hmac = Hmac::<Sha256>::new_from_slice(b"launch").unwrap();
        hmac.update(value.as_bytes());
        format!("{:x}", Hex(hmac.finalize().into_bytes()))
    };
    let selection = json!([
        vec![Value::Null; 10],
        f.path.join(".docker"),
        context,
        endpoint
    ]);
    json!({
        "composeProject": "app--test-copy", "updatedAt":"2026-01-01T10:00:00.000Z",
        "launchBranch":"test-copy", "launchComposeBase":"app", "envName":null,
        "launchId":"launch",
        "dockerEngineSelection":fingerprint(&format!("hack.docker-engine-selection.v1\0{selection}")),
        "dockerDaemonIdentity":fingerprint("hack.docker-daemon-id.v1\0fixture-daemon")
    })
}
