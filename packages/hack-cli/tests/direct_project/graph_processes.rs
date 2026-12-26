//! Run a real Direct VM and an independent supervised host process.
//! Start twice to prove intent consumption and retirement across boots.
use super::*;
use sha2::{Digest, Sha256};

#[test]
#[ignore = "requires the installed Apple Silicon Direct VM build with lifecycle supervisor"]
fn installed_authored_process_owner() {
    process_owner(None, None);
}

#[test]
#[ignore = "requires the installed Apple Silicon Direct VM build, supervisor and pinned Caddy"]
fn installed_routed_process_owner() {
    process_owner(Some(Frontend::selected().expect("pinned Caddy")), None);
}

#[test]
#[cfg(direct_stream)]
#[ignore = "requires Direct VM service aliases, the installed supervisor and pinned Caddy"]
fn installed_guest_service_endpoint() {
    process_owner(
        Some(Frontend::selected().expect("pinned Caddy")),
        Some(Peer {
            mounted_source: false,
        }),
    );
}

#[test]
#[cfg(direct_stream)]
#[ignore = "requires Direct VM shared source, service aliases, supervisor and pinned Caddy"]
fn installed_guest_source_and_storage() {
    process_owner(
        Some(Frontend::selected().expect("pinned Caddy")),
        Some(Peer {
            mounted_source: true,
        }),
    );
}

struct Peer {
    mounted_source: bool,
}

fn process_owner(frontend: Option<Frontend>, peer: Option<Peer>) {
    let mut p = Project::create();
    p.frontend = frontend;
    let dir = p.root.join("project/.hack");
    // Replace only the legacy inputs created by this test.
    for name in ["docker-compose.yml", "hack.config.json"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    input::write(&dir, p.frontend.is_some());
    input::select(&dir, "alpha");
    input::finite(&dir);
    let file = dir.join("hack.project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    if p.frontend.is_none() {
        doc.as_object_mut().unwrap().remove("storage");
        doc["services"]["web"]
            .as_object_mut()
            .unwrap()
            .remove("mounts");
    }
    let source = p.root.join("project/guest-src");
    if let Some(peer) = &peer {
        doc["services"]["api"] = json!({
            "profiles":["ui"],"image":"oven/bun:1.4.4-slim",
            "working_directory":"/tmp",
            "command":{"exec":["bun","-e","Bun.serve({hostname:'0.0.0.0',port:8091,fetch:()=>new Response('sibling')})"]},
            "readiness":{"kind":"exec","command":{"exec":["bun","-e","if(await (await fetch('http://127.0.0.1:8091')).text()!=='sibling')process.exit(1)"]},
                "interval":"1s","timeout":"2s","retries":12}
        });
        if peer.mounted_source {
            // Valid host requirements do not select a pool or invoke a
            // remote login on a Native start. Both commands would fail.
            doc["min_cli_version"] = json!("1.0.0");
            doc["tools"] = json!({"local":{"bins":["fixture-only-tool"]}});
            doc["requires"] = json!({
                "local":{"tools":["local"],"check":["false"],"login":["false"]}
            });
            // Give the guest service user read access even under a private host umask.
            fs::create_dir(&source).unwrap();
            fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
            let probe = source.join("probe");
            fs::write(&probe, b"before").unwrap();
            fs::set_permissions(probe, fs::Permissions::from_mode(0o644)).unwrap();
            doc["source"] = json!({"root":".","mode":"host-mounted"});
            doc["services"]["api"]["mounts"] = json!([
                {"source":"guest-src","target":"/srv/code","access":"read-only"}
            ]);
        }
        doc["services"]["web"]["depends_on"] = json!([{"service":"api","condition":"ready"}]);
        doc["services"]["web"]["environment"]["PEER_URL"] =
            json!({"endpoint":{"kind":"service","name":"api","protocol":"http","port":8091}});
    }
    let outside = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = outside.local_addr().unwrap().port();
    doc["host_bindings"] = json!({"local":{"kind":"host","protocol":"http","port":4312},
        "external":{"kind":"external","protocol":"https","hostname":"console.example","port":443}});
    for phase in ["up", "down"] {
        for when in ["before", "after"] {
            let hook = &mut doc["host"][phase][when][0];
            hook["environment"]["API"] = json!({"endpoint":{"kind":"host_binding","name":"local"}});
            let body = &mut hook["command"]["exec"][2];
            *body = json!(format!(
                "test \"$API\" = http://127.0.0.1:4312\n{}",
                body.as_str().unwrap()
            ));
        }
    }
    doc["host"]["processes"] = json!({
        "watch":{"env_target":{"kind":"workload","name":"web"},
          "environment":{"FROM_WEB":{"env_ref":"SOURCE"},"SOURCE":{"unset":true},"CONSOLE":{"endpoint":{"kind":"host_binding","name":"external"}}},
          "command":{"exec":["/bin/sh","-ec",r#"
            test "$1" = "exact argument"
            test "$CONSOLE" = https://console.example:443
            test -z "${SOURCE+x}"
            test -z "${PEER_URL+x}"
            test -z "${HACK_ENV_SECRET_KEY+x}"
            case "$FROM_WEB" in
                alpha) echo watch-first >> ../events ;;
                beta) echo watch-second >> ../events ;;
                *) exit 93 ;;
            esac
            trap 'echo retired >> ../events; exit 0' HUP INT TERM
            n=0
            while test "$n" -lt 300; do n=$((n+1));sleep 1;done
          "#,"watch","exact argument"]}},
        "outside":{"singleton":{"ports":[port],"on_conflict":"adopt"},
            "command":{"shell":"echo duplicate >> ../events; exit 92"}}
    });
    fs::write(&file, doc.to_string()).unwrap();

    let run = |args: &[&str]| {
        let reply = p
            .command(args)
            .env("HACK_LIFECYCLE_RUNNER", "supervisor")
            .args(["--branch", "verify-copy", "--json"])
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&reply.stdout).expect("native JSON response");
        assert!(
            reply.status.success(),
            "{} failed with {} ({:?})",
            args[0],
            reply.status,
            value.pointer("/error/code").and_then(Value::as_str)
        );
        value
    };
    let start = |args: &[&str]| {
        let started = run(args);
        assert_eq!(started["data"]["readiness"], "ready");
        let ps = run(&["ps"]);
        assert_eq!(ps["data"]["status"], "observed");
        assert!(!dir.join(".internal/native-runs").exists());
        assert!(!p.root.join("n/.hack-local/pool").exists());
        ps["data"]["run"].as_str().expect("run ID").to_owned()
    };
    let record = || {
        let text = fs::read_to_string(dir.join(".internal/lifecycle/state.json")).unwrap();
        for marker in [
            "FROM_WEB",
            "alpha",
            "beta",
            "exact argument",
            "console.example",
            "CONSOLE",
        ] {
            assert!(!text.contains(marker));
        }
        let saved: Value = serde_json::from_str(&text).unwrap();
        let entries = saved["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        let name = entry["composeProject"].as_str().unwrap();
        let input = format!("{}\0\"verify-copy\"", p.root.join("project").display());
        let hash = format!("{:x}", hack_runtime_core::Hex(Sha256::digest(input)));
        assert_eq!(name, format!("native-authored-{}", &hash[..24]));
        assert_eq!(entry["branch"], "verify-copy");
        assert_eq!(entry["backend"], "supervisor");
        assert_eq!(entry["processes"].as_array().unwrap().len(), 1);
        assert_eq!(entry["processes"][0]["name"], "watch");
        entry["ownershipToken"].as_str().unwrap().to_owned()
    };
    let events = || fs::read_to_string(p.root.join("events")).unwrap();
    let stop = || {
        let result = run(&["down"]);
        assert_eq!(result["status"], "stopped");
        assert_eq!(result["dataPreserved"], true);
        p.quiet();
        assert!(
            !fs::read_to_string(dir.join(".internal/lifecycle/state.json"))
                .unwrap()
                .contains("native-authored-")
        );
        assert_eq!(outside.local_addr().unwrap().port(), port);
    };
    let verify = |marker: &str, script: &str| {
        if let Some(frontend) = &p.frontend {
            frontend.verify(&p, marker, Some("verify-copy"));
            let output = p
                .command(&[
                    "exec",
                    "web",
                    "--branch",
                    "verify-copy",
                    "--no-interactive",
                    "--",
                    "/bin/sh",
                    "-ec",
                    script,
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "storage probe failed");
            assert!(output.stdout.is_empty() && output.stderr.is_empty());
            if let Some(peer) = &peer {
                if peer.mounted_source {
                    // A live host edit must be visible through both mounts.
                    fs::write(source.join("probe"), marker).unwrap();
                    for verb in ["exec", "run"] {
                        let read = p
                            .command(&[
                                verb,
                                "--branch",
                                "verify-copy",
                                "api",
                                "--",
                                "/bin/sh",
                                "-ec",
                                r#"test "$(cat /srv/code/probe)" = "$1"
                               if touch /srv/code/changed 2>/dev/null; then exit 94; fi"#,
                                "check",
                                marker,
                            ])
                            .output()
                            .unwrap();
                        assert!(read.status.success(), "{verb} did not see read-only source");
                        assert!(read.stdout.is_empty() && read.stderr.is_empty());
                        assert!(!source.join("changed").exists());
                    }
                }
                // Test a real request, including lookup in the one-off rootfs.
                for verb in ["exec", "run"] {
                    let probe = p
                        .command(&[
                            verb,
                            "--branch",
                            "verify-copy",
                            "web",
                            "--",
                            "bun",
                            "-e",
                            r#"const url = process.env.PEER_URL;
                           if (url !== 'http://api:8091' || process.env.CONSOLE) process.exit(81);
                           const reply = await fetch(url, {signal:AbortSignal.timeout(3000)});
                           if (!reply.ok || await reply.text() !== 'sibling') process.exit(82);"#,
                        ])
                        .output()
                        .unwrap();
                    assert!(
                        probe.status.success(),
                        "{verb} peer probe failed with {}",
                        probe.status
                    );
                    assert!(probe.stdout.is_empty());
                }
            }
        }
    };
    let first = start(&["up", "-d", "--profile", "ui"]);
    verify("first", "test ! -e /data/keep && touch /data/keep");
    let owner = record();
    // An authored label must never inherit a legacy Compose slug alias.
    let alias = p
        .command(&["ps", "--branch", "verify/copy", "--json"])
        .output()
        .unwrap();
    if alias.status.success() {
        let result: Value = serde_json::from_slice(&alias.stdout).unwrap();
        assert_ne!(result["data"]["run"], first);
    }
    assert_eq!(start(&["up", "-d"]), first);
    assert!(record() == owner);
    start(&["restart"]);
    verify("first", "test -e /data/keep");
    assert!(record() == owner);
    assert_eq!(events(), "setup-first\nwatch-first\nstarted-first\n");
    stop();
    let prior = "setup-first\nwatch-first\nstarted-first\ndrain-first\nretired\nfinished-first\n";
    assert_eq!(events(), prior);
    input::select(&dir, "beta");
    assert_ne!(start(&["up", "-d", "--offline"]), first);
    assert!(record() != owner);
    verify("second", "test -e /data/keep");
    stop();
    assert_eq!(run(&["down"])["status"], "not_started");
    assert_eq!(
        events(),
        format!(
            "{prior}setup-second\nwatch-second\nstarted-second\ndrain-second\nretired\nfinished-second\n"
        )
    );
    assert!(!p.root.join("home/action").exists());
}
