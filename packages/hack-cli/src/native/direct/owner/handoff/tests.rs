use super::*;
use crate::{
    compose::{Compose, NativeHooks},
    native::direct::review,
    saved::direct::{
        Phase,
        tests::{fixture, sample},
    },
};
use std::{
    fs,
    os::fd::{AsFd, OwnedFd},
    process::{Command, Stdio},
    sync::atomic::AtomicUsize,
};

#[test]
fn shutdown_checks_inputs_again_when_the_worker_requests_the_frame() {
    const CASE: &str = "private-handoff";
    if std::env::args().any(|v| v == CASE) {
        let mut peer = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        let parent = unsafe { libc::getppid() };
        let result = accept(&mut peer, parent as u32);
        if std::env::var_os("EXPECT_DELIVERY").is_some() {
            assert!(matches!(result, Some(None)));
        } else {
            assert!(result.is_none());
        }
        return;
    }
    for mode in ["current", "edited", "cancelled"] {
        let (_tmp, p, home) = fixture();
        review::tests::example(&p);
        fs::write(p.dir.join("hack.config.json"),r#"{"name":"shop","dev_host":"shop.hack.local","lifecycle":{"down":{"before":["true"]}}}"#).unwrap();
        let source = p.dir.join("hack.env.default.yaml");
        let layer = "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    ORIGIN: selected\n";
        fs::write(&source, layer).unwrap();
        let exe = std::env::current_exe().unwrap();
        let signal = AtomicUsize::new(0);
        let client = Client {
            project: &p,
            branch: None,
            home: &home,
            binary: &exe,
            pin: RuntimeFile::open(&exe).unwrap(),
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let mut store = Store::open(&p, &home, None, true).unwrap();
        let held = store.acquire().unwrap();
        let mut run = sample(&store);
        store.publish(&held, run.clone()).unwrap();
        run.direct.phase = Phase::Idle;
        store.publish(&held, run.clone()).unwrap();
        run.direct.phase = Phase::Starting;
        run.run = "4".repeat(32);
        store.publish(&held, run.clone()).unwrap();
        let compose = Compose::read(&p, &p.root).unwrap();
        let hooks = NativeHooks::prepare(
            &p,
            home.parent().unwrap(),
            &compose,
            None,
            None,
            &signal,
            true,
        )
        .unwrap();
        let delivery = Delivery::prepare(&hooks).unwrap();
        match mode {
            "edited" => fs::write(&source, layer.replace("selected", "changed")).unwrap(),
            "cancelled" => {
                signal.store(libc::SIGTERM as usize, std::sync::atomic::Ordering::Release)
            }
            _ => (),
        }
        let (mut peer, worker) = UnixStream::pair().unwrap();
        let mut command = Command::new(&exe);
        command.env_clear().current_dir(&p.root).args([
            "--exact",
            concat!(
                module_path!(),
                "::shutdown_checks_inputs_again_when_the_worker_requests_the_frame"
            )
            .split_once("::")
            .unwrap()
            .1,
            CASE,
            "--quiet",
        ]);
        if mode == "current" {
            command.env("EXPECT_DELIVERY", "1");
        }
        let mut child = command
            .stdin(Stdio::from(OwnedFd::from(worker)))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        drop(command);
        let result = delivery.send(&mut peer, &mut child, &client, &store, &run);
        drop(peer);
        let worker = child.wait().unwrap();
        assert_eq!(result.is_some(), mode == "current", "{mode}");
        assert!(worker.success(), "{mode}");
    }
}

#[test]
fn a_worker_rejects_a_changed_helper_epoch_in_the_selected_home() {
    const CASE: &str = "candidate-handoff";
    if !std::env::args().any(|v| v == CASE) {
        let (_tmp, project, native) = fixture();
        let home = project.root.parent().unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .current_dir(home)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home)
            .env("TMPDIR", home)
            .env(
                "HACK_GLOBAL_CONFIG_PATH",
                home.join("caller/hack.config.json"),
            )
            .env("HACK_NATIVE_BINARY", home.join("hack-native"))
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_NATIVE_HOME", native)
            .env("HACK_CANDIDATE_CLI_HOME", home.join("next"))
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::a_worker_rejects_a_changed_helper_epoch_in_the_selected_home"
                )
                .split_once("::")
                .unwrap()
                .1,
                CASE,
                "--quiet",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        assert!(home.join("checked").is_file());
        return;
    }
    let root = std::env::current_dir().unwrap();
    let home = crate::native::selected_cli_home().unwrap();
    assert_eq!(home, root.join("next"));
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let (_base, p, native) = fixture();
    review::tests::example(&p);
    let check = r#"test "$HACK_HOME" -ef "$HOME/next" && test "$HACK_NATIVE_HOME" -ef "$HOME/native" && test -z "$HACK_GLOBAL_CONFIG_PATH$HACK_CANDIDATE_DEFAULT$HACK_CANDIDATE_CLI_HOME$HACK_CANDIDATE_NATIVE_HOME""#;
    let cfg = serde_json::json!({"name":"shop","dev_host":"shop.hack.local","lifecycle":{
        "up":{"before":[check]},
        "sharedHelpers":[{"name":"preview","enabled":false,"port":32817,"upstreamEnv":"ORIGIN","command":["false"],"env":["ORIGIN"],"identityPath":"/ready"}]
    }});
    fs::write(p.dir.join("hack.config.json"), cfg.to_string()).unwrap();
    let compose = Compose::read(&p, &p.root).unwrap();
    let signal = AtomicUsize::new(0);
    let parent = NativeHooks::prepare(&p, &home, &compose, None, None, &signal, true).unwrap();
    assert!(parent.before(&signal, || Some(())).is_ok());
    let observed = parent.receipt(&signal).unwrap().unwrap();
    let store = Store::open(&p, &native, None, true).unwrap();
    let mut run = sample(&store);
    run.direct.phase = Phase::Starting;
    let accept =
        || NativeHooks::for_worker(&p, &home, &compose, None, &run, None, &signal).unwrap();
    let worker = accept();
    assert_eq!(worker.receipt(&signal).unwrap().as_ref(), Some(&observed));
    let epoch = home.join("shared-helpers/.instances/shop.session-epoch");
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&epoch)
        .unwrap()
        .write_all(b"changed")
        .unwrap();
    assert!(parent.shutdown_batch(&signal).is_none());
    assert!(worker.receipt(&signal).is_none());
    assert!(worker.mark_stopping(&signal, &run).is_none());
    assert_ne!(accept().receipt(&signal).unwrap().as_ref(), Some(&observed));
    assert!(!root.join("caller").exists());
    assert!(!root.join(".hack").exists());
    fs::write(root.join("checked"), b"").unwrap();
}
