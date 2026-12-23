use super::{
    reference,
    retained::{DOCKER, adopted, register},
};
use std::fs;

const AVAILABLE: &str = r#"
case "$*" in
    'info --format {{.ID}}')
        echo probe >> "$HOME/inventory"
        if test -f "$HOME/change";then
            echo 'services: {}' > "$HOME/.hack/docker-compose.yml"
        fi
        echo fixture-id;exit;;
    'compose version --short') echo v2.29.1;exit;;
esac
touch "$HOME/operation"
"#;

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn published_receipt_selects_compose_for_named_and_local_commands() {
    let ts = reference();
    for named in [false, true] {
        let f = adopted();
        let state = register(&f);
        f.script("docker", &format!("{AVAILABLE}\n{DOCKER}"));
        for (args, expected) in [
            (&["up", "-d", "--json"][..], 0),
            (&["ps", "--json"], 0),
            (&["exec", "--detach", "--json", "api", "--", "true"], 1),
            (&["run", "--detach", "--json", "api", "--", "true"], 1),
            (&["pull", "--json"], 1),
        ] {
            let run = |entry: &std::path::Path| {
                let mut cmd = f.command_at(entry);
                cmd.env("HACK_HOME", &state).arg(args[0]);
                if named {
                    cmd.args(["--project", "demo"]);
                }
                cmd.args(&args[1..]).output().unwrap()
            };
            let original = run(&ts);
            assert_eq!(original.status.code(), Some(expected));
            assert_eq!(run(&f.binary), original, "{args:?}, named={named}");
        }
    }
}

#[test]
#[ignore = "needs an empty standard identity"]
fn late_input_conflict_cannot_start_the_retained_generation() {
    assert_eq!(option_env!("HACK_CLI_STANDARD_NATIVE"), Some(""));
    let f = adopted();
    let dir = f.path.join(".hack/.internal/legacy-compose-adoption-v1");
    let receipt = dir.join("receipt.json");
    let saved = fs::read(&receipt).unwrap();
    fs::write(f.path.join("change"), "").unwrap();
    f.script("docker", &format!("{AVAILABLE}\n{DOCKER}"));
    let out = f.cmd().args(["up", "-d", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("E_COMPOSE_FAILED"));
    assert_eq!(
        fs::read_to_string(f.path.join("inventory")).unwrap(),
        "probe\n"
    );
    assert!(!f.path.join("operation").exists());
    assert_eq!(fs::read(&receipt).unwrap(), saved);
    assert!(!dir.join("mutation.lock").exists());
}

#[test]
#[ignore = "needs an empty standard identity"]
fn late_legacy_input_during_service_verification_refuses_before_the_operation() {
    assert_eq!(option_env!("HACK_CLI_STANDARD_NATIVE"), Some(""));
    let f = adopted();
    let dir = f.path.join(".hack/.internal/legacy-compose-adoption-v1");
    let receipt = dir.join("receipt.json");
    let saved = fs::read(&receipt).unwrap();
    let change = r#"
case "$1 $2" in
   'container inspect')
       mkdir -p "$HOME/.dev"
       echo 'services: {}' > "$HOME/.dev/docker-compose.yml";;
   'container start') touch "$HOME/dispatched";;
esac
"#;
    f.script("docker", &format!("{AVAILABLE}\n{change}\n{DOCKER}"));
    let out = f.cmd().args(["up", "-d", "--json"]).output().unwrap();
    assert!(f.path.join(".dev/docker-compose.yml").is_file());
    assert!(!f.path.join("dispatched").exists());
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(fs::read(&receipt).unwrap(), saved);
    assert!(!dir.join("mutation.lock").exists());
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn adopted_selection_uses_current_settings_before_docker() {
    let ts = reference();
    let f = adopted();
    let path = f.path.join(".hack/hack.project.json");
    let original = fs::read(&path).unwrap();
    f.script("docker", "touch \"$HOME/probed\";exit 61");
    for (kind, code) in [
        ("project", "E_NATIVE_PROJECT_UNSUPPORTED"),
        ("environment", "E_NATIVE_PROJECT_UNSUPPORTED"),
        ("invalid", "E_CONFIG_INVALID"),
        ("removed", "E_UNEXPECTED"),
    ] {
        match kind {
            "project" => fs::write(&path, br#"{"runtime":{"engine":"native"}}"#).unwrap(),
            "invalid" => fs::write(&path, br#"{"runtime":{"engine":"invalid"}}"#).unwrap(),
            "removed" => fs::rename(&path, f.path.join("aside")).unwrap(),
            _ => fs::write(&path, &original).unwrap(),
        }
        let run = |entry: &std::path::Path| {
            let mut cmd = f.command_at(entry);
            if kind == "environment" {
                cmd.env("HACK_RUNTIME_BACKEND", "native");
            }
            cmd.args(["ps", "--json"]).output().unwrap()
        };
        let expected = run(&ts);
        assert_eq!(expected.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&expected.stdout).contains(code));
        assert_eq!(run(&f.binary), expected, "{kind}");
        assert!(!f.path.join("probed").exists());
    }
}
