use super::*;
use std::fs;
const CONFIGURATION: &str = r#"{"name":"sample"}"#;

#[test]
fn mapped_values_stay_private_until_the_compiler_decision() {
    let (report, candidate) = mapping::convert(
        CONFIGURATION,
        r#"
services:
  app:
    image: example:1
    environment:
      MODE: fixture-only-value
    command: [echo, "$$HOME"]
    working_dir: /app
"#,
    );
    assert!(report.complete);
    let candidate = candidate.unwrap();
    assert_eq!(candidate["services"]["app"]["command"]["exec"][1], "$HOME");
    assert_eq!(
        candidate["services"]["app"]["environment"]["MODE"]["default"],
        "fixture-only-value"
    );
    let public = serde_json::to_string(&report).unwrap();
    for text in [
        "fixture-only-value",
        "example:1",
        "HOME",
        "/app/command/exec/0",
    ] {
        assert!(!public.contains(text));
    }
    assert!(matches!(
        compile(&serde_json::to_vec(&candidate).unwrap(), &[]),
        CompileResult::Success { .. }
    ));
}

#[test]
fn diagnostics_survive_references_duplicates_and_malformed_input() {
    for (text, code, line, col) in [
        (
            "services: &base {app: {image: sample}}",
            "unsupported_yaml_reference",
            1,
            17,
        ),
        (
            "services:\n  app: *unresolved",
            "unsupported_yaml_reference",
            2,
            8,
        ),
        (
            "services:\n  app: &base # comment\n    image: example",
            "unsupported_yaml_reference",
            3,
            5,
        ),
        (
            "services:\n  app:\n    image: !private example",
            "invalid_syntax",
            3,
            12,
        ),
        (
            "services:\n  app:\n    image: a\n    image: b",
            "duplicate_key",
            4,
            5,
        ),
        ("services: {app: {image: on}}", "invalid_syntax", 1, 25),
        ("services: {app: {!!str image: demo}}", "invalid_key", 1, 17),
        ("services: {app: {image: .nan}}", "invalid_scalar", 1, 25),
    ] {
        let (report, candidate) = mapping::convert(CONFIGURATION, text);
        assert!(candidate.is_none());
        assert!(
            report
                .fields
                .iter()
                .any(|f| f.code == code && f.line == line && f.column == col),
            "{text} {:?}",
            report.fields
        );
    }
    let doc = parser::parse(CONFIG, "{");
    assert_eq!((doc.fields[0].line, doc.fields[0].column), (0, 0));
}

#[test]
fn refused_workloads_never_become_partial_candidates() {
    for text in [
        "services: {app: {build: '../../outside'}}",
        "services: {app: {image: sample, command: 'echo $HOME'}}",
        "services: {app: {image: sample, environment: ['A=a','A=b']}}",
        "services: {app: {image: sample, volumes: ['../src:/app']}}",
        "services: {app: {image: sample, networks: [lan]}}\nnetworks: {lan: {external: true}}",
        "services: {app: {image: sample, x-extra: 'private'}}",
        "services: {app: {image: sample, volumes: [{type: bind, source: ../.git, target: /app, bind: {create_host_path: false}}]}}",
    ] {
        let (report, candidate) = mapping::convert(CONFIGURATION, text);
        assert!(!report.complete && candidate.is_none(), "{text}");
    }
}

#[test]
fn late_input_changes_or_layout_changes_invalidate_the_snapshot() {
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "hack-config-preview-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = root.join(".hack");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("hack.config.json"), CONFIGURATION).unwrap();
    let path = dir.join("docker-compose.yml");
    let text = "services: {app: {image: example}}";
    fs::write(&path, text).unwrap();
    let selected = acquire::Sources::read(&root).unwrap();
    assert!(selected.fresh(&root));
    let replacement = root.join("other");
    fs::write(&replacement, text).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert!(!selected.fresh(&root));
    let selected = acquire::Sources::read(&root).unwrap();
    fs::write(&path, text.replace("example", "changed")).unwrap();
    assert!(!selected.fresh(&root));
    let selected = acquire::Sources::read(&root).unwrap();
    fs::write(root.join(".env"), "").unwrap();
    assert!(!selected.fresh(&root));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn compatibility_validation_checks_values_including_refused_collections() {
    for value in [
        "yes",
        "0xA_B",
        "1_000",
        "10:15",
        "0o644",
        "2026-01-03T15:20:59Z",
        "!!map {x: y}",
    ] {
        let doc = parser::parse(COMPOSE, &format!("k: {value}"));
        assert!(doc.value.is_none(), "{value}");
        assert_eq!(doc.fields[0].code, "invalid_syntax", "{value}");
    }
    for value in ["2026-01-03Tother", "1e1_2", "0o7_7", "3:60", "10:10:67"] {
        let doc = parser::parse(COMPOSE, &format!("k: {value}"));
        assert_eq!(doc.value.unwrap()["k"], value);
    }
}
