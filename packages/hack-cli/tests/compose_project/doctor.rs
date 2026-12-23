//! Simulated Docker only. No project command or real service can be invoked.
use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

const FILE: &str = ".hack/.internal/compose.env.override.yml";
const OLDER: &str = "services:\n  web:\n    environment:\n      OMITTED_NAME: private-synthetic\n      ANOTHER: private-synthetic\n  db:\n    environment:\n      THIRD: private-synthetic\n";

fn prepare() -> Fixture {
    let f = fixture();
    f.script(
        "hack-cli-compat",
        "echo replay >> \"$HOME/replay\"; exit 42",
    );
    f.script(
        "docker",
        r#"
        test -z "${HACK_ENV_SECRET_KEY+x}"
        case "$1" in
            compose) echo 2.34.4 ;;
            info) echo fixture-daemon ;;
            *) exit 1 ;;
        esac
    "#,
    );
    fs::create_dir_all(f.path.join(".hack/.internal")).unwrap();
    f
}
fn seed(f: &Fixture, text: &str) {
    let file = f.path.join(FILE);
    fs::write(&file, text).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
}
fn audit(f: &Fixture) -> Value {
    let out = cmd(f, "doctor")
        .env("HACK_ENV_SECRET_KEY", "test-marker-only")
        .output()
        .unwrap();
    let data = decode(&out)["data"].clone();
    assert!(out.status.success(), "{out:?}");
    assert!(!f.path.join("replay").exists());
    for marker in ["OMITTED_NAME", "private-synthetic", "test-marker-only"] {
        assert!(!String::from_utf8_lossy(&out.stdout).contains(marker));
        assert!(!String::from_utf8_lossy(&out.stderr).contains(marker));
    }
    assert_eq!(data["schema"], 1);
    assert_eq!(data["engine"], "compose");
    let rows = data["checks"].as_array().unwrap();
    for state in ["ok", "warn", "error"] {
        assert_eq!(
            data["counts"][state],
            rows.iter().filter(|r| r["status"] == state).count()
        );
    }
    for row in rows {
        assert!(row["id"].is_string() && row["area"].is_string() && row["scope"].is_string());
        assert!(row["durationMs"].is_number() && row["fix"]["args"].is_array());
    }
    rows.iter()
        .find(|r| r["id"] == "compose env at rest")
        .unwrap()
        .clone()
}
fn fix(f: &Fixture) {
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args(["doctor", "--fix", "--no-interactive"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("private-synthetic"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private-synthetic"));
    assert!(!f.path.join("replay").exists());
}

#[test]
fn report_counts_only_then_remove_legacy_generated_values_once() {
    let f = prepare();
    seed(&f, OLDER);
    let result = audit(&f);
    assert_eq!(result["status"], "warn");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("3 literal env value(s) for 2 service(s)")
    );
    assert_eq!(fs::read_to_string(f.path.join(FILE)).unwrap(), OLDER);
    let refused = cmd(&f, "doctor").arg("--fix").output().unwrap();
    assert!(!refused.status.success());
    assert_eq!(decode(&refused)["ok"], false);
    assert_eq!(fs::read_to_string(f.path.join(FILE)).unwrap(), OLDER);
    fix(&f);
    assert!(!f.path.join(FILE).exists());
    assert_eq!(audit(&f)["status"], "ok");
    fix(&f);
    assert!(!f.path.join(FILE).exists());
}

#[test]
fn unknown_symlinked_or_reference_only_overrides_are_never_repair_targets() {
    let f = prepare();
    let path = f.path.join(FILE);
    for text in [
        "services:\n  web:\n    image: scratch\n    environment:\n      OMITTED_NAME: private-synthetic\n",
        "services:\n  web:\n    environment:\n      OMITTED_NAME: ${OMITTED_NAME}\n",
        "broken yaml: [",
    ] {
        seed(&f, text);
        audit(&f);
        fix(&f);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    let dest = f.path.join("user-data");
    fs::rename(&path, &dest).unwrap();
    fs::write(&dest, OLDER).unwrap();
    symlink(&dest, &path).unwrap();
    assert_eq!(audit(&f)["status"], "warn");
    fix(&f);
    assert!(path.is_symlink());
    assert_eq!(fs::read_to_string(dest).unwrap(), OLDER);
}

#[test]
fn a_leftover_aside_is_reported_even_without_an_active_override() {
    let f = prepare();
    let aside = f.path.join(
        ".hack/.internal/.compose.env.override.yml.00000000-0000-4000-8000-000000000000.remove",
    );
    fs::write(aside, OLDER).unwrap();
    let report = audit(&f);
    assert_eq!(report["status"], "warn");
    assert!(report["detail"].as_str().unwrap().contains("1 leftover"));
}

#[test]
fn selected_gitignore_preserves_index_and_user_rules_and_wont_follow_a_link() {
    let f = prepare();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .env("HOME", &f.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&f.path)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    let file = f.path.join(".hack/.gitignore");
    let user = "# additional rules\nscratch.cfg\n";
    fs::write(&file, user).unwrap();
    git(&["add", ".hack/.gitignore"]);
    let index = f.path.join(".git/index");
    let before = fs::read(&index).unwrap();
    let fix = || {
        cmd(&f, "doctor")
            .args(["--fix", "--only", "hack gitignore", "--yes"])
            .output()
            .unwrap()
    };
    let out = fix();
    let data = decode(&out)["data"].clone();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        data["fix"],
        json!({"id":"hack gitignore","changed":true,"confirmed":true})
    );
    assert_eq!(data["checks"].as_array().unwrap().len(), 1);
    let managed = fs::read_to_string(&file).unwrap();
    assert!(managed.contains(user) && managed.contains(".internal/"));
    let again = fix();
    assert!(again.status.success());
    assert_eq!(decode(&again)["data"]["fix"]["changed"], false);
    assert_eq!(fs::read_to_string(&file).unwrap(), managed);
    let unrelated = f.path.join("user-rules");
    fs::rename(&file, &unrelated).unwrap();
    symlink(&unrelated, &file).unwrap();
    let refused = fix();
    assert!(!refused.status.success());
    assert_eq!(decode(&refused)["data"]["fix"]["confirmed"], false);
    assert!(file.is_symlink());
    assert_eq!(fs::read_to_string(&unrelated).unwrap(), managed);
    assert_eq!(fs::read(index).unwrap(), before);
    assert!(!f.path.join("replay").exists());
}
