mod common;
use common::Fixture;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
};

fn project(text: &str) -> (Fixture, PathBuf) {
    let f = Fixture::new();
    for name in ["docker", "hack-cli-compat", "bun"] {
        f.script(name, "echo unexpected >> \"$HOME/unexpected\";exit 81");
    }
    let file = f.path.join(".hack/docker-compose.yml");
    fs::write(&file, text).unwrap();
    (f, file)
}
fn add(f: &Fixture, args: &[&str], code: i32) -> Value {
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args(["service", "add"])
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{args:?}");
    assert!(!f.path.join("unexpected").exists());
    assert!(!f.path.join("state/projects.json").exists());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn exact_preview_does_not_touch_the_checkout_and_stale_revision_cannot_write() {
    let (f, path) = project("services: {}\n");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let before = path.metadata().unwrap().ino();
    let preview = &add(&f, &["postgres", "--dry-run"], 0)["data"];
    assert_eq!(path.metadata().unwrap().ino(), before);
    assert!(!f.path.join(".hack/.internal").exists());
    assert_eq!(preview["saved"], false);
    assert_eq!(preview["schema"], "hack.service-add.v1");
    assert_eq!(
        preview["credentials"],
        serde_json::json!(["POSTGRES_PASSWORD"])
    );
    let revision = preview["revision"].as_str().unwrap();
    // Fixed vector from the TypeScript splicer, including both hunk boundaries.
    assert_eq!(
        revision,
        "8b8fff3c2aa0e7507b14738c2d3eb4b85da334e46f549db7d5c220c1b29a7491"
    );
    let diff = preview["diff"].as_str().unwrap();
    assert!(diff.contains("@@ -1,1 +1,7 @@") && diff.contains("@@ -1,0 +8,2 @@"));
    let input = "# user edit\nservices: {}\n";
    fs::write(&path, input).unwrap();
    let args = ["postgres", "--expect-revision", revision];
    assert_eq!(add(&f, &args, 1)["error"]["code"], "E_REQUEST_CONFLICT");
    assert_eq!(fs::read_to_string(&path).unwrap(), input);
    fs::write(&path, "services: {}\n").unwrap();
    let saved = &add(&f, &args, 0)["data"];
    assert_eq!(saved["revision"], revision);
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["diff"], diff);
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("POSTGRES_PASSWORD: null")
    );
    assert_eq!(add(&f, &args, 1)["error"]["code"], "E_PATH_CONFLICT");
}

#[test]
fn legacy_checkout_keeps_crlf_comments_named_volume_order_and_unrelated_lines() {
    let text = "# Header\r\nservices:\r\n    # retained\r\n    web: { image: 'example/web' } # inline\r\n# Volumes\r\nvolumes: {} # local\r\n";
    let (f, _) = project(text);
    fs::rename(f.path.join(".hack"), f.path.join(".dev")).unwrap();
    let saved = &add(&f, &["mongodb", "--name", "db.test"], 0)["data"];
    assert_eq!(saved["file"], ".dev/docker-compose.yml");
    let diff = saved["diff"].as_str().unwrap();
    assert!(!diff.contains("example/web"));
    assert!(diff.contains("@@ -4,0 +5,5 @@\n+    \"db.test\":\r\n"));
    let actual = fs::read_to_string(f.path.join(".dev/docker-compose.yml")).unwrap();
    let expected=text.replace("# Volumes","    \"db.test\":\r\n      image: mongo:8\r\n      volumes:\r\n        - db.test-db:/data/db\r\n        - db.test-configdb:/data/configdb\r\n# Volumes").replace("volumes: {} # local\r\n","volumes:  # local\r\n  db.test-db: {}\r\n  db.test-configdb: {}\r\n");
    assert_eq!(actual, expected);
}

#[test]
fn comments_implicit_null_and_document_end_obey_the_reference_ranges() {
    let (f, file) = project("services:\n");
    add(&f, &["redis", "--dry-run"], 0);
    add(&f, &["mailpit", "--dry-run"], 0);
    let before = "# note\nservices:\n  web:\n    image: base\n    # trailing\n# footer\n";
    fs::write(&file, before).unwrap();
    add(&f, &["redis"], 0);
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .starts_with(&format!("{before}  redis:\n"))
    );
    fs::write(&file, "name: sample\n...\n# footer\n").unwrap();
    add(&f, &["redis"], 0);
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .ends_with("  redis-data: {}\n...\n# footer\n")
    );
    fs::write(&file, "services:\n  web: {}").unwrap();
    let preview = add(&f, &["mailpit", "--dry-run"], 0);
    assert!(
        preview["data"]["diff"]
            .as_str()
            .unwrap()
            .contains("\\ No newline at end of file")
    );
}

#[test]
fn unsupported_layouts_collisions_and_unsafe_paths_are_terminal() {
    let (f, file) = project("");
    for (source, code) in [
        ("services: {web: {}}\n", "E_CONFIG_INVALID"),
        ("services: &base\n  web: {}\n", "E_CONFIG_INVALID"),
        ("include: other.yaml\nservices: {}\n", "E_CONFIG_INVALID"),
        ("services:\n  <<: {web: {}}\n", "E_CONFIG_INVALID"),
        ("services:\n  'redis': {}\n", "E_PATH_CONFLICT"),
        (
            "services: {}\nvolumes:\n  redis-data: {}\n",
            "E_PATH_CONFLICT",
        ),
    ] {
        fs::write(&file, source).unwrap();
        assert_eq!(add(&f, &["redis"], 1)["error"]["code"], code);
        assert_eq!(fs::read_to_string(&file).unwrap(), source);
    }
    let outside = f.path.join("outside.yaml");
    fs::write(&outside, "services: {}\n").unwrap();
    fs::remove_file(&file).unwrap();
    symlink(&outside, &file).unwrap();
    assert_eq!(add(&f, &["redis"], 1)["error"]["code"], "E_PERMISSION");
    assert_eq!(fs::read_to_string(outside).unwrap(), "services: {}\n");
}

#[test]
fn authored_only_and_mixed_projects_have_distinct_refusals() {
    let (f, file) = project("services: {}\n");
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"schema_version":1}"#,
    )
    .unwrap();
    assert_eq!(
        add(&f, &["redis"], 1)["error"]["code"],
        "E_NATIVE_PROJECT_CONFLICT"
    );
    fs::remove_file(file).unwrap();
    assert_eq!(
        add(&f, &["redis"], 1)["error"]["code"],
        "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    assert!(!f.path.join(".hack/.internal").exists());
}

#[test]
fn missing_sections_and_unterminated_scalars_do_not_change_existing_values() {
    let (f, file) = project("");
    for source in [
        "volumes:\n  previous: {}",
        "volumes:\n",
        "volumes: # here\n",
        "services:\n",
    ] {
        fs::write(&file, source).unwrap();
        add(&f, &["redis"], 0);
        let doc: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(doc["services"].as_mapping().unwrap().len(), 1);
        assert!(doc["volumes"]["redis-data"].is_mapping());
    }
    for marker in ["|", ">", "|+ # preserve"] {
        let src = format!(
            "services:\n  app:\n    image: example/web\n    environment:\n      MESSAGE: {marker}\n        hello"
        );
        fs::write(&file, &src).unwrap();
        add(&f, &["redis"], 0);
        let content = fs::read_to_string(&file).unwrap();
        assert!(content.ends_with("\n        hello"));
        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&content).unwrap();
        assert_eq!(doc["services"]["app"]["environment"]["MESSAGE"], "hello");
    }
}

#[test]
fn candidate_save_uses_only_the_activated_registry_and_rechecks_the_preview() {
    let (f, caller) = project("name: caller\nservices: {}\n");
    let active = f.path.join("candidate");
    let other = f.path.join("other");
    fs::create_dir(&active).unwrap();
    fs::create_dir_all(other.join(".hack")).unwrap();
    let file = other.join(".hack/docker-compose.yml");
    fs::write(&file, "name: selected\nservices: {}\n").unwrap();
    let row = |root: &std::path::Path| {
        serde_json::json!({"version":1,"projects":[{
            "id":"example","name":"lab","repoRoot":root,
            "projectDir":root.join(".hack"),"projectDirName":".hack",
            "createdAt":"2026-01-01T00:00:00Z"
        }]})
        .to_string()
    };
    let caller_registry = f.path.join(".hack/projects.json");
    let selected_registry = active.join("projects.json");
    fs::write(&caller_registry, row(&f.path)).unwrap();
    fs::write(&selected_registry, row(&other)).unwrap();
    let invoke = |args: &[&str], conflict: bool, code| {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &active)
            .env("HACK_CANDIDATE_NATIVE_HOME", active.join("native"))
            .env("HACK_NATIVE_BINARY", active.join("hack-native"))
            .args(["service", "add", "redis", "--project", "lab", "--json"])
            .args(args);
        if conflict {
            cmd.env("HACK_NATIVE_HOME", f.path.join("wrong"));
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert!(!f.path.join("unexpected").exists());
        assert!(!active.join("native").exists());
        assert_eq!(
            fs::read_to_string(&caller).unwrap(),
            "name: caller\nservices: {}\n"
        );
        assert_eq!(fs::read_to_string(&caller_registry).unwrap(), row(&f.path));
        assert_eq!(fs::read_to_string(&selected_registry).unwrap(), row(&other));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let preview = invoke(&["--dry-run"], false, 0);
    let revision = preview["data"]["revision"].as_str().unwrap();
    let save = ["--expect-revision", revision];
    assert_eq!(invoke(&save, true, 1)["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "name: selected\nservices: {}\n"
    );
    let edited = "# changed\nname: selected\nservices: {}\n";
    fs::write(&file, edited).unwrap();
    assert_eq!(
        invoke(&save, false, 1)["error"]["code"],
        "E_REQUEST_CONFLICT"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
    let fresh = invoke(&["--dry-run"], false, 0);
    let current = fresh["data"]["revision"].as_str().unwrap();
    assert_ne!(current, revision);
    assert_eq!(
        invoke(&["--expect-revision", current], false, 0)["data"]["saved"],
        true
    );
    let saved = fs::read_to_string(file).unwrap();
    assert!(saved.starts_with("# changed\nname: selected\n"));
    assert!(saved.contains("redis:"));
}

#[test]
fn catalog_resolves_checkout_aliases_without_searching_their_physical_parents() {
    let (f, file) = project("services: {}\n");
    let other = f.path.join("second");
    fs::create_dir_all(other.join(".hack")).unwrap();
    fs::create_dir(other.join("child")).unwrap();
    let other_file = other.join(".hack/docker-compose.yml");
    fs::write(&other_file, "name: second\nservices: {}\n").unwrap();
    fs::write(other.join(".hack/hack.config.json"), r#"{"name":"second"}"#).unwrap();
    symlink(&other, f.path.join("link")).unwrap();
    symlink(other.join("child"), f.path.join("leaf")).unwrap();
    let preview = add(
        &f,
        &["redis", "--dry-run", "--path", "link/child/future"],
        0,
    );
    let revision = preview["data"]["revision"].as_str().unwrap();
    assert!(!other.join(".hack/.internal").exists());
    let saved = add(
        &f,
        &["redis", "--path", "link", "--expect-revision", revision],
        0,
    );
    assert_eq!(saved["data"]["saved"], true);
    assert_eq!(fs::read_to_string(&file).unwrap(), "services: {}\n");
    let updated = fs::read_to_string(&other_file).unwrap();
    assert!(updated.contains("redis:"));
    // The lexical parent of leaf is the original project.
    add(&f, &["postgres", "--path", "leaf"], 0);
    assert!(fs::read_to_string(&file).unwrap().contains("postgres:"));
    assert_eq!(fs::read_to_string(&other_file).unwrap(), updated);
    let redirected = f.path.join("redirected");
    fs::create_dir(&redirected).unwrap();
    symlink(f.path.join(".hack"), redirected.join(".hack")).unwrap();
    assert_eq!(
        add(&f, &["mysql", "--path", "redirected"], 1)["error"]["code"],
        "E_PERMISSION"
    );
}

#[test]
fn simultaneous_catalog_edits_preserve_every_writer() {
    use std::process::Stdio;
    let (f, file) = project("services: {}\n");
    let children = ["redis", "postgres", "mysql", "mongodb", "minio", "mailpit"].map(|id| {
        f.cmd()
            .args(["service", "add", id, "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for child in children {
        assert!(child.wait_with_output().unwrap().status.success());
    }
    let doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(doc["services"].as_mapping().unwrap().len(), 6);
    assert_eq!(doc["volumes"].as_mapping().unwrap().len(), 6);
    assert!(!f.path.join("unexpected").exists());
}
