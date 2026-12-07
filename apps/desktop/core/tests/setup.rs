//! Negative evidence and fixed-action contracts. No real CLI or services.
use hack_desktop_core::{
    doctor::DoctorRun,
    models::{DoctorCheck, DoctorReport, ProjectsPayload},
    setup::{self, Platform, Remedy, SafeAction, Status},
};
fn machine(ids: &[(&str, &str)]) -> DoctorRun {
    DoctorRun::machine(Ok(DoctorReport {
        checks: ids
            .iter()
            .map(|(id, status)| DoctorCheck {
                native_pool: None,
                id: (*id).into(),
                status: (*status).into(),
                detail: String::new(),
                fix: None,
            })
            .collect(),
        ..Default::default()
    }))
}
fn derive(
    runs: &[DoctorRun],
    platform: Platform,
    daemon: serde_json::Value,
    socket: Option<&str>,
) -> setup::Report {
    setup::derive(
        Ok("5.0.0"),
        Some(&ProjectsPayload {
            runtime_ok: Some(true),
            ..Default::default()
        }),
        socket,
        Some(&daemon),
        runs,
        platform,
    )
}
/// Docker readiness comes from the machine Doctor run with the app's
/// checked selectors, never from a running hackd's own `runtime_ok`.
#[test]
fn docker_card_uses_the_checked_doctor_run_not_the_daemon() {
    let docker = |runs: &[DoctorRun]| {
        let r = derive(runs, Platform::Linux, serde_json::json!({}), None);
        let card = r.cards.into_iter().find(|c| c.id == "docker").unwrap();
        (card.status, card.detail)
    };
    // The daemon says runtime_ok, but the selected engine is down.
    let (status, detail) = docker(&[machine(&[("docker daemon", "error")])]);
    assert_eq!(status, Status::NeedsAttention, "{detail}");
    assert_eq!(
        docker(&[machine(&[("docker daemon", "ok")])]).0,
        Status::Passed
    );
    // No Doctor evidence: the daemon's runtime_ok alone proves nothing.
    assert_eq!(docker(&[machine(&[])]).0, Status::Unknown);
    assert_eq!(docker(&[]).0, Status::Unknown);
}
#[test]
fn export_is_not_trust_and_absence_not_pass() {
    let r = derive(
        &[machine(&[("caddy local ca", "ok")])],
        Platform::Linux,
        serde_json::json!({}),
        None,
    );
    assert_eq!(
        r.cards.iter().find(|c| c.id == "trust").unwrap().status,
        Status::Unknown
    );
    assert!(r.needed());
    assert_eq!(
        r.cards.iter().find(|c| c.id == "login").unwrap().status,
        Status::Unknown
    );
}
#[test]
fn all_mac_dns_checks_required_including_custom_pairs() {
    let ids = [
        ("resolver:hack", "ok"),
        ("resolver:hack.local", "ok"),
        ("resolver:hack.gy", "ok"),
        ("dnsmasq.conf:hack", "ok"),
        ("dnsmasq.conf:hack.local", "ok"),
        ("dnsmasq.conf:hack.gy", "ok"),
        ("dnsmasq:53", "ok"),
        ("coredns forwarding", "ok"),
    ];
    let state = |pairs: &[(&str, &str)]| {
        derive(
            &[machine(pairs)],
            Platform::Mac,
            serde_json::json!({}),
            None,
        )
        .cards
        .into_iter()
        .find(|c| c.id == "routing")
        .unwrap()
        .status
    };
    assert_eq!(state(&ids), Status::Passed);
    let mut partial = ids;
    for (_, status) in &mut partial[5..] {
        *status = "error";
    }
    let report = derive(
        &[machine(&partial)],
        Platform::Mac,
        serde_json::json!({"running":true}),
        Some("5.0.0"),
    );
    let routing = report.cards.iter().find(|c| c.id == "routing").unwrap();
    assert_eq!(routing.status, Status::NeedsAttention);
    assert_eq!(routing.detail, "5 of 8 DNS pieces are set up");
    assert_eq!(routing.checks.len(), 8);
    for (id, status) in partial {
        let check = routing.checks.iter().find(|c| c.id == id).unwrap();
        assert_eq!(
            check.status,
            if status == "ok" {
                Status::Passed
            } else {
                Status::NeedsAttention
            }
        );
    }
    for i in 0..ids.len() {
        let mut missing = ids.to_vec();
        missing.remove(i);
        assert_eq!(state(&missing), Status::Unknown, "missing {}", ids[i].0);
    }
    for status in ["skipped", "unexpected", ""] {
        let mut unknown = ids;
        unknown[0].1 = status;
        assert_eq!(state(&unknown), Status::Unknown);
    }
    let mut custom = ids.to_vec();
    custom.push(("resolver:custom.test", "ok"));
    assert_eq!(state(&custom), Status::Unknown);
}
#[test]
fn daemon_requires_running_and_socket_version_not_exit_zero() {
    for d in [
        serde_json::json!({}),
        serde_json::json!({"running":false}),
        serde_json::json!({"running":true}),
    ] {
        let r = derive(&[], Platform::Linux, d, None);
        assert_ne!(
            r.cards.iter().find(|c| c.id == "daemon").unwrap().status,
            Status::Passed
        );
    }
    let d = serde_json::json!({"running":true,"service":{"installed":false}});
    for (version, want) in [
        (Some("5.0.0"), Status::Passed),
        (Some("4.0.0"), Status::NeedsAttention),
        (None, Status::Unknown),
    ] {
        let r = derive(&[], Platform::Linux, d.clone(), version);
        assert_eq!(
            r.cards.iter().find(|c| c.id == "daemon").unwrap().status,
            want
        );
        assert_eq!(r.cards.last().unwrap().status, Status::NeedsAttention);
    }
}

#[test]
fn unreadable_hackd_has_no_remedy_and_precedes_docker() {
    for daemon in [
        None,
        Some(serde_json::json!({"running":true,"status":"starting"})),
    ] {
        let report = setup::derive(Ok("5.0.0"), None, None, daemon.as_ref(), &[], Platform::Mac);
        let [cli, daemon, docker, ..] = report.cards.as_slice() else {
            panic!("missing setup cards");
        };
        assert_eq!(cli.id, "cli");
        assert_eq!(daemon.id, "daemon");
        assert_eq!(daemon.status, Status::Unknown);
        assert_eq!(daemon.remedy, Remedy::None);
        assert!(daemon.detail.contains("Check again"));
        assert_eq!(docker.id, "docker");
        assert!(!docker.detail.contains("hackd"));
    }
}
#[test]
fn an_answering_hackd_without_a_tracked_pid_is_running() {
    // Started outside the CLI's PID file: `running` is false, the API answers.
    for d in [
        serde_json::json!({"status":"running","running":false,"api_ok":true,"service":{"installed":true}}),
        serde_json::json!({"status":"running","running":false,"api_reachable":true,"service":{"installed":true}}),
    ] {
        let r = derive(&[], Platform::Linux, d.clone(), Some("5.0.0"));
        let card = r.cards.iter().find(|c| c.id == "daemon").unwrap();
        assert_eq!(card.status, Status::Passed, "{d}");
        assert_ne!(
            card.remedy,
            Remedy::Run(SafeAction::StartDaemon),
            "never offer Start for a running hackd"
        );
    }
    // Incompatible, but its API answers: not off either, so no Start.
    let incompatible =
        serde_json::json!({"status":"incompatible","running":false,"api_reachable":true});
    let r = derive(&[], Platform::Linux, incompatible, Some("5.1.0"));
    assert_ne!(
        r.cards.iter().find(|c| c.id == "daemon").unwrap().remedy,
        Remedy::Run(SafeAction::StartDaemon)
    );
    // No answering API: still off.
    let off = serde_json::json!({"status":"stopped","running":false,"api_ok":false});
    let r = derive(&[], Platform::Linux, off, Some("5.0.0"));
    assert_eq!(
        r.cards.iter().find(|c| c.id == "daemon").unwrap().remedy,
        Remedy::Run(SafeAction::StartDaemon)
    );
}
#[test]
fn native_only_keeps_unknown_and_never_global_fixes() {
    let r = hack_desktop_core::setup_fixtures::load("native-unknown").unwrap();
    assert!(
        r.cards
            .iter()
            .filter(|c| c.id.contains("sample"))
            .all(|c| c.status == Status::Unknown && matches!(c.remedy, Remedy::Doc(_)))
    );
    assert!(!r.cards.iter().any(|c| matches!(c.remedy, Remedy::Admin(_))));
}
#[test]
fn skips_never_pass_cli_is_required_and_checks_preserve_session_skips() {
    let mut p = setup::Pane::default();
    let g = p.begin();
    p.finish(
        g,
        hack_desktop_core::setup_fixtures::load("partial").unwrap(),
    );
    p.skip("cli");
    assert!(p.skipped.is_empty());
    p.skip("trust");
    assert!(p.report.needed());
    assert!(p.skipped.contains("trust"));
    let g = p.begin();
    assert!(p.skipped.contains("trust"));
    p.finish(g - 1, Default::default());
    assert!(p.loading);
    p.finish(
        g,
        hack_desktop_core::setup_fixtures::load("missing-cli").unwrap(),
    );
    assert!(!p.report.cli_ready());
}
#[test]
fn only_explicit_trust_check_is_evidence() {
    for status in ["skipped", "warn", "error", ""] {
        let r = derive(
            &[machine(&[("local ca trust", status)])],
            Platform::Linux,
            serde_json::json!({}),
            None,
        );
        assert_ne!(
            r.cards.iter().find(|c| c.id == "trust").unwrap().status,
            Status::Passed
        );
    }
    let r = derive(
        &[machine(&[("local ca trust", "ok")])],
        Platform::Linux,
        serde_json::json!({}),
        None,
    );
    assert_eq!(
        r.cards.iter().find(|c| c.id == "trust").unwrap().status,
        Status::Passed
    );
}
#[test]
fn fixed_safe_action_argv() {
    assert_eq!(SafeAction::StartDaemon.args(), ["daemon", "start"]);
    assert_eq!(SafeAction::InstallDaemon.args(), ["daemon", "install"]);
}
#[test]
fn unsupported_cli_cannot_continue() {
    for version in [
        "4.9.0",
        "6.0.0",
        "",
        "unexpected",
        "5.bad",
        "5.0",
        "5.0.0garbage",
    ] {
        let r = setup::derive(Ok(version), None, None, None, &[], Platform::Linux);
        assert!(!r.cli_ready());
        assert!(r.needed());
    }
}
#[test]
fn inconsistent_daemon_payload_is_not_healthy_even_with_matching_socket() {
    for d in [
        serde_json::json!({"running":true,"status":"starting"}),
        serde_json::json!({"running":true,"api_compatible":false}),
        serde_json::json!({"running":true,"stale":true}),
    ] {
        let r = derive(&[], Platform::Linux, d, Some("5.0.0"));
        assert_eq!(
            r.cards.iter().find(|c| c.id == "daemon").unwrap().status,
            Status::Unknown
        );
    }
}
#[test]
fn native_project_evidence_never_leaks_between_projects() {
    use hack_desktop_core::models::{NativePs, ProjectRow};
    let projects = ProjectsPayload {
        projects: vec![
            ProjectRow {
                name: "alpha".into(),
                repo_root: Some("/work/alpha".into()),
                backend: Some("native".into()),
                native: Some(NativePs {
                    status: "observed".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ProjectRow {
                name: "beta".into(),
                repo_root: Some("/work/beta".into()),
                backend: Some("native".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let runs = vec![DoctorRun::project(
        "alpha",
        "/work/alpha",
        Ok(DoctorReport {
            checks: vec![DoctorCheck {
                native_pool: None,
                id: "native root trust".into(),
                status: "ok".into(),
                detail: String::new(),
                fix: None,
            }],
            ..Default::default()
        }),
    )];
    let r = setup::derive(
        Ok("5.0.0"),
        Some(&projects),
        None,
        None,
        &runs,
        Platform::Linux,
    );
    assert_eq!(
        r.cards
            .iter()
            .find(|c| c.id == "native:alpha")
            .unwrap()
            .status,
        Status::Passed
    );
    assert_eq!(
        r.cards
            .iter()
            .find(|c| c.id == "native:beta")
            .unwrap()
            .status,
        Status::Unknown
    );
    assert_eq!(
        r.cards
            .iter()
            .find(|c| c.id == "trust:alpha")
            .unwrap()
            .status,
        Status::Passed
    );
    assert_eq!(
        r.cards
            .iter()
            .find(|c| c.id == "trust:beta")
            .unwrap()
            .status,
        Status::Unknown
    );
    assert_eq!(
        r.cards.iter().find(|c| c.id == "dns:alpha").unwrap().status,
        Status::Unknown
    );
}
#[test]
fn missing_native_project_cannot_pass_from_cached_runtime_evidence() {
    use hack_desktop_core::models::{NativePs, ProjectRow};
    let projects = ProjectsPayload {
        projects: vec![ProjectRow {
            name: "sample".into(),
            repo_root: Some("/work/sample".into()),
            status: "missing".into(),
            backend: Some("native".into()),
            native: Some(NativePs {
                status: "observed".into(),
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
    let report = setup::derive(
        Ok("5.0.0"),
        Some(&projects),
        None,
        None,
        &[],
        Platform::Linux,
    );
    assert_eq!(
        report
            .cards
            .iter()
            .find(|c| c.id == "native:sample")
            .unwrap()
            .status,
        Status::Unknown
    );
}
#[test]
fn confirmed_warnings_need_attention_and_focus_is_scoped() {
    let report = derive(
        &[machine(&[
            ("linux dns route", "warn"),
            ("local ca trust", "warn"),
        ])],
        Platform::Linux,
        serde_json::json!({}),
        None,
    );
    for id in ["routing", "trust"] {
        assert_eq!(
            report.cards.iter().find(|c| c.id == id).unwrap().status,
            Status::NeedsAttention
        );
    }
    assert!(!setup::should_recheck_on_focus(false, false, false, false));
    assert!(setup::should_recheck_on_focus(true, false, false, false));
    assert!(setup::should_recheck_on_focus(false, true, false, false));
    assert!(!setup::should_recheck_on_focus(true, true, true, false));
    assert!(!setup::should_recheck_on_focus(true, true, false, true));
}
#[test]
fn installed_but_disabled_or_drifted_login_is_not_passed() {
    for service in [
        serde_json::json!({"installed":true,"enabled":false}),
        serde_json::json!({"installed":true,"active":false}),
        serde_json::json!({"installed":true,"next_step":"hack daemon install"}),
        serde_json::json!({"installed":true,"severity":"warn"}),
    ] {
        let report = derive(
            &[],
            Platform::Linux,
            serde_json::json!({"service":service}),
            None,
        );
        assert_eq!(report.cards.last().unwrap().status, Status::NeedsAttention);
    }
}
#[test]
fn check_clears_old_output_but_preserves_immediate_action_receipt_and_skips() {
    let mut p = setup::Pane::default();
    p.result = Some("old result".into());
    p.begin();
    assert!(p.result.is_none());
    p.result = Some("just finished".into());
    p.pending_fix = true;
    p.begin();
    assert_eq!(p.result.as_deref(), Some("just finished"));
}

/// Bound commands run later, outside the app: a PATH directory another
/// user can write is dropped, and a controlled one is kept.
#[test]
fn bound_commands_keep_only_controlled_path_directories() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!(
        "setup-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let shared = root.join("shared");
    let own = root.join("own");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let mut report = setup::Report::default();
    report.cards.push(setup::Card {
        id: "cli".into(),
        title: "CLI".into(),
        status: Status::Passed,
        detail: String::new(),
        remedy: setup::Remedy::Doc(String::new()),
        checks: Vec::new(),
    });
    report.cli_program = Some("/checked/hack-next".into());
    let path = format!("{}:{}", shared.display(), own.display());
    report.context = Some(
        hack_desktop_core::execution::ExecutionContext::from_values(&[
            ("HOME".into(), "/private/home".into()),
            ("PATH".into(), path),
        ])
        .unwrap(),
    );
    for args in [
        vec!["daemon".to_owned(), "restart".to_owned()],
        vec!["global".to_owned(), "install".to_owned()],
    ] {
        let spec = report.command(args).unwrap();
        assert!(
            spec.args.contains(&format!("PATH={}", own.display())),
            "{:?}",
            spec.args
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn compose_remedies_override_native_but_keep_checked_home_and_program() {
    let mut report = setup::Report::default();
    report.cards.push(setup::Card {
        id: "cli".into(),
        title: "CLI".into(),
        status: Status::Passed,
        detail: String::new(),
        remedy: setup::Remedy::Doc(String::new()),
        checks: Vec::new(),
    });
    report.cli_program = Some("/checked/hack-next".into());
    report.context = Some(
        hack_desktop_core::execution::ExecutionContext::from_values(&[
            ("HOME".into(), "/private/home".into()),
            ("HACK_RUNTIME_BACKEND".into(), "native".into()),
        ])
        .unwrap(),
    );
    for action in ["install", "trust"] {
        let spec = report
            .command(vec!["global".into(), action.into()])
            .unwrap();
        assert!(spec.args.contains(&"HACK_RUNTIME_BACKEND=compose".into()));
        assert!(spec.args.contains(&"HOME=/private/home".into()));
        assert!(spec.args.contains(&"/checked/hack-next".into()));
        assert!(!spec.args.contains(&"HACK_RUNTIME_BACKEND=native".into()));
    }
    let restart = report
        .command(vec!["daemon".into(), "restart".into()])
        .unwrap();
    assert!(restart.args.contains(&"HACK_RUNTIME_BACKEND=native".into()));
    // The restarted daemon runs the checked CLI, not the first hack on PATH.
    let pin = restart
        .args
        .iter()
        .position(|a| a == "HACK_MCP_COMMAND=/checked/hack-next")
        .expect("self-invocation pinned");
    assert_eq!(restart.args[pin + 1], "/checked/hack-next");
}

#[test]
fn failed_or_unloaded_launchd_never_passes_login_even_with_a_live_daemon() {
    for launchd in [
        serde_json::json!({"loaded":false}),
        serde_json::json!({"loaded":true,"exit_status":78}),
    ] {
        let report = derive(
            &[],
            Platform::Mac,
            serde_json::json!({"running":true,"service":{"installed":true,"available":true,"enabled":null,"active":true,"next_step":null}, "launchd":launchd}),
            Some("5.0.0"),
        );
        assert_eq!(report.cards.last().unwrap().status, Status::NeedsAttention);
    }
}

#[test]
fn a_daemon_newer_than_the_cli_asks_for_a_cli_update_never_a_restart() {
    use hack_desktop_core::setup::{Platform, Remedy, Status, derive};
    // The CLI's own payload for an incompatible daemon.
    let daemon = serde_json::json!({
        "running": true, "status": "incompatible", "api_ok": false, "api_compatible": false
    });
    let r = derive(
        Ok("5.0.0"),
        None,
        Some("5.1.0"),
        Some(&daemon),
        &[],
        Platform::Linux,
    );
    let card = r
        .cards
        .iter()
        .find(|c| c.id == "daemon")
        .expect("daemon card");
    assert_eq!(card.status, Status::NeedsAttention);
    assert_eq!(card.remedy, Remedy::Copy("hack update".into()), "{card:?}");
    // Older daemon: restart it from this CLI.
    let r = derive(
        Ok("5.1.0"),
        None,
        Some("5.0.0"),
        Some(&daemon),
        &[],
        Platform::Linux,
    );
    let card = r
        .cards
        .iter()
        .find(|c| c.id == "daemon")
        .expect("daemon card");
    assert_eq!(card.remedy, Remedy::Copy("hack daemon restart".into()));
    // Differing versions the CLI reports as compatible need nothing.
    let ok = serde_json::json!({"running": true, "status": "running", "api_compatible": true});
    let r = derive(
        Ok("5.0.1"),
        None,
        Some("5.0.0"),
        Some(&ok),
        &[],
        Platform::Linux,
    );
    let card = r
        .cards
        .iter()
        .find(|c| c.id == "daemon")
        .expect("daemon card");
    assert_eq!(card.status, Status::Passed, "{card:?}");
}

/// Convert's `hack config adopt` runs later in the drawer: like the other
/// bound commands, a PATH directory another user can write is dropped, so it
/// can't choose the `docker` the converter runs. The backend is Compose.
#[test]
fn the_conversion_context_keeps_only_controlled_path_directories() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!(
        "convert-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let shared = root.join("shared");
    let own = root.join("own");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let context = hack_desktop_core::execution::ExecutionContext::from_values(&[
        ("HOME".into(), "/private/home".into()),
        (
            "PATH".into(),
            format!("{}:{}", shared.display(), own.display()),
        ),
        ("HACK_RUNTIME_BACKEND".into(), "native".into()),
    ])
    .unwrap()
    .for_conversion()
    .unwrap();
    assert_eq!(context.value("PATH"), Some(own.to_str().unwrap()));
    assert_eq!(context.value("HACK_RUNTIME_BACKEND"), Some("compose"));
    let _ = std::fs::remove_dir_all(root);
}

/// Config's `hack init` runs later in the drawer: like Convert and the other
/// bound commands, a PATH directory another user can write is dropped.
#[test]
fn the_init_command_keeps_only_controlled_path_directories() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!(
        "init-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let shared = root.join("shared");
    let own = root.join("own");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let spec = hack_desktop_core::execution::ExecutionContext::from_values(&[
        ("HOME".into(), "/private/home".into()),
        (
            "PATH".into(),
            format!("{}:{}", shared.display(), own.display()),
        ),
    ])
    .unwrap()
    .init_command("/checked/hack")
    .unwrap();
    assert!(
        spec.args.contains(&format!("PATH={}", own.display())),
        "{:?}",
        spec.args
    );
    assert!(
        !spec.args.iter().any(|arg| arg.contains("shared")),
        "{:?}",
        spec.args
    );
    assert_eq!(spec.args[spec.args.len() - 2..], ["/checked/hack", "init"]);
    let _ = std::fs::remove_dir_all(root);
}
