use super::*;
use crate::config::environment::envelope;
use serde_json::json;
use std::{
    fs,
    process::{Command, Stdio},
};

// Run both paths under the same foreign Git environment without changing
// process-wide discovery for other tests.
#[test]
fn native_service_and_hook_use_the_selected_repository_key() {
    const CASE: &str = "native-hook-selected-repository";
    if std::env::args().any(|v| v == CASE) {
        use crate::{config::ExecutionEnv, project::Project};
        let root = std::env::current_dir().unwrap();
        let project = || Project::exact(&root, &root.join(".hack")).unwrap();
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        let signal = &AtomicUsize::new(0);
        let service = ExecutionEnv::native(project(), home.clone(), None, signal).unwrap();
        let hook = ExecutionEnv::native_hook(project(), home, None, None, signal).unwrap();
        for env in [service, hook] {
            let values = env.lifecycle_values(signal).unwrap();
            assert!(values.get("MESSAGE").is_some_and(|s| s == "selected"));
            // The detached owner reopens a local key. Nothing crosses the pipe.
            assert!(env.shutdown_batch(signal).unwrap().is_none());
        }
        return;
    }
    let (_fixture, project, home) = crate::saved::direct::tests::fixture();
    for dir in [&project.root, &home] {
        assert!(
            Command::new("git")
                .args(["init", "-q", "--template="])
                .env_clear()
                .env("HOME", &home)
                .env("PATH", "/usr/bin:/bin")
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
    }
    let key = envelope::generate_key().unwrap();
    let id = envelope::new_id().unwrap();
    let sealed = envelope::seal(
        &key,
        "selected",
        &envelope::Context {
            id: Some(&id),
            layer: "default",
            scope: "global",
            name: "MESSAGE",
        },
    )
    .unwrap();
    let layer = json!({"version":2,"id":id,"environment":"default","secretsprovider":"project_key","values":{
        "global":{"MESSAGE":{"secure":sealed}}
    }});
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(project.root.join(".git/.hack.secret.key"))
        .unwrap()
        .write_all(key.as_bytes())
        .unwrap();
    fs::write(
        project.dir.join("docker-compose.yml"),
        "name: example\nservices: {web: {image: example}}\n",
    )
    .unwrap();
    fs::write(
        project.dir.join("hack.config.json"),
        r#"{"name":"example"}"#,
    )
    .unwrap();
    fs::write(
        project.dir.join("hack.env.default.yaml"),
        serde_yaml_ng::to_string(&layer).unwrap(),
    )
    .unwrap();
    let check = |root: &std::path::Path| {
        let status = Command::new(std::env::current_exe().unwrap())
            .current_dir(root)
            .env_clear()
            .env("HOME", &home)
            .env("GIT_DIR", home.join(".git"))
            .env("GIT_WORK_TREE", &home)
            .env("PATH", "/usr/bin:/bin")
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::native_service_and_hook_use_the_selected_repository_key"
                )
                .split_once("::")
                .unwrap()
                .1,
                CASE,
                "--quiet",
            ])
            .status()
            .unwrap();
        assert!(status.success());
    };
    check(&project.root);

    // The same Compose document can run on either engine. A tracked
    // named overlay never shadows the default in a nested project.
    let nested = project.root.join("apps/api");
    let dir = nested.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    for name in [
        "docker-compose.yml",
        "hack.config.json",
        "hack.env.default.yaml",
    ] {
        fs::copy(project.dir.join(name), dir.join(name)).unwrap();
    }
    fs::write(
        dir.join("hack.env.local.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    MESSAGE: other\n",
    )
    .unwrap();
    assert!(
        Command::new("git")
            .args(["add", "--force", "--", ".hack/hack.env.local.yaml"])
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&nested)
            .status()
            .unwrap()
            .success()
    );
    check(&nested);
}

// Run with no developer env or repository, even if the test runner was
// launched with an override. The two roles use an ephemeral fixture key.
#[test]
fn owner_accepts_only_the_selected_global_winners() {
    const CASE: &str = "hook-delivery-fixture";
    if std::env::args().any(|v| v == CASE) {
        let root = std::env::current_dir().unwrap();
        let signal = &AtomicUsize::new(0);
        let layer = root.join(".hack/hack.env.default.yaml");
        let load = || Layers::load(&root, None, None, signal).unwrap().0;
        let settings = json!({"name":"test","lifecycle":{"down":{"before":["true"]}}});
        if let Ok(key) = std::env::var("HACK_ENV_SECRET_KEY") {
            let id = envelope::new_id().unwrap();
            let cell = |scope, name, value| {
                envelope::seal(
                    &key,
                    value,
                    &envelope::Context {
                        id: Some(&id),
                        layer: "default",
                        scope,
                        name,
                    },
                )
                .unwrap()
            };
            let doc = json!({"version":2,"id":id,"environment":"default","secretsprovider":"project_key","values":{
                "global":{"PUBLIC":"fixture","MESSAGE":{"secure":cell("global","MESSAGE","selected")}},
                "app":{"PRIVATE":{"secure":cell("app","PRIVATE","service-only")}},
                "host":{"LOCAL":{"secure":cell("host","LOCAL","host-only")}}
            }});
            fs::write(&layer, serde_yaml_ng::to_string(&doc).unwrap()).unwrap();
            let mut source = load();
            source
                .unlock_for_hooks(&root, [("global", false)], signal)
                .unwrap();
            let batch = source
                .hook_batch(&settings, false, signal)
                .unwrap()
                .unwrap();
            assert!(batch.values.len() == 1 && batch.values["MESSAGE"] == "selected");
            let mut target = load();
            target
                .unlock_for_hooks(&root, [("global", true)], signal)
                .unwrap();
            let dedicated = target.hook_batch(&settings, true, signal).unwrap().unwrap();
            assert!(dedicated.values.len() == 2 && dedicated.values["LOCAL"] == "host-only");
            assert!(dedicated.binding != batch.binding);
            let bytes = Zeroizing::new(serde_json::to_vec(&batch).unwrap());
            let text = std::str::from_utf8(&bytes).unwrap();
            for excluded in [
                key.as_str(),
                "host-only",
                "service-only",
                "PUBLIC",
                "HACK_ENV_SECRET_KEY",
            ] {
                assert!(!text.contains(excluded));
            }
            use std::io::Write;
            use std::os::fd::AsFd;
            let mut peer = std::os::unix::net::UnixStream::from(
                std::io::stdin().as_fd().try_clone_to_owned().unwrap(),
            );
            #[cfg(direct_authored)]
            let authored = {
                let targets = selected_shutdown_targets();
                let mut graph = load();
                graph
                    .unlock_for_hooks(&root, [("global", true), ("app", true)], signal)
                    .unwrap();
                let batch = graph
                    .authored_batch("first", &targets, true, signal)
                    .unwrap();
                let wire = Zeroizing::new(serde_json::to_vec(&batch).unwrap());
                let text = std::str::from_utf8(&wire).unwrap();
                assert!(
                    batch.values.len() == 2
                        && text.contains("host-only")
                        && text.contains("service-only")
                );
                for item in [
                    key.as_str(),
                    "PRIVATE",
                    "MESSAGE",
                    "selected",
                    "PUBLIC",
                    "LOCAL",
                    "fixture",
                    "hack.env",
                ] {
                    assert!(!text.contains(item));
                }
                batch
            };
            #[cfg(direct_authored)]
            let bytes = Zeroizing::new(serde_json::to_vec(&(&batch, &authored)).unwrap());
            peer.write_all(&bytes).unwrap();
            return;
        }
        #[cfg(not(direct_authored))]
        let mut batch: HookBatch = serde_json::from_reader(std::io::stdin().lock()).unwrap();
        #[cfg(direct_authored)]
        let (mut batch, mut authored): (HookBatch, HookBatch) =
            serde_json::from_reader(std::io::stdin().lock()).unwrap();
        #[cfg(direct_authored)]
        {
            let targets = selected_shutdown_targets();
            let accept = |id: &str, batch: &HookBatch| {
                let mut source = load();
                source.accept_authored(&root, id, &targets, true, batch, signal)?;
                Some(source)
            };
            let selected = accept("first", &authored).unwrap();
            assert!(accept("other", &authored).is_none());
            let binding = |key: &str, scope: &str| {
                BTreeMap::from([("COPY".to_string(), (key.to_owned(), scope.to_owned(), true))])
            };
            let a = selected
                .selected_values("app", true, &binding("PRIVATE", "app"))
                .unwrap();
            let b = selected
                .selected_values("global", true, &binding("LOCAL", "host"))
                .unwrap();
            assert!(a["PRIVATE"] == "service-only" && b["LOCAL"] == "host-only");
            assert!(
                selected
                    .selected_values("global", true, &binding("MESSAGE", "global"))
                    .is_none()
            );
            authored.values.insert("extra".into(), "extra".into());
            assert!(accept("first", &authored).is_none());
            authored.values.remove("extra");
            authored.values.remove("0");
            assert!(accept("first", &authored).is_none());
        }
        let accept = |batch: &HookBatch| {
            let mut source = load();
            source.accept_hooks(&root, &settings, false, batch, signal)?;
            Some(source)
        };
        let selected = accept(&batch).unwrap();
        assert!(
            load()
                .accept_hooks(&root, &settings, true, &batch, signal)
                .is_none()
        );
        let values = selected.values("global", false).unwrap();
        assert!(
            values.len() == 2 && values["MESSAGE"] == "selected" && values["PUBLIC"] == "fixture"
        );
        assert!(selected.values("app", false).is_none());
        assert!(selected.values("global", true).is_none());
        assert!(selected.hook_batch(&settings, false, signal).is_none());
        assert!(
            load()
                .accept_hooks(&root, &json!({"name":"changed"}), false, &batch, signal)
                .is_none()
        );
        for field in ["PRIVATE", "LOCAL", "PUBLIC", "HACK_ENV_SECRET_KEY"] {
            batch.values.insert(field.to_owned(), "not-selected".into());
            assert!(accept(&batch).is_none());
            batch.values.remove(field);
        }
        let value = batch.values.remove("MESSAGE").unwrap();
        assert!(accept(&batch).is_none());
        batch.values.insert("MESSAGE".into(), value);
        let old = fs::read_to_string(&layer).unwrap();
        fs::write(&layer, old.replace("fixture", "changed")).unwrap();
        assert!(selected.recheck(signal).is_none());
        assert!(accept(&batch).is_none());
        nested_owner(&root, &old, &settings, &batch);
        return;
    }
    let (_fixture, p, home) = crate::saved::direct::tests::fixture();
    let child = || {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.current_dir(&p.root)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::owner_accepts_only_the_selected_global_winners"
                )
                .split_once("::")
                .unwrap()
                .1,
                CASE,
                "--quiet",
            ]);
        cmd
    };
    let (producer, consumer) = std::os::unix::net::UnixStream::pair().unwrap();
    use std::os::fd::OwnedFd;
    let mut receiving = child()
        .stdin(Stdio::from(OwnedFd::from(consumer)))
        .spawn()
        .unwrap();
    let key = envelope::generate_key().unwrap();
    let sent = child()
        .env("HACK_ENV_SECRET_KEY", &*key)
        .stdin(Stdio::from(OwnedFd::from(producer)))
        .status()
        .unwrap();
    let received = receiving.wait().unwrap();
    assert!(sent.success() && received.success());
}

// The actual frame arrived with no key in the owner's environment. Check
// discovery on both kinds of nested checkout, including a late root key.
fn nested_owner(
    root: &std::path::Path,
    layer: &str,
    settings: &serde_json::Value,
    batch: &HookBatch,
) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};

    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(root)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid"
                ])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q", "-b", "main", "--template="]);
    git(&["commit", "-qm", "fixture", "--allow-empty"]);
    git(&["worktree", "add", "-q", "-b", "linked", "copy"]);
    let signal = &AtomicUsize::new(0);
    let prepare = |project: std::path::PathBuf| {
        let dir = project.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hack.env.default.yaml"), layer).unwrap();
        fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
        let mut source = Layers::inspect_project(&project, None, None, signal)
            .unwrap()
            .0;
        let frame = HookBatch {
            binding: source.hook_binding(settings, false).unwrap(),
            values: batch.values.clone(),
        };
        source
            .accept_hooks(&project, settings, false, &frame, signal)
            .unwrap();
        assert!(source.values("global", false).unwrap()["MESSAGE"] == "selected");
        source
    };
    let primary = prepare(root.join("apps/api"));
    let linked = prepare(root.join("copy/apps/api"));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join(".hack.secret.key"))
        .unwrap()
        .write_all(envelope::generate_key().unwrap().as_bytes())
        .unwrap();
    for source in [primary, linked] {
        assert!(source.recheck(signal).is_none());
    }
}

#[cfg(direct_authored)]
fn selected_shutdown_targets() -> BTreeMap<String, BTreeMap<String, String>> {
    BTreeMap::from([
        (
            "global".into(),
            BTreeMap::from([("LOCAL".into(), "host".into())]),
        ),
        (
            "app".into(),
            BTreeMap::from([
                ("PRIVATE".into(), "app".into()),
                ("LOCAL".into(), "host".into()),
            ]),
        ),
    ])
}
