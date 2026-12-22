use super::super::{environment, input::Input};
use super::*;

fn setup(test: impl FnOnce(&Project, &Path, &mut Store, &Run, &Input)) {
    let (_base, p, h) = fixture();
    review::tests::example(&p);
    let mut store = Store::open(&p, &h, Some("preview"), true).unwrap();
    let run = running(&mut store);
    let current = Input::read(
        &p,
        h.parent().unwrap(),
        Some(run.effective_env_name.clone()),
        &run.profiles,
        super::super::input::Target::Project,
        &AtomicUsize::new(0),
    )
    .unwrap();
    assert!(current.selected(&run));
    let lock = store.acquire().unwrap();
    environment::record(&store, &lock, &run, &current).unwrap();
    drop(lock);
    test(&p, &h, &mut store, &run, &current);
}

#[test]
fn image_receipt_tracks_only_managed_winners_in_this_run_and_branch() {
    setup(|p, h, store, run, initial| {
        let first = store.environment_record().unwrap();
        let raw = std::str::from_utf8(first.bytes().unwrap()).unwrap();
        for item in ["MODE", "public-test", "off-profile", "HACK_SERVICE_NAME"] {
            assert!(!raw.contains(item));
        }
        assert!(environment::warning(store, run, "web", initial).is_none());
        let scoped = Store::open(p, h, None, false).unwrap();
        assert!(scoped.environment_record().unwrap().bytes().is_none());
        let file = p.dir.join("hack.env.default.yaml");
        let before = fs::read_to_string(&file).unwrap();
        fs::write(&file, before.replace("public-test", "changed")).unwrap();
        let signal = AtomicUsize::new(0);
        let current = Input::read(
            p,
            h.parent().unwrap(),
            Some(run.effective_env_name.clone()),
            &run.profiles,
            super::super::input::Target::Project,
            &signal,
        )
        .unwrap();
        let hint = environment::warning(store, run, "web", &current).unwrap();
        assert!(hint.contains("the running service"));
        assert!(hint.contains("hack restart`"));
        assert!(!hint.contains("MODE"));
        assert!(environment::warning(store, run, "admin", &current).is_none());
        let mut unrelated = run.clone();
        unrelated.run = "9".repeat(32);
        assert!(environment::warning(store, &unrelated, "web", &current).is_none());
        let executable = respond(h, "exit 1");
        let client = Client {
            project: p,
            branch: Some("preview"),
            home: h,
            binary: &executable,
            pin: RuntimeFile::open(&executable).unwrap(),
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let cmd = CLI
            .parse(&["ps", "--branch", "preview", "--json"].map(Into::into))
            .unwrap();
        // Status compares only managed bindings. An unreadable file input
        // for the next launch must not hide an existing managed change.
        fs::write(p.dir.join(".env"), "not a dotenv assignment").unwrap();
        let displayed = environment::describe(
            &client,
            store,
            run,
            &cmd,
            ["web", "admin"].into_iter().collect(),
        )
        .unwrap();
        assert_eq!(displayed.stale_services, ["web"]);
        assert_eq!(displayed.reason, Some("fingerprint_changed"));
        assert_eq!(
            displayed.apply_command.as_deref(),
            Some("hack env apply --branch preview --env dev")
        );
        let lock = store.acquire().unwrap();
        environment::record(store, &lock, run, &current).unwrap();
        assert!(first.check().is_none());
        assert!(environment::warning(store, run, "web", &current).is_none());
        assert!(environment::forget(store, &lock, run).is_none());
        let mut idle = run.clone();
        idle.direct = Binding {
            phase: Phase::Idle,
            boot: None,
        };
        store.publish(&lock, idle).unwrap();
        assert!(environment::forget(store, &lock, &unrelated).is_none());
        environment::forget(store, &lock, run).unwrap();
        assert!(store.environment_record().unwrap().bytes().is_none());
    });
}
#[test]
#[ignore = "requires the TypeScript fingerprint reader and pinned Bun"]
fn typescript_accepts_the_image_fingerprint_and_flags_a_new_service_value() {
    setup(|p, h, _store, run, _| {
        let check=std::process::Command::new("bun")
    .current_dir(std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
    .env_clear().env("HOME",h).env("PATH",std::env::var_os("PATH").unwrap())
    .args(["-e",r#"
    import {loadNativeEnvFingerprint,evaluateNativeServiceEnvFreshness} from "./src/lib/native-env-fingerprint-state.ts";
    const [projectDir,run]=Bun.argv.slice(-2);
    const entry=await loadNativeEnvFingerprint({projectDir,branch:"preview",owner:"image"});
    if(entry?.run!==run||entry.selection.overlay!=="dev")process.exit(2);
    const view=(value)=>evaluateNativeServiceEnvFreshness({entry,run,service:"web",currentEnv:{MODE:value}});
    if(view("public-test")!=="unchanged"||view("new")!=="changed")process.exit(3);
    "#]).arg(&p.dir).arg(&run.run).output().unwrap();
        assert!(check.status.success(), "{:?}", check.status);
    });
}
