//! Both the preview and the recovery journal are wire contracts with older CLIs.
mod common;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
};

fn fixture(compose: &str) -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("work")).unwrap();
    fs::rename(f.path.join(".hack"), f.path.join("work/.hack")).unwrap();
    f.script("hack-cli-compat", "exit 85");
    fs::write(f.path.join("work/.hack/docker-compose.yml"), compose).unwrap();
    f
}
const SINGLE: &str = "services:\n  web:\n    image: scratch\n    env_file: [.env]\n";
const SAMPLE: &str = "SIZE=12\nBANNER='two words'\n";
fn migrate(f: &Fixture, args: &[&str], status: i32) -> Value {
    let output = f
        .cmd()
        .current_dir(f.path.join("work"))
        .env("HACK_HOME", f.path.join("private"))
        .args(["env", "migrate", "--json"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(status));
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}
#[test]
fn migration_checks_base_metadata_before_reporting_complete_or_writing_a_journal() {
    for name in ["hack.env.default.yaml", "hack.env.local.yaml"] {
        let f = fixture("services:\n  web:\n    image: scratch\n");
        let dir = f.path.join("work/.hack");
        let path = dir.join(name);
        for text in [
            "secretsprovider: project_key\nvalues: {}\n",
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    broken: hidden-fixture\n",
            "version: 2\nsecretsprovider: project_key\nvalues: {}\n",
            "version: 1\nvalues: [\n",
        ] {
            fs::write(&path, text).unwrap();
            for args in [&[][..], &["--apply"], &["--cleanup"]] {
                let report = migrate(&f, args, 1);
                assert_eq!(report["error"]["code"], "E_UNEXPECTED");
                assert_eq!(
                    report["error"]["message"],
                    "Cannot prepare env migration: an input is unreadable, malformed or unsafe; values omitted."
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), text);
                assert!(!dir.join(".internal").exists());
                assert!(!dir.join(".hack-staging").exists());
                assert!(!f.path.join("private/env-migrations").exists());
            }
        }
    }
}

#[test]
fn migration_does_not_open_an_unselected_overlay() {
    let f = fixture("services:\n  web:\n    image: scratch\n");
    let dir = f.path.join("work/.hack");
    fs::write(
        dir.join("hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues: {}\n",
    )
    .unwrap();
    fs::write(dir.join("hack.env.qa.yaml"), "invalid: [").unwrap();
    let report = migrate(&f, &[], 0);
    assert_eq!(report["data"]["status"], "complete");
    assert_eq!(report["data"]["files"], serde_json::json!([]));
    assert!(!f.path.join("private").exists());
}

fn git(f: &Fixture, args: &[&str]) {
    assert!(
        Command::new("git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &f.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(f.path.join("work"))
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}
#[test]
fn previews_are_read_only_and_cleanup_does_not_offer_referenced_inputs() {
    let f = fixture(SINGLE);
    fs::write(f.path.join("work/.hack/.env"), SAMPLE).unwrap();
    let data = &migrate(&f, &[], 0)["data"];
    assert_eq!(data["action"], "preview");
    assert_eq!(data["status"], "ready");
    assert_eq!(data["project"]["serviceNames"], serde_json::json!(["web"]));
    assert_eq!(data["dryRun"], true);
    assert_eq!(data["files"].as_array().unwrap().len(), 6);
    for (item, (name, action)) in data["files"].as_array().unwrap().iter().zip([
        (".hack-staging/.gitignore", "write"),
        (".gitignore", "write"),
        ("hack.env.local.yaml", "write"),
        ("hack.env.default.yaml", "write"),
        ("docker-compose.yml", "change"),
        (".env", "removable"),
    ]) {
        assert_eq!(
            item["path"],
            f.path.join("work/.hack").join(name).to_str().unwrap()
        );
        assert_eq!(item["action"], action);
        assert_eq!(item["tracked"], false);
    }
    assert_eq!(
        data["files"][2]["keys"],
        serde_json::json!(["BANNER", "SIZE"])
    );
    assert!(!data.to_string().contains("two words"));
    assert_eq!(
        migrate(&f, &["--cleanup"], 0)["data"]["files"],
        serde_json::json!([])
    );
    assert!(!f.path.join("private").exists());
    assert!(!f.path.join("work/.hack/.hack-staging").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("work/.hack/docker-compose.yml")).unwrap(),
        SINGLE
    );
}

#[test]
fn consent_does_not_authorize_widening_the_audience_or_changing_precedence() {
    let f = fixture("services: {web: {env_file: .env}, worker: {image: scratch}}");
    fs::write(f.path.join("work/.hack/.env"), SAMPLE).unwrap();
    for (compose, reason) in [
        (
            "services: {web: {env_file: .env}, worker: {image: scratch}}",
            "does not list",
        ),
        (
            "services: {web: {env_file: .env, environment: [SIZE=1]}}",
            "Compose environment sets",
        ),
        (
            "services: {web: {env_file: [.env, .env]}}",
            "repeated env_file",
        ),
    ] {
        fs::write(f.path.join("work/.hack/docker-compose.yml"), compose).unwrap();
        let result = migrate(&f, &["--apply", "--accept-tracked-env-changes"], 1);
        assert_eq!(result["error"]["code"], "E_CONFIG_INVALID");
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
        assert!(!result.to_string().contains("two words"));
    }
    assert!(!f.path.join("work/.hack/hack.env.local.yaml").exists());
    assert!(!f.path.join("private").exists());
}

#[test]
fn only_differing_overlay_keys_are_written_and_selection_must_be_equivalent() {
    let f = fixture("services: {api: {env_file: [.env, .env.qa]}}");
    fs::write(f.path.join("work/.hack/.env"), SAMPLE).unwrap();
    fs::write(
        f.path.join("work/.hack/.env.qa"),
        "BANNER='two words'\nSIZE=42\n",
    )
    .unwrap();
    let missing = migrate(&f, &[], 1);
    assert!(
        missing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("without --env")
    );
    fs::write(
        f.path.join("work/.hack/hack.config.json"),
        r#"{"env":{"defaultOverlay":"qa"}}"#,
    )
    .unwrap();
    let data = &migrate(&f, &[], 0)["data"];
    let overlay = data["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["path"]
                .as_str()
                .unwrap()
                .ends_with("/hack.env.qa.local.yaml")
        })
        .unwrap();
    assert_eq!(overlay["keys"], serde_json::json!(["SIZE"]));
    fs::write(
        f.path.join("work/.hack/docker-compose.yml"),
        "services: {api: {env_file: [.env.qa, .env]}}",
    )
    .unwrap();
    assert!(
        migrate(&f, &[], 1)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("order of Compose env_file")
    );
}

#[test]
fn invalid_dotenv_and_unsafe_staging_never_expose_values() {
    let f = fixture(SINGLE);
    for input in [
        "bad_private=hidden_test",
        "GOOD=hidden_test # comment",
        "GOOD=\"$hidden_test\"",
        "DOCKER_HOST=hidden_test",
    ] {
        fs::write(f.path.join("work/.hack/.env"), input).unwrap();
        let error = migrate(&f, &[], 1);
        assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
        assert!(!error.to_string().contains("hidden_test"));
        assert!(!error.to_string().contains("bad_private"));
    }
    fs::write(f.path.join("work/.hack/.env"), SAMPLE).unwrap();
    symlink(
        f.path.join("work/.hack"),
        f.path.join("work/.hack/.hack-staging"),
    )
    .unwrap();
    assert_eq!(
        migrate(&f, &["--apply"], 1)["error"]["code"],
        "E_UNEXPECTED"
    );
    assert!(!f.path.join("work/.hack/.gitignore").exists());
}

#[test]
fn tracked_compose_needs_consent_and_tracked_dotenv_is_retained() {
    let f = fixture(SINGLE);
    fs::write(f.path.join("work/.hack/.env"), SAMPLE).unwrap();
    git(&f, &["init", "-q"]);
    git(&f, &["add", ".hack/.env", ".hack/docker-compose.yml"]);
    let preview = migrate(&f, &[], 0);
    let files = preview["data"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 5);
    assert_eq!(files[4]["tracked"], true);
    assert!(
        migrate(&f, &["--apply"], 1)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--accept-tracked-env-changes")
    );
    assert!(!f.path.join("private").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("work/.hack/docker-compose.yml")).unwrap(),
        SINGLE
    );
}

#[test]
fn a_bad_journal_does_not_turn_into_a_fresh_plan() {
    let f = fixture(SINGLE);
    let document = migrate(&f, &[], 0);
    let file = std::path::Path::new(document["data"]["journalPath"].as_str().unwrap());
    let slot = file.parent().unwrap();
    fs::create_dir_all(slot).unwrap();
    for dir in [slot, slot.parent().unwrap()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap()
    }
    fs::write(file, r#"{"state":"complete","invalid":"hidden_test"}"#).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    let error = migrate(&f, &["--apply"], 1);
    assert_eq!(error["error"]["code"], "E_UNEXPECTED");
    assert!(!error.to_string().contains("hidden_test"));
    assert!(!f.path.join("work/.hack/hack.env.default.yaml").exists());
}

fn applied(f: &Fixture) -> (std::path::PathBuf, std::path::PathBuf) {
    let data = migrate(f, &["--apply"], 0);
    assert_eq!(data["data"]["status"], "applied");
    assert_eq!(data["data"]["payloadCleanup"], "complete");
    assert!(!data.to_string().contains("two words"));
    (
        data["data"]["journalPath"].as_str().unwrap().into(),
        data["data"]["manifestPath"].as_str().unwrap().into(),
    )
}
#[test]
fn apply_locks_private_files_captures_the_preimage_and_preserves_legacy_inputs() {
    use std::os::unix::fs::MetadataExt;
    let f = fixture(SINGLE);
    let dir = f.path.join("work/.hack");
    fs::write(dir.join(".env"), SAMPLE).unwrap();
    let (journal, manifest) = applied(&f);
    let read = |path: &std::path::Path| {
        let meta = fs::metadata(path).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        let raw = fs::read_to_string(path).unwrap();
        assert!(!raw.contains("two words"));
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    let j = read(&journal);
    let m = read(&manifest);
    assert_eq!(j["state"], "complete");
    assert_eq!(m["purpose"], "env-migration");
    assert_eq!(
        m["entries"].as_array().unwrap().len(),
        j["sources"].as_array().unwrap().len()
    );
    assert!(j["writes"].as_array().unwrap().iter().all(
        |v| v["done"] == true && !std::path::Path::new(v["payload"].as_str().unwrap()).exists()
    ));
    let entry = m["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["path"].as_str().unwrap().ends_with("/docker-compose.yml"))
        .unwrap();
    let blob = manifest
        .parent()
        .unwrap()
        .join("blobs")
        .join(entry["before"]["sha256"].as_str().unwrap());
    assert_eq!(fs::read_to_string(blob).unwrap(), SINGLE);
    assert_ne!(entry["before"], entry["after"]);
    assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), SAMPLE);
    assert_eq!(
        fs::metadata(dir.join("hack.env.local.yaml"))
            .unwrap()
            .mode()
            & 0o777,
        0o600
    );
    assert!(
        !fs::read_to_string(dir.join("hack.env.default.yaml"))
            .unwrap()
            .contains("SIZE")
    );
    assert!(
        fs::read_to_string(dir.join("hack.env.local.yaml"))
            .unwrap()
            .contains("BANNER: two words")
    );
    assert!(
        !fs::read_to_string(dir.join("docker-compose.yml"))
            .unwrap()
            .contains("env_file")
    );
    assert_eq!(
        migrate(&f, &["--apply"], 0)["data"]["status"],
        "already_complete"
    );
    assert_eq!(
        migrate(&f, &["--cleanup"], 0)["data"]["files"][0]["action"],
        "removable"
    );
    assert!(
        migrate(&f, &["--cleanup", "--apply"], 1)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("hack up")
    );
    assert!(dir.join(".env").exists());
}

#[test]
fn an_identical_overlay_needs_no_new_layer() {
    let f = fixture("services: {web: {env_file: [.env, .env.qa]}}");
    let dir = f.path.join("work/.hack");
    fs::write(dir.join(".env"), SAMPLE).unwrap();
    fs::write(dir.join(".env.qa"), "SIZE=12\n").unwrap();
    applied(&f);
    assert!(!dir.join("hack.env.qa.yaml").exists());
    assert!(!dir.join("hack.env.qa.local.yaml").exists());
    assert_eq!(migrate(&f, &[], 0)["data"]["status"], "complete");
}

#[test]
fn recovery_storage_inside_a_checkout_is_rejected_before_writes() {
    let f = fixture(SINGLE);
    let dir = f.path.join("work/.hack");
    fs::write(dir.join(".env"), SAMPLE).unwrap();
    let result = f
        .cmd()
        .env("HACK_HOME", dir.join("private"))
        .current_dir(f.path.join("work"))
        .args(["env", "migrate", "--apply", "--json"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("outside Git working trees")
    );
    assert!(!dir.join("private").exists());
    assert!(!dir.join(".hack-staging").exists());
}

#[test]
fn interruption_with_a_busy_layer_is_resumable_but_cannot_commit_after_source_drift() {
    interrupted(false);
    interrupted(true);
}
fn interrupted(declared: bool) {
    use std::{
        os::unix::fs::MetadataExt,
        process::Stdio,
        time::{Duration, Instant},
    };
    let f = fixture(SINGLE);
    let root = f.path.join("work");
    let dir = root.join(".hack");
    if declared {
        fs::write(dir.join("hack.env.json"), CONTRACT).unwrap()
    }
    let lock = dir.join(".internal/hack.env.local.yaml.lock");
    fs::create_dir(dir.join(".internal")).unwrap();
    fs::write(dir.join(".env"), SAMPLE).unwrap();
    fs::write(&lock, format!("{}\n", std::process::id())).unwrap();
    let preview = migrate(&f, &[], 0);
    let file = std::path::Path::new(preview["data"]["journalPath"].as_str().unwrap());
    let mut child = f
        .cmd()
        .current_dir(&root)
        .env("HACK_HOME", f.path.join("private"))
        .args(["env", "migrate", "--apply", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let read = || {
        fs::read(file)
            .ok()
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
    };
    let ready = loop {
        if let Some(j) = read()
            && j["writes"][1]["done"] == true
        {
            break true;
        }
        if started.elapsed() >= Duration::from_secs(8) || child.try_wait().unwrap().is_some() {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if child.try_wait().unwrap().is_none() {
        // SAFETY: the unreaped child is this fixture's private CLI.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    }
    let interrupted = child.wait_with_output().unwrap();
    assert!(ready);
    assert_eq!(interrupted.status.code(), Some(130));
    assert!(interrupted.stdout.is_empty() && interrupted.stderr.is_empty());
    let j = read().unwrap();
    assert_eq!(j["state"], "applying");
    assert!(!dir.join("hack.env.local.yaml").exists());
    fs::remove_file(lock).unwrap();
    fs::write(dir.join(".env"), "SIZE=23\n").unwrap();
    let drift = migrate(&f, &["--apply"], 1);
    assert!(
        drift["error"]["message"]
            .as_str()
            .unwrap()
            .contains("input changed")
    );
    assert!(!dir.join("hack.env.local.yaml").exists());
    fs::write(dir.join(".env"), SAMPLE).unwrap();

    // Reproduce the other crash boundary: rename committed but the journal
    // still records this entry as pending. Never replace the inode again.
    let payload = j["writes"][2]["payload"].as_str().unwrap();
    let layer = dir.join("hack.env.local.yaml");
    fs::copy(payload, &layer).unwrap();
    let inode = fs::metadata(&layer).unwrap().ino();
    let (_, manifest) = applied(&f);
    assert_eq!(j["manifestPath"], manifest.to_str().unwrap());
    assert_eq!(fs::metadata(&layer).unwrap().ino(), inode);
    assert_eq!(read().unwrap()["state"], "complete");
}

fn startup_fixture() -> Fixture {
    let f = fixture(SINGLE);
    let dir = f.path.join("work/.hack");
    fs::write(dir.join(".env"), SAMPLE).unwrap();
    fs::set_permissions(dir.join(".env"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        r#"{"name":"app","dev_host":"app.hack","internal":{"dns":false,"tls":false}}"#,
    )
    .unwrap();
    f.script("docker",r#"
echo "$1" >> "$HOME/reached"
case "$1" in
 info) echo fixture-daemon;;
 compose)
   case " $* " in
     *" ps "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"Name\":\"app-web-1\",\"Project\":\"app\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}";;
     *" up "*|*" down "*) if test -f "$HOME/late"; then echo '# edit' >> "$HOME/.hack/hack.env.local.yaml"; fi; if test -f "$HOME/fail"; then exit 7; fi; if test "${SIZE:-}" != "12"; then exit 81; fi;;
     *" version "*) echo 2.36.2;;
   esac ;;
 ps) case " $* " in *" --all --no-trunc "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}";; esac ;;
 inspect) echo '{"Id":"a1","State":{"Status":"running","StartedAt":"2026-01-02T00:00:00Z"}}';;
esac
exit 0
"#);
    f
}

fn run_project(f: &Fixture, args: &[&str]) -> std::process::Output {
    let root = f.path.join("work");
    f.cmd()
        .current_dir(&root)
        .env("HOME", &root)
        .env("HACK_HOME", f.path.join("private"))
        .arg("--no-interactive")
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

const CLEAN: &[&str] = &["--cleanup", "--apply"];
fn journal_state(path: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_whole_start_allows_only_validated_cleanup_and_rollback_restores_the_originals() {
    let f = startup_fixture();
    let (journal, manifest) = applied(&f);
    let dir = f.path.join("work/.hack");
    let result = run_project(&f, &["up", "-d"]);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("mode 0644"));
    assert_eq!(
        journal_state(&journal)["validated"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::set_permissions(dir.join(".env"), fs::Permissions::from_mode(0o600)).unwrap();
    let done = migrate(&f, CLEAN, 0);
    assert_eq!(done["data"]["status"], "cleaned");
    assert_eq!(
        done["data"]["removed"][0],
        dir.join(".env").to_str().unwrap()
    );
    assert!(!dir.join(".env").exists());
    assert_eq!(migrate(&f, CLEAN, 0)["data"]["status"], "already_cleaned");
    let rollback = ["--rollback-manifest", manifest.to_str().unwrap()];
    assert_eq!(migrate(&f, &rollback, 0)["data"]["status"], "restored");
    assert_eq!(journal_state(&journal)["state"], "rolled_back");
    assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), SAMPLE);
    assert_eq!(
        fs::read_to_string(dir.join("docker-compose.yml")).unwrap(),
        SINGLE
    );
    assert!(!dir.join("hack.env.local.yaml").exists());
    assert_eq!(migrate(&f, &rollback, 0)["data"]["status"], "restored");
}

#[test]
fn a_failed_scoped_or_raced_start_cannot_validate_cleanup() {
    for mode in ["fail", "scope", "late"] {
        let f = startup_fixture();
        let (journal, _) = applied(&f);
        let root = f.path.join("work");
        fs::write(root.join(mode), "").unwrap();
        let args: &[&str] = if mode == "scope" {
            &["up", "-d", "web"]
        } else {
            &["up", "-d"]
        };
        let result = run_project(&f, args);
        assert_eq!(result.status.success(), mode == "scope", "{mode}");
        assert!(root.join("reached").exists());
        assert!(journal_state(&journal).get("validated").is_none());
        let error = migrate(&f, CLEAN, 1);
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("hack up")
        );
        assert_eq!(fs::read_to_string(root.join(".hack/.env")).unwrap(), SAMPLE);
    }
}

#[test]
fn cleanup_rechecks_delivery_and_refuses_post_start_edits_before_any_removal() {
    let f = startup_fixture();
    let (journal, _) = applied(&f);
    let dir = f.path.join("work/.hack");
    assert!(run_project(&f, &["up", "-d"]).status.success());
    let layer = dir.join("hack.env.local.yaml");
    let text = fs::read_to_string(&layer).unwrap();
    fs::write(&layer, text.replace("two words", "replaced value")).unwrap();
    for (phase, message) in ["layers changed", "delivery changed"].iter().enumerate() {
        if phase == 1 {
            assert!(run_project(&f, &["up", "-d"]).status.success());
        }
        let result = migrate(&f, CLEAN, 1);
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains(message)
        );
        assert!(!result.to_string().contains("replaced value"));
        assert_eq!(journal_state(&journal)["state"], "complete");
        assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), SAMPLE);
    }
}

#[test]
fn a_rollback_preserves_later_edits_only_with_explicit_consent() {
    let f = startup_fixture();
    let (_, manifest) = applied(&f);
    let layer = f.path.join("work/.hack/hack.env.local.yaml");
    fs::write(&layer, "# late edit\n").unwrap();
    let args = ["--rollback-manifest", manifest.to_str().unwrap()];
    let error = migrate(&f, &args, 1);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("changed file")
    );
    assert_eq!(fs::read_to_string(&layer).unwrap(), "# late edit\n");
    let restored = migrate(&f, &[args[0], args[1], "--preserve-changes"], 0);
    let paths = restored["data"]["preserved"].as_array().unwrap();
    let kept = paths
        .iter()
        .find(|p| p["path"] == layer.to_str().unwrap())
        .unwrap();
    let path = std::path::Path::new(kept["backupPath"].as_str().unwrap());
    assert!(path.starts_with(manifest.parent().unwrap().join("displaced")));
    assert_eq!(fs::read_to_string(path).unwrap(), "# late edit\n");
    assert!(!layer.exists());
}

#[test]
fn materialized_names_and_permission_warnings_do_not_expose_values() {
    let f = startup_fixture();
    applied(&f);
    let output = run_project(&f, &["env", "list"]);
    assert!(output.status.success() && output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        response["materialized_keys"],
        serde_json::json!(["BANNER", "SIZE"])
    );
    assert_eq!(response["storage"]["local_plaintext"]["exists"], true);
    assert!(!response.to_string().contains("two words"));
    let explain = || {
        let response = run_project(&f, &["env", "explain", "SIZE"]);
        assert!(response.status.success());
        let text = String::from_utf8(response.stderr).unwrap();
        assert!(!text.contains("two words"));
        text
    };
    assert!(explain().contains("mode 0644"));
    assert_eq!(explain(), "");
    let file = f.path.join("work/.hack/.env");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(explain().contains("mode 0640"));
    assert!(run_project(&f, &["env", "fix-perms"]).status.success());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(explain().contains("mode 0644"));
}

const CONTRACT: &str = r#"{"version":1,"vars":[{"key":"SIZE","source":"plain_env"},{"key":"BANNER","services":["web"]}]}"#;

#[test]
fn contract_repair_and_cleanup_validate_service_values_then_rollback_restores_inputs() {
    let f = startup_fixture();
    let dir = f.path.join("work/.hack");
    let contract = dir.join("hack.env.json");
    fs::write(&contract, CONTRACT).unwrap();
    let project = dir.join("hack.config.json");
    let mut config = journal_state(&project);
    config["controlPlane"] = serde_json::json!({"secrets":{"backend":"encrypted_file"}});
    fs::write(&project, serde_json::to_vec(&config).unwrap()).unwrap();
    let preview = migrate(&f, &[], 0);
    let planned = preview["data"]["files"].as_array().unwrap();
    assert!(planned.iter().any(
        |v| v["path"] == dir.join("docker-compose.yml").to_str().unwrap()
            && v["action"] == "change"
    ));
    assert!(!dir.join("hack.env.local.yaml").exists());
    let (journal, manifest) = applied(&f);
    assert_eq!(
        migrate(&f, &["--apply"], 0)["data"]["status"],
        "already_complete"
    );
    let layer = dir.join("hack.env.local.yaml");
    let earlier = fs::read_to_string(&layer).unwrap();
    assert!(earlier.contains("web:"));
    assert!(
        migrate(&f, CLEAN, 1)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Start the complete")
    );
    fs::write(&layer, earlier.replace("two words", "changed")).unwrap();
    assert!(run_project(&f, &["up", "-d"]).status.success());
    assert_eq!(
        journal_state(&journal)["validated"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let refused = migrate(&f, CLEAN, 1);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("delivery changed")
    );
    assert!(contract.exists() && dir.join(".env").exists());
    fs::write(&layer, earlier).unwrap();
    assert!(run_project(&f, &["up", "-d"]).status.success());
    let cleaned = migrate(&f, CLEAN, 0);
    assert_eq!(cleaned["data"]["removed"].as_array().unwrap().len(), 2);
    assert!(!contract.exists() && !dir.join(".env").exists());
    migrate(&f, &["--rollback-manifest", manifest.to_str().unwrap()], 0);
    assert_eq!(fs::read_to_string(&contract).unwrap(), CONTRACT);
    assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), SAMPLE);
    assert_eq!(
        fs::read_to_string(dir.join("docker-compose.yml")).unwrap(),
        SINGLE
    );
    assert!(!layer.exists());
}
#[test]
fn service_only_compose_interpolation_keeps_dotenv_and_changed_store_paths_cannot_authorize_rollback()
 {
    let f = startup_fixture();
    let dir = f.path.join("work/.hack");
    fs::write(dir.join("hack.env.json"), CONTRACT).unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        format!("{SINGLE}    command: echo $BANNER\n"),
    )
    .unwrap();
    let (journal, manifest) = applied(&f);
    let mut state = journal_state(&journal);
    assert_eq!(
        state["removable"],
        serde_json::json!([dir.join("hack.env.json")])
    );
    let outside = f.path.join("foreign");
    fs::write(&outside, "keep").unwrap();
    state["store"]["path"] = serde_json::json!(outside);
    fs::write(&journal, serde_json::to_vec(&state).unwrap()).unwrap();
    migrate(
        &f,
        &[
            "--rollback-manifest",
            manifest.to_str().unwrap(),
            "--preserve-changes",
        ],
        1,
    );
    assert_eq!(fs::read_to_string(outside).unwrap(), "keep");
    assert!(dir.join("hack.env.local.yaml").exists());
}

fn first_use(f: &Fixture) -> Command {
    let mut command = f.cmd();
    command
        .current_dir(f.path.join("work"))
        .env("HACK_HOME", f.path.join("private"));
    command
}

#[test]
fn a_first_use_prompt_never_replays_a_choice_or_a_child() {
    for (answer, code, launches, migrated) in [
        ("yes", 0, true, true),
        ("no", 0, true, false),
        ("cancel", 1, false, false),
        ("drift", 1, false, false),
        ("signal", 143, false, false),
    ] {
        let f = startup_fixture();
        let dir = f.path.join("work/.hack");
        fs::write(dir.join("hack.env.json"), CONTRACT).unwrap();
        f.script("hack-cli-compat", r#"echo replay > "$HOME/replay";exit 85"#);
        let mut term = pty::Pty::spawn(first_use(&f).args([
            "env",
            "exec",
            "--service",
            "web",
            "--",
            "/bin/sh",
            "-c",
            r#"test "$SIZE" = 12 && test "$BANNER" = "two words" && echo invoked >> "$HOME/count""#,
        ]));
        term.until(|p| p.sent("Legacy env format detected"));
        match answer {
            "yes" => term.send(b"\r"),
            "no" => term.send(b"n"),
            "cancel" => term.send(b"\x03"),
            "drift" => {
                fs::write(dir.join(".env"), "SIZE=23\nBANNER=changed\n").unwrap();
                term.send(b"y")
            }
            _ => {
                // SAFETY: the harness owns this foreground CLI process.
                assert_eq!(
                    unsafe { libc::kill(term.child.id() as i32, libc::SIGTERM) },
                    0
                )
            }
        }
        term.expect_exit(code);
        assert!(!term.sent("two words"));
        assert!(!f.path.join("replay").exists());
        let count = fs::read_to_string(f.path.join("count")).unwrap_or_default();
        assert_eq!(count, if launches { "invoked\n" } else { "" });
        assert_eq!(dir.join("hack.env.local.yaml").exists(), migrated);
        assert_eq!(term.sent("Migrated legacy env config"), migrated);
        if !migrated {
            assert!(!f.path.join("private/env-migrations").exists(), "{answer}")
        }
    }
}

#[test]
fn reads_and_invalid_stdin_leave_the_legacy_contract_alone() {
    use std::{io::Write, process::Stdio};
    let f = startup_fixture();
    let dir = f.path.join("work/.hack");
    fs::write(dir.join("hack.env.json"), CONTRACT).unwrap();
    for (args, status, expected) in [
        (vec!["get", "SIZE"], 0, "12"),
        (vec!["get", "BANNER"], 1, ""),
        (vec!["get", "BANNER", "--service", "web"], 0, "two words"),
    ] {
        let out = first_use(&f).arg("env").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(status));
        assert_eq!(out.stdout, expected.as_bytes());
    }
    let mut child = first_use(&f)
        .args(["env", "hydrate", "--format", "json", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{bad-input")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("bad-input"));
    assert!(!dir.join("hack.env.local.yaml").exists());
    assert!(!f.path.join("private/env-migrations").exists());
    assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), SAMPLE);
}
