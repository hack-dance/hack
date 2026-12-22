use super::{Fixture, Path, Value, fs, json, record, repository::git};

fn project(root: &Path, name: &str, service: &str) {
    let dir = root.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        json!({"name":"lab","dev_host":format!("{name}.test")}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        format!("name: {name}\nservices:\n  {service}: {{image: busybox}}\n"),
    )
    .unwrap();
}

fn listing(reference: Option<&Path>) {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 23");
    f.script("tmux", "exit 1");
    f.script(
        "docker",
        r#"
echo attempted >> "$HOME/docker-calls"
case "$1" in
    info) echo "Docker Desktop";;
    ps) /bin/cat "$HOME/listing";;
    inspect) /bin/cat "$HOME/inspection";;
    *) exit 84;;
esac
"#,
    );
    let home = f.path.join("home");
    fs::create_dir(&home).unwrap();
    fs::rename(f.path.join(".hack"), home.join(".hack")).unwrap();
    let main = f.path.join("primary");
    let linked = f.path.join("linked");
    let side = f.path.join("discovered");
    let stale = f.path.join("replaced");
    project(&main, "main", "web");
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(
        &main,
        &["worktree", "add", "-q", "-b", "topic/Linked", "../linked"],
    );
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature/Side",
            "../discovered",
        ],
    );
    project(&linked, "linked", "worker");
    project(&side, "side", "api");
    project(&stale, "unrelated", "unrelated");
    let seen = "2026-02-02T00:00:00Z";
    let mut entry = record(&main, "lab");
    entry["devHost"] = json!("main.test");
    entry["worktrees"] = json!([
        {"path":linked,"branch":"old-name","lastSeenAt":seen},
        {"path":stale,"branch":"remembered","lastSeenAt":seen}
    ]);
    let registry = home.join(".hack/projects.json");
    let saved = json!({"version":1,"projects":[entry]}).to_string();
    fs::write(&registry, &saved).unwrap();

    let fetch = |exe: &Path, args: &[&str]| {
        let out = f
            .command_at(exe)
            .env("HOME", &home)
            .env(
                "DOCKER_HOST",
                format!("unix://{}", home.join("absent.sock").display()),
            )
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["projects", "--json", "--no-daemon"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "listing {args:?} exited with {}",
            out.status
        );
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        let data = if args.contains(&"--observe") {
            assert_eq!(doc["ok"], true);
            &doc["data"]
        } else {
            &doc
        };
        let rows = data["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let row = rows[0].clone();
        assert!(!row.to_string().contains("unrelated"));
        assert_eq!(row["worktrees"].as_array().unwrap().len(), 2);
        assert_eq!(row["worktrees"][0]["branch"], "old-name");
        assert_eq!(fs::read_to_string(&registry).unwrap(), saved);

        row
    };
    let compare = |args: &[&str]| {
        let expected = reference.map(|exe| fetch(exe, args));
        let row = fetch(&f.binary, args);
        if let Some(expected) = expected {
            for (key, value) in expected.as_object().unwrap() {
                assert_eq!(row.get(key), Some(value), "{args:?} {key}");
            }
            assert_eq!(
                expected.as_object().unwrap().len(),
                row.as_object().unwrap().len()
            );
        }
        row
    };
    let row = compare(&["--observe"]);
    let copies = row["branch_copies"].as_array().unwrap();
    assert_eq!(copies.len(), 3);
    assert_eq!(copies[0]["branch"], "topic-linked");
    assert_eq!(copies[0]["branch_name"], "topic/Linked");
    assert_eq!(copies[0]["defined_services"], json!(["worker"]));
    assert_eq!(copies[0]["url"], "https://topic-linked.linked.test");
    assert_eq!(copies[0]["compose_project"], "linked--topic-linked");
    assert!(copies[1]["branch"].is_null());
    assert_eq!(copies[1]["branch_name"], "remembered");
    assert_eq!(copies[1]["defined_services"], json!([]));
    assert_eq!(copies[2]["checkout"]["root"], json!(side));
    assert_eq!(copies[2]["defined_services"], json!(["api"]));
    let branch = compare(&["--observe", "--branch", "topic/Linked"]);
    assert_eq!(branch["defined_services"], json!(["worker"]));
    assert_eq!(branch["branch_copies"].as_array().unwrap().len(), 1);

    fs::write(
        side.join(".hack/hack.config.json"),
        json!({"name":"lab","dev_host":"side.test","worktree":{"auto_branch":false}}).to_string(),
    )
    .unwrap();
    let base = compare(&["--observe"]);
    let copy = &base["branch_copies"][2];
    assert!(copy["branch"].is_null());
    assert_eq!(copy["compose_project"], "side");
    assert_eq!(copy["url"], "https://side.test");
    project(&side, "side", "api");
    assert!(!home.join("docker-calls").exists());

    fs::write(home.join("listing"), "").unwrap();
    for args in [
        &["--observe", "--runtime"][..],
        &[],
        &["--project", "lab", "--branch", "topic/Linked"],
    ] {
        let result = compare(args);
        assert_eq!(result["branch_runtime"], json!([]));
    }
    let id = "a".repeat(64);
    let runtime = "linked--topic-linked";
    fs::write(
        home.join("listing"),
        format!(
            "{}\n",
            json!({"ID":id,"State":"running","Status":"Up","Names":"worker"})
        ),
    )
    .unwrap();
    // Disabling automatic branches gives this checkout its own Compose
    // base. Its runtime belongs on the copy, never on the primary.
    fs::write(
        side.join(".hack/hack.config.json"),
        json!({"name":"lab","dev_host":"side.test","worktree":{"auto_branch":false}}).to_string(),
    )
    .unwrap();
    let side_runtime = || {
        fs::write(home.join("inspection"),json!([{"Id":id,"Config":{"Image":"busybox","Labels":{"com.docker.compose.project":"side","com.docker.compose.service":"api","com.docker.compose.project.working_dir":side.join(".hack")}},"State":{"Status":"running","ExitCode":0,"StartedAt":"2025-12-02T11:00:00.123456Z"}}]).to_string()).unwrap();
    };
    side_runtime();
    for args in [
        &["--observe", "--runtime"][..],
        &["--observe", "--runtime", "--all"],
    ] {
        let base = compare(args);
        assert!(base["runtime"].is_null());
        assert_eq!(base["branch_runtime"], json!([]));
        let copy = &base["branch_copies"][2];
        assert_eq!(copy["runtime"]["project"], "side");
    }
    project(&side, "side", "api");
    fs::write(home.join("inspection"),json!([{"Id":id,"Config":{"Image":"busybox","Labels":{"com.docker.compose.project":runtime,"com.docker.compose.service":"worker","com.docker.compose.project.working_dir":linked.join(".hack")}},"State":{"Status":"running","ExitCode":0,"StartedAt":"2025-12-02T11:00:00.123456Z"}}]).to_string()).unwrap();
    let active = compare(&["--observe", "--runtime"]);
    let record = &active["branch_runtime"][0];
    assert_eq!(record["checkout"]["root"], json!(linked));
    assert_eq!(record["checkout_verified"], true);
    assert_eq!(record["branch"], "topic-linked");
    let branch = compare(&["--observe", "--runtime", "--branch", "topic/Linked"]);
    assert_eq!(branch["state"], "running");
    assert_eq!(branch["defined_services"], json!(["worker"]));
    // Direct listings refresh the visited checkout only. Compare the
    // registry after each command, including the order and branch fields.
    let visit = |exe: &Path, cwd: &Path| {
        fs::write(&registry, &saved).unwrap();
        let result = f
            .command_at(exe)
            .current_dir(cwd)
            .env("HOME", &home)
            .env(
                "DOCKER_HOST",
                format!("unix://{}", home.join("absent.sock").display()),
            )
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["projects", "--json", "--no-daemon"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "visit {:?} exited {}",
            cwd.file_name().unwrap(),
            result.status
        );
        let mut entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let projects = entry["projects"].as_array_mut().unwrap();
        assert_eq!(projects.len(), 1);
        let row = &mut projects[0];
        assert_eq!(row["repoRoot"], json!(main));
        assert_eq!(row["devHost"], "main.test");
        if let Some(at) = row.get_mut("lastSeenAt") {
            assert_ne!(at.as_str(), Some(seen));
            *at = json!("now");
        }
        for t in row["worktrees"].as_array_mut().unwrap() {
            if t["lastSeenAt"] != seen {
                assert!(t["lastSeenAt"].is_string());
                t["lastSeenAt"] = json!("now");
            }
        }
        let output: Value = serde_json::from_slice(&result.stdout).unwrap();
        (row.clone(), output["projects"][0]["branch_copies"].clone())
    };
    for cwd in [&f.path, &main, &linked, &side] {
        let expected = reference.map(|exe| visit(exe, cwd));
        let observed = visit(&f.binary, cwd);
        if let Some(expected) = expected {
            assert_eq!(observed, expected);
        }
        let records = observed.0["worktrees"].as_array().unwrap();
        assert!(
            records
                .iter()
                .any(|t| t["path"] == json!(stale) && t["branch"] == "remembered")
        );
        if cwd == &side {
            assert!(
                records
                    .iter()
                    .any(|t| t["path"] == json!(side) && t["branch"] == "feature/Side")
            );
        }
    }
    // A live, newly discovered worktree registers itself even when
    // listing from outside its repository. Compare that write separately.
    fs::write(
        side.join(".hack/hack.config.json"),
        json!({"name":"lab","dev_host":"side.test","worktree":{"auto_branch":false}}).to_string(),
    )
    .unwrap();
    side_runtime();
    let expected = reference.map(|exe| visit(exe, &f.path));
    let observed = visit(&f.binary, &f.path);
    if let Some(expected) = expected {
        assert_eq!(observed, expected);
    }
    assert!(
        observed.0["worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["path"] == json!(side) && t["branch"] == "feature/Side")
    );
    assert!(
        observed
            .1
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["checkout"]["root"] == json!(side) && c["runtime"]["project"] == "side")
    );
}

fn mapping(root: &Path, slug: &str) {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let runs = root.join(".hack/.internal/native-runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runs)
        .unwrap();
    let digest = hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(slug).unwrap()));
    let file = runs.join(format!("{digest:x}.json"));
    fs::write(
        &file,
        serde_json::to_vec(&json!({"scope":{"branch":slug},"run":{"phase":"private-only"}}))
            .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
}

fn mapped_copies(reference: Option<&Path>) {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 23");
    f.script("tmux", "exit 1");
    for tool in ["docker", "hack-native", "listing-prerequisite"] {
        f.script(tool, "echo attempted >> \"$HOME/engine-calls\"; exit 1");
    }
    let primary = f.path.join("trunk");
    let registered = f.path.join("registered");
    let extra = f.path.join("extra");
    let stale = f.path.join("gone");
    project(&primary, "main", "web");
    git(&primary, &["init", "-q", "-b", "main"]);
    git(&primary, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "topic/A", "../registered"],
    );
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "Feature/B", "../extra"],
    );
    project(&registered, "reg", "worker");
    project(&extra, "extra", "api");
    for (path, host, prefer) in [
        (&primary, "main.test", "dev"),
        (&registered, "reg.test", "auto"),
        (&extra, "extra.test", "alias"),
    ] {
        fs::write(path.join(".hack/hack.config.json"),json!({
            "name":"lab","dev_host":host,"open":{"prefer":prefer},
            "oauth":{"enabled":false,"tld":"gy"},
            "min_cli_version":"0.1.0",
            "localDirectories":["src/node_modules"],
            "tools":{"fixture":{"bins":["listing-prerequisite"]}},
            "requires":{"workspace":{"tools":["fixture"],"check":["listing-prerequisite","check"],"login":["listing-prerequisite","login"]}}
        }).to_string()).unwrap();
    }
    fs::write(extra.join(".hack/docker-compose.yml"),"name: extra\nservices:\n  api:\n    image: busybox\n    labels: {caddy: 'api.extra.test'}\n").unwrap();
    project(&stale, "unrelated", "unrelated");
    let mut row = record(&primary, "lab");
    row["devHost"] = json!("main.test");
    row["worktrees"] = json!([
        {"path":registered,"branch":"topic/A","lastSeenAt":"2026-02-02T00:00:00Z"},
        {"path":stale,"branch":"stale","lastSeenAt":"2026-02-02T00:00:00Z"}
    ]);
    let saved = json!({"version":1,"projects":[row]}).to_string();
    let registry = f.path.join(".hack/projects.json");
    fs::write(&registry, &saved).unwrap();
    mapping(&primary, "base-saved");
    mapping(&registered, "topic-a");
    mapping(&extra, "feature-b");
    mapping(&stale, "unrelated");
    for engine in ["compose", "native"] {
        for branch in [None, Some("topic/A"), Some("Feature/B"), Some("missing")] {
            let fetch = |binary: &Path| {
                let mut cmd = f.command_at(binary);
                cmd.env("HACK_RUNTIME_BACKEND", engine)
                    .env(
                        "DOCKER_HOST",
                        format!("unix://{}", f.path.join("missing.sock").display()),
                    )
                    .args([
                        "projects",
                        "--observe",
                        "--project",
                        "lab",
                        "--json",
                        "--no-daemon",
                    ]);
                if let Some(name) = branch {
                    cmd.args(["--branch", name]);
                }
                let result = cmd.output().unwrap();
                assert!(
                    result.status.success(),
                    "mapped {engine} {branch:?} exited {}",
                    result.status
                );
                let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(doc["ok"], true);
                let row = doc["data"]["projects"][0].clone();
                assert!(!row.to_string().contains("private-only"));
                assert!(!row.to_string().contains("unrelated"));
                assert_eq!(fs::read_to_string(&registry).unwrap(), saved);
                assert!(!f.path.join("engine-calls").exists());
                row
            };
            let expected = reference.map(fetch);
            let got = fetch(&f.binary);
            if let Some(expected) = expected {
                for (key, value) in expected.as_object().unwrap() {
                    assert_eq!(got.get(key), Some(value), "{engine} {branch:?} {key}");
                }
                assert_eq!(got, expected);
            }
            let records = got["native_branch_runtime"].as_array().unwrap();
            let expected = match branch {
                None => vec![
                    (&primary, "base-saved"),
                    (&registered, "topic-a"),
                    (&extra, "feature-b"),
                ],
                Some("topic/A") => vec![(&registered, "topic-a")],
                Some("Feature/B") => vec![(&extra, "feature-b")],
                _ => vec![],
            };
            assert_eq!(records.len(), expected.len());
            for (entry, (root, slug)) in records.iter().zip(expected) {
                assert_eq!(entry["checkout"]["root"], json!(root));
                assert_eq!(entry["branch"], slug);
                if root == &extra {
                    assert!(entry["url"].is_null());
                    assert_eq!(entry["hosts"]["api"], json!(["api.feature-b.extra.test"]));
                }
                assert_eq!(entry["state"], "recorded");
            }
        }
    }
    for root in [&primary, &registered, &extra] {
        assert!(!root.join("src").exists());
        assert!(
            !root
                .join(".hack/.internal/native-local-directories.json")
                .exists()
        );
    }
}
#[test]
fn linked_native_records_are_checkout_scoped() {
    mapped_copies(None);
}
#[test]
#[ignore = "requires the TypeScript CLI"]
fn linked_native_records_match_typescript() {
    let path = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    mapped_copies(Some(Path::new(&path)));
}

#[test]
fn compose_worktree_ownership() {
    listing(None);
}

#[test]
#[ignore = "requires a compiled TypeScript CLI"]
fn compose_worktree_matches_typescript() {
    listing(Some(Path::new(
        &std::env::var_os("HACK_CLI_REFERENCE").unwrap(),
    )));
}

#[test]
fn cancelled_worktree_discovery_is_terminal_even_if_selection_disappears() {
    for args in [
        &["projects", "--observe", "--json", "--no-daemon"][..],
        &["ps", "--copies", "--project=lab", "--json"],
    ] {
        let f = Fixture::new();
        let primary = f.path.join("primary");
        project(&primary, "primary", "web");
        git(&primary, &["init", "-q", "-b", "main"]);
        git(&primary, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(
            &primary,
            &["worktree", "add", "-q", "-b", "peer", "../peer"],
        );
        project(&f.path.join("peer"), "peer", "worker");
        let saved = json!({"version":1,"projects":[record(&primary,"lab")]});
        fs::write(f.path.join(".hack/projects.json"), saved.to_string()).unwrap();
        f.script(
            "git",
            r#"
case "$*" in
    *"worktree list"*)
        echo discovery >> "$HOME/attempt"
        printf '%s\n' '{"version":1,"projects":[]}' > "$HOME/.hack/projects.json"
        kill -TERM "$PPID"
        exit 1;;
    *) exec /usr/bin/git "$@";;
esac
"#,
        );
        f.script(
            "hack-cli-compat",
            r#"echo replay >> "$HOME/attempt"; exit 23"#,
        );
        f.script("tmux", "exit 1");
        f.script("docker", r#"echo engine >> "$HOME/attempt"; exit 2"#);
        let output = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            fs::read_to_string(f.path.join("attempt")).unwrap(),
            "discovery\n",
            "{args:?}"
        );
        assert_eq!(output.status.code(), Some(128 + libc::SIGTERM), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn a_replaced_git_marker_cancels_the_pending_registration_without_a_retry() {
    let f = Fixture::new();
    let home = f.path.join("home");
    fs::create_dir(&home).unwrap();
    fs::rename(f.path.join(".hack"), home.join(".hack")).unwrap();
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    project(&primary, "primary", "web");
    git(&primary, &["init", "-q", "-b", "main"]);
    git(&primary, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "test-branch", "../linked"],
    );
    project(&linked, "linked", "worker");
    let registry = home.join(".hack/projects.json");
    let saved = json!({"version":1,"projects":[record(&primary,"lab")]}).to_string();
    fs::write(&registry, &saved).unwrap();
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/attempt";exit 23"#,
    );
    f.script("tmux", "exit 1");
    f.script(
        "docker",
        r#"
case "$1" in
    info) echo "Docker Desktop";;
    ps)
        echo probe >> "$HOME/attempt"
        marker="$HOME/../linked/.git"
        /bin/cp "$marker" "$marker.new"
        /bin/mv "$marker.new" "$marker"
        ;;
    *) exit 84;;
esac
"#,
    );
    let result = f
        .cmd()
        .current_dir(&linked)
        .env("HOME", &home)
        .env(
            "DOCKER_HOST",
            format!("unix://{}", home.join("absent.sock").display()),
        )
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["projects", "--json", "--no-daemon"])
        .output()
        .unwrap();
    assert_eq!(fs::read_to_string(&registry).unwrap(), saved);
    assert_eq!(fs::read_to_string(home.join("attempt")).unwrap(), "probe\n");
    assert_eq!(result.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_CONFIG_INVALID");
}
