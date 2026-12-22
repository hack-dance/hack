use super::*;
use serde_json::Value;

#[test]
fn interrupted_journal_requires_explicit_project_and_nullable_fields() {
    let selection = json!({"only":["ignore-rules"],"project":null});
    assert!(serde_json::from_value::<Selection>(selection).is_ok());
    assert!(serde_json::from_value::<Selection>(json!({"only":[]})).is_err());
    let target = json!({
        "fix":"agent-integrations","scope":"global","project":null,
        "root":"/home","status":"started","message":null,"backup_manifest":null
    });
    let parsed = serde_json::from_value::<Target>(target.clone()).unwrap();
    assert!(parsed.paths().is_empty());
    assert!(!parsed.status.finished());
    for field in ["project", "message", "backup_manifest"] {
        let mut bad = target.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<Target>(bad).is_err(), "{field}");
    }
    let mut bad = target;
    bad["files"] = Value::Null;
    assert!(serde_json::from_value::<Target>(bad).is_err());
}
