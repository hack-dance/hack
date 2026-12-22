use super::Fixture;
use serde_json::json;
use std::fs;

pub fn unrelated_owner(f: &Fixture, run: impl FnOnce()) {
    let config = f.path.join(".hack/hack.config.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    doc["lifecycle"] = json!({"runner":"supervisor", "processes":[{"name":"demo","command":"echo bad > \"$HOME/replay\""}]});
    fs::write(config, doc.to_string()).unwrap();
    let dir = f.path.join(".hack/.internal/lifecycle");
    fs::create_dir_all(&dir).unwrap();
    let state = dir.join("state.json");
    let raw = json!({"entries":[{"composeProject":"shop","projectName":"dashboard",
        "sessionName":"worker","backend":"supervisor","ownershipToken":"other",
        "updatedAt":"2026-01-01","processes":[]}]})
    .to_string();
    fs::write(&state, &raw).unwrap();
    f.script(
        "hack-lifecycle-supervisor",
        r#"echo bad > "${0%/*}/replay";exit 81"#,
    );
    run();
    assert_eq!(fs::read_to_string(&state).unwrap(), raw);
    assert!(!f.path.join("replay").exists());
}
