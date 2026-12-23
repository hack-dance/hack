use super::*;
use std::cell::Cell;

fn observation(project: &Project) -> Invocation {
    CLI.parse(&["ps", "--project", "shop", "--json"].map(Into::into))
        .filter(|cmd| project.origin(cmd) == project.root)
        .unwrap()
}

#[test]
fn initial_status_is_read_only_and_never_reports_an_ambiguous_scope_as_vacant() {
    let (_base, project, home) = fixture();
    let absent = home.join("unused");
    let runtime = respond(&home, "exit 26");
    let cmd = observation(&project);
    let signal = AtomicUsize::new(0);
    let mut client = Client {
        project: &project,
        branch: None,
        home: &absent,
        binary: &runtime,
        pin: RuntimeFile::open(&runtime).unwrap(),
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    fs::write(
        project.dir.join("hack.config.json"),
        r#"{"name":"shop","dev_host":"shop.hack.local","runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    assert_eq!(Operation::select(&cmd), Some(Operation::Ps));
    let observe = |client: &Client<'_>, store: Option<&Store>| {
        serde_json::to_value(status::Report::before_start(client, store, &cmd)?).ok()
    };
    let initial = observe(&client, None).unwrap();
    assert_eq!(initial["status"], "runtime_not_set_up");
    assert_eq!(initial["backend"], "native");
    assert!(initial.get("autostart").is_none());
    assert!(!absent.exists() && !project.dir.join(".internal").exists());
    client.home = &home;
    assert_eq!(observe(&client, None).unwrap()["status"], "not_started");
    let old = home.join("old");
    let new = home.join("replacement");
    for dir in [&old, &new] {
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let checks = Cell::new(0);
    let swap = || {
        checks.set(checks.get() + 1);
        if checks.get() == 2 {
            fs::rename(&new, &old).unwrap();
        }
        Some(())
    };
    let replaced = Client {
        home: &old,
        validate: &swap,
        pin: RuntimeFile::open(&runtime).unwrap(),
        ..client
    };
    assert!(observe(&replaced, None).is_none());
    assert_eq!(checks.get(), 2);
    let mut store = Store::open(&project, &home, None, true).unwrap();
    assert_eq!(
        observe(&client, Some(&store)).unwrap()["status"],
        "not_started"
    );
    assert!(observe(&client, None).is_none());
    let calls = Cell::new(0);
    let operation = std::cell::RefCell::new(None);
    let change = || {
        let count = calls.get() + 1;
        calls.set(count);
        if count == 2 {
            *operation.borrow_mut() = Some(store.acquire()?);
        }
        Some(())
    };
    let stale = Client {
        validate: &change,
        pin: RuntimeFile::open(&runtime).unwrap(),
        ..client
    };
    assert!(observe(&stale, Some(&store)).is_none());
    assert_eq!(calls.get(), 2);
    assert!(state::vacant(&client, Some(&store), |_| Some(())).is_none());
    drop(operation);
    assert_eq!(
        state::vacant(&client, Some(&store), Some),
        Some("not_started")
    );
    running(&mut store);
    assert!(observe(&client, Some(&store)).is_none());
}

#[test]
fn direct_observations_keep_the_declared_routes_and_publications_separate() {
    let (_base, project, home) = fixture();
    review::tests::example(&project);
    let raw = fs::read_to_string(project.dir.join("docker-compose.yml")).unwrap();
    let config = Compose::settings(&project, &project.root).unwrap();
    let identity = crate::compose::NativeIdentity {
        project: &project,
        settings: &config,
        name: "shop",
        branch: None,
        https: Some(9443),
    };
    let mut doc = serde_yaml_ng::from_str(&raw).unwrap();
    let sites = identity.status_sites(&mut doc).unwrap();
    assert_eq!(sites.len(), 1);
    let mut store = Store::open(&project, &home, None, true).unwrap();
    let run = running(&mut store);
    let status: status::Status = serde_json::from_value(view()).unwrap();
    let report = status.report(&run).unwrap();
    let route = report.site(&sites[0]);
    assert_eq!(route.url, "https://shop.hack.local:9443");
    assert_eq!(route.service, Some("web"));
    assert_eq!(route.serving, Some(true));
    assert!(
        route
            .direct
            .is_some_and(|url| url.contains("127.0.0.1:18080"))
    );
    for (state, serving) in [
        ("runtime_not_set_up", Some(false)),
        ("not_started", Some(false)),
        ("pending", None),
    ] {
        let stopped = status::Report::empty(state, None);
        let site = stopped.site(&sites[0]);
        assert_eq!(site.serving, serving);
        assert!(site.direct.is_none());
    }
}
