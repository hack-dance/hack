use super::super::{
    owner::launch,
    state::Admission,
    submit::{Launch, Start},
};
use super::*;
use hack_runtime_core::Candidate;
use std::time::{Duration, Instant};

#[test]
fn failed_starts_only_stop_the_same_owner_and_never_retry_up() {
    for mode in ["lost", "cancel", "owner", "unknown", "prepare"] {
        let (_base, p, h) = fixture();
        review::tests::example(&p);
        let path = respond(
            &h,
            r#"
        cd "$2"
        printf '%s\n' "$5" >> calls
        cat >/dev/null
        case "$5" in
          check) echo '{"eligible":true}' ;;
          enroll) echo '{"enrolled":true}' ;;
          up)
              case "$(cat mode)" in
                cancel) touch dispatched; exec sleep 10 ;;
                owner) for p in .hack-local/frontend-finalization/*/*/active.json; do mv "$p" saved; cp saved "$p"; done ;;
              esac
              echo '{' ;;
          ps) if test "$(cat mode)" = unknown;then echo '{';else cat view;fi ;;
          down) cat idle ;;
          *) exit 25 ;;
        esac"#,
        );
        fs::write(h.join("mode"), mode).unwrap();
        let signal = AtomicUsize::new(0);
        let candidate = Candidate::discover_installed(&h).unwrap();
        let client = Client {
            project: &p,
            branch: None,
            home: &h,
            binary: &path,
            pin: RuntimeFile::open(&path).unwrap(),
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let options = review::tests::options(&p, h.parent().unwrap());
        let launch_config = Launch {
            candidate: &candidate,
            options,
            timeout_ms: 60_000,
            shared_source: true,
            tag_mode: None,
        };
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let held = store.acquire().unwrap();
        let review = launch_config.review(&client).unwrap();
        let change = Start {
            launch: &launch_config,
            client: &client,
            review: &review,
            lock: &held,
        };
        let Some(Admission::Fresh(run)) = change.bind(&mut store, mode == "prepare") else {
            panic!("expected fresh")
        };
        let mut state = view();
        state["plan"] = json!(review.id);
        if mode == "cancel" {
            state["phase"] = json!("starting");
            state["boot"] = Value::Null;
        }
        fs::write(h.join("view"), state.to_string()).unwrap();
        for key in ["services", "forwards", "routes", "containers", "completed"] {
            state[key] = json!([]);
        }
        state["boot"] = Value::Null;
        state["phase"] = json!("idle");
        state["ready"] = json!(false);
        state["running"] = json!(false);
        fs::write(h.join("idle"), state.to_string()).unwrap();
        std::thread::scope(|scope| {
            if mode == "cancel" {
                scope.spawn(|| {
                    let until = Instant::now() + Duration::from_secs(4);
                    while !h.join("dispatched").exists() {
                        assert!(Instant::now() < until);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    use std::os::unix::fs::OpenOptionsExt;
                    let stack = hack_runtime_core::provider::direct_vmm::project_stack_dir(
                        &candidate,
                        &format!("d{}", &run.owner[..16]),
                    )
                    .unwrap();
                    fs::create_dir_all(&stack).unwrap();
                    fs::set_permissions(&stack, fs::Permissions::from_mode(0o700)).unwrap();
                    let held = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(stack.join(".stack.lock"))
                        .unwrap();
                    held.lock().unwrap();
                    signal.store(libc::SIGINT as usize, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(450));
                    assert_eq!(
                        fs::read_to_string(h.join("calls")).unwrap(),
                        "check\nenroll\nup\n"
                    );
                    drop(held);
                });
            }
            assert!(
                launch(
                    &h.join("missing"),
                    &change,
                    &mut store,
                    &run,
                    Default::default()
                )
                .is_none()
            );
        });
        let current = store.run().unwrap();
        assert_eq!(current.owner, run.owner);
        assert_eq!(current.run, run.run);
        let (phase, expected) = match mode {
            "prepare" => (Phase::Idle, ""),
            "owner" => (Phase::Starting, "up\n"),
            "unknown" => (Phase::Starting, "up\nps\n"),
            _ => (Phase::Idle, "up\nps\ndown\n"),
        };
        assert_eq!(current.direct.phase, phase, "{mode}");
        assert_eq!(
            fs::read_to_string(h.join("calls")).unwrap(),
            format!("check\nenroll\n{expected}"),
            "{mode}"
        );
        if mode == "cancel" {
            assert_eq!(
                interrupted_exit(&signal),
                Some(std::process::ExitCode::from(130))
            );
        }
    }
}

#[test]
fn wait_for_a_provisional_stack_neither_creates_nor_follows_a_lock() {
    use hack_runtime_core::provider::direct_vmm::{project_stack_dir, wait_for_launch};
    use std::os::unix::fs::{OpenOptionsExt, symlink};
    let (_base, _p, h) = fixture();
    let candidate = Candidate::discover_installed(&h).unwrap();
    let owner = "8".repeat(32);
    let root = project_stack_dir(&candidate, &format!("d{}", &owner[..16])).unwrap();
    let check = |cancel: bool| wait_for_launch(&candidate, &owner, Duration::ZERO, || cancel);
    assert!(check(false).is_ok());
    assert!(!root.exists());
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join(".stack.lock");
    assert!(check(false).is_ok());
    assert!(!path.exists());
    let lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    lock.lock().unwrap();
    assert!(check(false).is_err());
    // A child forked by another test can hold this descriptor until exec.
    // Keep a copy alive to verify that unlocking works before the last close.
    let inherited = lock.try_clone().unwrap();
    lock.unlock().unwrap();
    drop(lock);
    assert!(check(true).is_err());
    assert!(check(false).is_ok());
    drop(inherited);
    let original = root.join("other");
    assert!(
        wait_for_launch(&candidate, &owner, Duration::ZERO, || {
            fs::rename(&path, &original).unwrap();
            symlink(&original, &path).unwrap();
            false
        })
        .is_err()
    );
    assert!(check(false).is_err());
}
