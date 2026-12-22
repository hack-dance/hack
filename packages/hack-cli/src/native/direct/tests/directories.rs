use super::*;
use hack_runtime_core::Candidate;

const CONFIG: &str =
    r#"{"name":"shop","dev_host":"shop.hack.local","localDirectories":["src/node_modules"]}"#;
const VOLUME: &str = "hack-local-src-node-modules-8ecfeda9";

fn definition(project: &Project, mounts: &str) {
    fs::write(project.dir.join("hack.config.json"), CONFIG).unwrap();
    fs::write(
        project.dir.join("docker-compose.yml"),
        format!(
            "name: shop\nservices:\n  web:\n    image: nginx:1.27-alpine\n    volumes: [{mounts}]\n"
        ),
    )
    .unwrap();
}

#[test]
fn only_an_accepted_direct_start_can_create_the_cache_mountpoint() {
    mountpoint(false);
}

#[test]
fn cache_creation_cannot_hide_an_unrelated_source_change() {
    mountpoint(true);
}

fn mountpoint(edit: bool) {
    use super::super::{
        state::Admission,
        submit::{Launch, Start},
    };
    let (_base, project, home) = fixture();
    definition(&project, "../src:/app:ro");
    let path = project.root.join("src/node_modules");
    fs::create_dir(path.parent().unwrap()).unwrap();
    let binary = respond(
        &home,
        r#"
        test "$5" = check || test "$5" = enroll || exit 12
        cat >/dev/null
        if test "$5" = enroll; then echo '{"enrolled":true}';
        elif test -f "$2/pool"; then echo '{"eligible":false}';
        else echo '{"eligible":true}'; fi
    "#,
    );
    let candidate = Candidate::discover_installed(&home).unwrap();
    let signal = AtomicUsize::new(0);
    let armed = std::cell::Cell::new(false);
    let unrelated = project.root.join("src/other");
    let client = Client {
        project: &project,
        branch: None,
        home: &home,
        binary: &binary,
        pin: RuntimeFile::executable(&binary, true).unwrap().0,
        signal: &signal,
        validate: &|| {
            if armed.get() && path.is_dir() && !unrelated.exists() {
                fs::write(&unrelated, "different input").unwrap();
            }
            Some(())
        },
        authority: &|| Some(()),
    };
    let launch = Launch {
        candidate: &candidate,
        options: review::tests::options(&project, home.parent().unwrap()),
        timeout_ms: 600_000,
        shared_source: true,
        tag_mode: Some("offline"),
    };
    let mut store = Store::open(&project, &home, None, true).unwrap();
    let lock = store.acquire().unwrap();
    let review = launch
        .review(&client)
        .expect("a missing leaf can be planned without creating it");
    let change = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    assert!(!path.exists());
    use super::super::directories::Prepared;
    fs::write(home.join("pool"), b"").unwrap();
    assert!(matches!(
        change.prepare_directories(&store, true),
        Some(Prepared::Pool)
    ));
    assert!(!path.exists());
    fs::remove_file(home.join("pool")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(
        change.prepare_directories(&store, true).is_none(),
        "a late directory cannot be adopted"
    );
    fs::remove_dir(&path).unwrap();
    std::os::unix::fs::symlink(&home, &path).unwrap();
    assert!(change.prepare_directories(&store, true).is_none());
    fs::remove_file(&path).unwrap();
    assert!(store.run().is_none());

    let before = launch.review(&client).unwrap();
    let change = Start {
        review: &before,
        ..change
    };
    if edit {
        armed.set(true);
        assert!(change.prepare_directories(&store, true).is_none());
        assert!(path.is_dir() && unrelated.exists());
        assert!(store.run().is_none());
        return;
    }
    let Some(Prepared::Created(next)) = change.prepare_directories(&store, true) else {
        panic!("accepted cache could not be prepared")
    };
    assert_ne!(next.id, before.id);
    let change = Start {
        review: &next,
        ..change
    };
    assert!(matches!(
        change.bind(&mut store, true),
        Some(Admission::Fresh(_))
    ));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(change.current(&store).is_some());
    fs::rename(&path, project.root.join("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(change.current(&store).is_none());
}

#[test]
fn local_directories_cover_only_the_declared_child_and_bind_the_checkout() {
    let (_base, project, home) = fixture();
    let modules = project.root.join("src/node_modules");
    fs::create_dir_all(&modules).unwrap();
    let candidate = Candidate::discover_installed(&home).unwrap();
    let signal = AtomicUsize::new(0);
    let options = review::tests::options(&project, &home);
    let review = || options.review(&candidate, &signal);
    for (mounts, read_only, count) in [
        ("../src:/app", false, 2),
        (
            "{type: bind, source: ../src, target: /app, read_only: true}",
            true,
            2,
        ),
    ] {
        definition(&project, mounts);
        let cfg: Value = serde_json::from_str(CONFIG).unwrap();
        assert!(
            super::super::directories::Plan::read(&project, &cfg).is_some(),
            "mount planning {mounts}"
        );
        let approved = review().unwrap_or_else(|| panic!("review {mounts}"));
        let source = approved.input.compose().unwrap();
        let doc: Value = serde_json::from_slice(&source.normalized).unwrap();
        let list = doc["services"]["web"]["volumes"].as_array().unwrap();
        assert_eq!(list.len(), count);
        let last = list.last().unwrap();
        assert_eq!(last["type"], "volume");
        assert_eq!(last["source"], VOLUME);
        assert_eq!(last["target"], "/app/node_modules");
        assert_eq!(last.get("read_only").is_some_and(|v| v == true), read_only);
        assert_eq!(doc["volumes"][VOLUME], json!({}));
        assert!(review().is_some_and(|same| same == approved));
        // Changing directory contents is expected. Replacing the directory is not.
        fs::write(modules.join("sentinel"), "original").unwrap();
        assert!(review().is_some_and(|same| same == approved));
        fs::rename(&modules, project.root.join("old")).unwrap();
        assert!(review().is_some_and(|missing| missing != approved));
        assert!(!modules.exists());
        fs::create_dir(&modules).unwrap();
        assert!(review().is_some_and(|next| next != approved));
        fs::remove_file(project.root.join("old/sentinel")).unwrap();
        fs::remove_dir(project.root.join("old")).unwrap();
    }
}

#[test]
fn local_directories_replace_only_an_allowed_exact_bind() {
    let (_base, project, home) = fixture();
    let candidate = Candidate::discover_installed(&home).unwrap();
    let signal = AtomicUsize::new(0);
    let options = review::tests::options(&project, &home);
    fs::create_dir_all(project.root.join("src/generated")).unwrap();
    definition(&project, "../src/generated:/app/cache:ro");
    fs::write(
        project.dir.join("hack.config.json"),
        CONFIG.replace("node_modules", "generated"),
    )
    .unwrap();
    let approved = options
        .review(&candidate, &signal)
        .expect("ordinary directory bind");
    let doc: Value = serde_json::from_slice(&approved.input.compose().unwrap().normalized).unwrap();
    assert_eq!(
        doc["services"]["web"]["volumes"],
        json!([{
            "type":"volume", "source": "hack-local-src-generated-f53fca45", "target":"/app/cache", "read_only":true
        }])
    );

    // The raw Compose document must pass the original source checks even
    // when the normalized document would replace the entire mount.
    fs::create_dir(project.root.join("src/node_modules")).unwrap();
    definition(&project, "../src/node_modules:/app/cache:ro");
    assert!(options.review(&candidate, &signal).is_none());
}

#[test]
fn local_directories_never_guess_ownership_or_follow_an_alias() {
    let (_base, project, home) = fixture();
    let modules = project.root.join("src/node_modules");
    fs::create_dir_all(&modules).unwrap();
    let candidate = Candidate::discover_installed(&home).unwrap();
    let signal = AtomicUsize::new(0);
    let options = review::tests::options(&project, &home);
    let review = || options.review(&candidate, &signal);
    for mounts in [
        "../src:/app, other:/app/node_modules",
        "../src:/app, ../src:/app/node_modules/cache",
        "../src:/app, other:/app",
        "../src:/app:ro,z",
        "../src:/app:delegated",
        "../src:/app/../app",
        "../src:/etc, $OTHER:/somewhere",
        "../src:/app, {type: bind, source: .., target: /private, bind: {create_host_path: true}}",
        "../other:/app",
        "../src:/app, hack-local-src-node-modules-8ecfeda9:/other",
    ] {
        definition(&project, mounts);
        assert!(review().is_none(), "{mounts}");
    }
    definition(&project, "../src:/app");
    let file = project.dir.join("docker-compose.yml");
    let raw = fs::read_to_string(&file).unwrap();
    for tail in [
        format!("volumes:\n  {VOLUME}: {{}}\n"),
        "    volumes_from: [other]\n".into(),
        "    tmpfs: [/app/node_modules]\n".into(),
    ] {
        fs::write(&file, format!("{raw}{tail}")).unwrap();
        assert!(review().is_none());
    }
    fs::write(&file, raw).unwrap();
    assert!(review().is_some());
    fs::rename(&modules, project.root.join("outside")).unwrap();
    std::os::unix::fs::symlink(project.root.join("outside"), &modules).unwrap();
    assert!(review().is_none());
    assert!(!project.dir.join(".internal/native-runs").exists());
}

#[test]
fn local_directories_retain_each_branch_notice_without_trusting_the_record() {
    use super::super::directories::{Plan, Visit};
    let (_base, project, home) = fixture();
    let _store = Store::open(&project, &home, None, true).unwrap();
    let path = project.dir.join(".internal/native-local-directories.json");
    let cfg: Value = serde_json::from_str(CONFIG).unwrap();
    fs::create_dir_all(project.root.join("src/node_modules")).unwrap();
    definition(&project, "../src:/app:ro");
    let plan = Plan::read(&project, &cfg).unwrap();
    let current = || Some(());
    plan.remember(&project, None, Visit::Start, || None);
    assert!(!path.exists());
    plan.remember(&project, None, Visit::Start, current);
    let first = fs::read(&path).unwrap();
    let expected = format!("web /app/node_modules {VOLUME} ro");
    let record: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(record, json!({"version":1,"instances":{"":[expected]}}));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        plan.remember(&project, None, Visit::Running, current)
            .is_none()
    );
    assert!(
        plan.remember(&project, Some("constructor"), Visit::Running, current)
            .is_some_and(|msg| msg.contains("run hack restart"))
    );
    assert_eq!(fs::read(&path).unwrap(), first);
    plan.remember(&project, Some("constructor"), Visit::Start, current);
    let changed = Plan::default().remember(&project, None, Visit::Restart, current);
    assert!(changed.is_some_and(|msg| msg.contains("this restart applies")));
    let record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        record,
        json!({"version":1,"instances":{"":[],"constructor":[expected]}})
    );
    fs::write(&path, "unrecognized").unwrap();
    plan.remember(&project, None, Visit::Start, current);
    assert_eq!(fs::read_to_string(&path).unwrap(), "unrecognized");
    assert!(Plan::read(&project, &cfg).is_some_and(|again| again == plan));
}
