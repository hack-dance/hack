//! Installed authored flow. No Compose file, compatibility executable or pool.
#[path = "graph_input.rs"]
mod input;
#[cfg(direct_processes)]
#[path = "graph_processes.rs"]
mod processes;
use super::*;
use serde_json::json;
use std::os::unix::fs::DirBuilderExt;

/// Opt in with a pinned Caddy binary. Never use the user's installation,
/// trust store or proxy configuration for this test.
pub(super) struct Frontend {
    caddy: PathBuf,
    hash: String,
    port: u16,
}
impl Frontend {
    pub(super) fn selected() -> Option<Self> {
        use sha2::{Digest, Sha256};
        let caddy = PathBuf::from(env::var_os("HACK_TEST_CADDY")?)
            .canonicalize()
            .unwrap();
        let hash = env::var("HACK_TEST_DIRECT_CADDY_SHA256")
            .expect("supply the expected digest with HACK_TEST_CADDY");
        assert_eq!(
            hash,
            format!(
                "{:x}",
                hack_runtime_core::Hex(Sha256::digest(fs::read(&caddy).unwrap()))
            )
        );
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Some(Self { caddy, hash, port })
    }

    pub(super) fn configure(&self, command: &mut Command) {
        command
            .env("HACK_NATIVE_CADDY_BINARY", &self.caddy)
            .env("HACK_NATIVE_CADDY_SHA256", &self.hash)
            .env("HACK_NATIVE_HTTPS_PORT", self.port.to_string());
    }

    // The registration must resolve its own profile, overlay and VM. The
    // caller is outside the checkout and has no Docker or compatibility CLI.
    fn check_route_readers(&self, fixture: &Project, running: bool) {
        let reference = fixture.reference();
        let path = fixture.root.join("project/.hack/hack.project.json");
        let original = fs::read(&path).unwrap();
        let mut input: Value = serde_json::from_slice(&original).unwrap();
        input["runtime"] = json!({"engine":"native"});
        let global = fixture.root.join("home/.hack/outside.json");
        fs::write(&global, br#"{"runtime":{"engine":"compose"}}"#).unwrap();
        let system = "/usr/bin:/bin:/usr/sbin:/sbin";
        assert!(env::split_paths(system).all(|dir| !dir.join("docker").exists()));
        let url = format!("https://lab.hack.local:{}", self.port);
        for (target, port) in [
            (8080, self.port),
            (8080, self.port ^ 1),
            (8081, self.port),
            (8080, self.port),
        ] {
            input["routes"]["http"]["site"]["port"] = json!(target);
            fs::write(&path, input.to_string()).unwrap();
            let before = fs::read(&path).unwrap();
            let serving = running && target == 8080 && port == self.port;
            for (reader, binary) in std::iter::once(("Rust", &fixture.hack))
                .chain(reference.as_ref().map(|path| ("reference", path)))
            {
                let selected = |args: &[&str], outside: bool| {
                    let mut command = fixture.command_at(binary, args);
                    if outside {
                        command.current_dir(&fixture.root);
                    }
                    // The live route is bound to the installed runtime path.
                    if binary != &fixture.hack {
                        command.env(
                            "HACK_NATIVE_BINARY",
                            fs::canonicalize(
                                installed_assets(&fixture.hack).join("native/hack-native"),
                            )
                            .unwrap(),
                        );
                    }
                    if outside {
                        command.env_remove("HACK_RUNTIME_BACKEND");
                    } else {
                        command.env("HACK_RUNTIME_BACKEND", "native");
                    }
                    command
                        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
                        .env("HACK_GLOBAL_CONFIG_PATH", &global)
                        .env("HACK_NATIVE_HTTPS_PORT", port.to_string())
                        .env("PATH", system);
                    command
                };
                let read = |args: &[&str], outside: bool| {
                    let out = selected(args, outside).output().unwrap();
                    assert!(
                        out.status.success(),
                        "{reader} {args:?} failed at {target} on {port} ({})",
                        out.status
                    );
                    serde_json::from_slice::<Value>(&out.stdout).unwrap()
                };
                let report = read(&["status", "--json"], true);
                assert_eq!(report["engine"], "compose", "{reader}");
                let row = report["projects"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["name"] == "lab")
                    .expect("registered project");
                assert_eq!(row["engine"], "native", "{reader}");
                assert_eq!(row["status"] == "running", running, "{reader}");
                let routes = row["routes"].as_array().unwrap();
                assert_eq!(
                    routes.len(),
                    usize::from(serving),
                    "{reader} mixed {target}/{port}"
                );
                if serving {
                    assert_eq!(routes[0]["url"], url);
                    assert_eq!(routes[0]["serving"], true);
                    assert_eq!(routes[0]["service"], "web");
                }
                let status = read(&["status", "--project", "lab", "--json"], false);
                let ps = read(&["ps", "--json"], false);
                for report in [&status, &ps] {
                    assert_eq!(report["ok"], true, "{reader}");
                    let data = &report["data"];
                    assert_eq!(data["backend"], "native", "{reader}");
                    assert_eq!(
                        data["status"],
                        if running { "observed" } else { "not_started" },
                        "{reader}"
                    );
                    assert_eq!(data["run"].is_string(), running, "{reader}");
                    if running {
                        let web = data["items"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|x| x["service"] == "web")
                            .unwrap();
                        assert_eq!(
                            web.get("address").and_then(Value::as_str),
                            serving.then_some(url.as_str()),
                            "{reader} web address"
                        );
                        if !serving {
                            assert!(web.get("address").is_none(), "{reader} stale address");
                        }
                    }
                }
                let active = &status["data"]["routes"];
                if serving {
                    assert_eq!(active.as_array().unwrap().len(), 1);
                    assert_eq!(active[0]["serving"], true);
                    assert_eq!(active[0]["url"], url);
                } else {
                    assert!(
                        active.is_null() || active.as_array().is_some_and(Vec::is_empty),
                        "{reader} stale status route"
                    );
                }
                if running && binary != &fixture.hack {
                    Self::check_repeat(fixture, &ps["data"]["run"], serving, || {
                        selected(&["up", "--json"], false)
                    });
                }
                let open = read(&["open", "--json"], false);
                assert_eq!(open["url"], format!("https://lab.hack.local:{port}"));
                assert_eq!(open["serving"], serving, "{reader} open {target}/{port}");
                assert!(
                    fs::read(&path).unwrap() == before,
                    "{reader} changed the selected project"
                );
            }
        }
        fs::write(path, original).unwrap();
    }

    // A detached TypeScript repeat must recognize the saved selection before
    // asking for pool setup. Never ask that client to start an idle project.
    fn check_repeat(fixture: &Project, run: &Value, serving: bool, up: impl Fn() -> Command) {
        use sha2::{Digest, Sha256};
        let base = hack_runtime_core::Hex(Sha256::digest(b"null"));
        let mapping = fixture
            .root
            .join("project/.hack/.internal/native-authored-runs")
            .join(format!("{base:x}.json"));
        let original = fs::read(&mapping).unwrap();
        let saved: Value = serde_json::from_slice(&original).unwrap();
        assert!(saved["scope"]["branch"].is_null());
        assert!(saved["run"]["profiles"] == json!(["ui"]));
        assert!(saved["run"]["run"] == *run);
        assert_eq!(saved["run"]["direct"]["phase"], "running");
        assert!(saved["run"]["direct"]["boot"].is_string());
        let check = || {
            let status = fixture.observe();
            assert_eq!(status["data"]["status"], "observed");
            assert_eq!(status["data"]["readiness"], "ready");
            assert!(status["data"]["run"] == *run);
            assert!(
                fs::read(&mapping).unwrap() == original,
                "repeat changed the saved mapping"
            );
        };
        for refresh in [false, true] {
            if refresh && !serving {
                continue;
            }
            let mut command = up();
            if refresh {
                command.arg("--refresh-images");
            }
            check();
            let out = command.env("HACK_NO_INTERACTIVE", "1").output().unwrap();
            check();
            let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(out.status.success(), serving && !refresh);
            if refresh {
                assert_eq!(reply["error"]["code"], "E_USAGE");
            } else if serving {
                assert_eq!(reply["data"]["alreadyRunning"], true);
            } else {
                assert_eq!(reply["error"]["code"], "E_STARTUP_INCOMPLETE");
            }
        }
    }

    fn verify(&self, fixture: &Project, expected: &str, branch: Option<&str>) {
        let port = self.port;
        let mut args = vec!["open", "--json"];
        let host = if let Some(name) = branch {
            args.extend(["--branch", name]);
            format!("{name}.lab.hack.local")
        } else {
            "lab.hack.local".to_owned()
        };
        let output = self.get(fixture, &host, &args);
        assert_eq!(output, expected.as_bytes());
        // A live PID must not make a different HTTPS configuration look healthy.
        let other = fixture
            .command(&args)
            .env("HACK_NATIVE_HTTPS_PORT", (port ^ 1).to_string())
            .output()
            .unwrap();
        assert!(other.status.success());
        let mismatch: Value = serde_json::from_slice(&other.stdout).unwrap();
        assert_eq!(mismatch["url"], format!("https://{host}:{}", port ^ 1));
        assert_eq!(mismatch["serving"], false);
    }

    pub(super) fn get(&self, fixture: &Project, host: &str, args: &[&str]) -> Vec<u8> {
        let port = self.port;
        let url = format!("https://{host}:{port}");
        let opened: Value = serde_json::from_slice(&fixture.run(args)).unwrap();
        assert_eq!(opened["url"], url);
        assert_eq!(opened["serving"], true);
        assert!(opened.get("loopback_url").is_none());
        self.request(fixture, host, "/", None)
    }

    pub(super) fn check_released(&self) {
        std::net::TcpListener::bind(("127.0.0.1", self.port)).expect("HTTPS listener still active");
    }

    pub(super) fn request(
        &self,
        fixture: &Project,
        host: &str,
        path: &str,
        body: Option<&str>,
    ) -> Vec<u8> {
        let port = self.port;
        let mut curl = Command::new("/usr/bin/curl");
        curl.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args([
                "-q",
                "--noproxy",
                "*",
                "--silent",
                "--fail",
                "--max-time",
                "5",
                "--cacert",
            ])
            .arg(
                fixture
                    .root
                    .join("n/native-https/data/caddy/pki/authorities/local/root.crt"),
            )
            .args(["--resolve", &format!("{host}:{port}:127.0.0.1")]);
        if let Some(marker) = body {
            curl.args(["--data-binary", marker]);
        }
        let output = curl
            .arg(format!("https://{host}:{port}{path}"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "HTTPS probe failed: {}",
            output.status
        );
        output.stdout
    }
}

/// Start a checkout with real Git metadata, including the admin backpointer.
fn linked(root: &std::path::Path) -> PathBuf {
    let dir = super::linked::worktree(root);
    input::write(&dir, false);
    fs::write(
        dir.join("hack.local.json"),
        r#"{"schema_version":1,"environment":{"default_overlay":"qa"}}"#,
    )
    .unwrap();
    dir
}

fn local(dir: &std::path::Path, label: &str) {
    fs::write(
        dir.join("hack.env.qa.local.yaml"),
        format!("version: 1\nsecretsprovider: project_key\nvalues:\n  web: {{SOURCE: {label}}}\n"),
    )
    .unwrap();
}

impl Project {
    fn authored_fixture(&self, worktree: bool) -> (Self, Option<PathBuf>) {
        // Use an independent project, registry and runtime home. They must
        // start empty even when the classic project ran in this process.
        let root = self.root.join("a");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        for path in ["home", "home/.hack", "tmp"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        let primary = if worktree {
            Some(linked(&root))
        } else {
            fs::create_dir(root.join("project")).unwrap();
            None
        };
        fs::create_dir(root.join("project/.hack")).unwrap();
        let fixture = Self {
            root,
            hack: self.hack.clone(),
            standard: self.standard,
            use_saved_grant: false,
            frontend: Frontend::selected(),
        };
        fixture.inventory();
        let registry = fixture.root.join("home/.hack/projects.json");
        fixture.register(&registry, "authored", "lab");
        // An earlier Compose registration can outlive a format change.
        // The authored launch can resume it but never grants login permission.
        let mut data: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        data["projects"][0]["autostart"] =
            json!({"branch":null,"paused":true,"lastAttemptBootId":null,"lastResult":null});
        fs::write(&registry, data.to_string()).unwrap();
        let dir = fixture.root.join("project/.hack");
        input::write(&dir, fixture.frontend.is_some());
        if let Some(parent) = &primary {
            if cfg!(direct_finite) {
                input::finite(&dir);
            }
            input::select(&dir, "shadowed");
            local(parent, "alpha");
        } else {
            input::select(&dir, "alpha");
        }
        (fixture, primary)
    }

    fn first_authored_restart(&self) -> Value {
        assert!(!self.root.join("n").try_exists().unwrap());
        // No generation has ever run. Restart uses the same initial
        // admission as up, preserving the existing pause.
        let report: Value =
            serde_json::from_slice(&self.run(&["restart", "--profile", "ui", "--json"])).unwrap();
        assert_eq!(report["data"]["action"], "restart");
        assert_eq!(report["data"]["readiness"], "ready");
        assert!(report["data"].get("restart").is_none());
        self.check_intent(None, true);
        let ps = self.observe();
        assert_eq!(ps["data"]["status"], "observed");
        assert!(ps["data"]["run"].is_string());
        ps["data"]["run"].clone()
    }

    fn check_web_working_directory(&self) {
        self.run(&[
            "exec",
            "web",
            "--",
            "/bin/sh",
            "-ec",
            r#"test "$(id -u)" = 65534 && test "$PWD" = /tmp && test -e /tmp/alpha"#,
        ]);
    }

    fn check_authored_idle(&self) {
        self.quiet();
        let ps = self.observe();
        assert_eq!(ps["data"]["status"], "not_started");
        assert!(ps["data"]["run"].is_null());
        assert_eq!(ps["data"]["items"], json!([]));
        let status: Value =
            serde_json::from_slice(&self.run(&["status", "--project", "lab", "--json"])).unwrap();
        assert_eq!(status["data"]["status"], "not_started");
        assert_eq!(status["data"]["engine"], "native");
        self.service_listing("stopped", "web");
        self.nothing_running();
        self.check_intent(None, true);
    }

    pub(super) fn check_authored(&self) {
        let (fixture, primary) = self.authored_fixture(self.standard);
        let dir = fixture.root.join("project/.hack");
        if primary.is_some() && fixture.frontend.is_some() {
            // This workflow deliberately targets the checkout's base instance.
            // Give its route the same identity without disabling local inheritance.
            let path = dir.join("hack.project.json");
            let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            doc["worktree"] = json!({"auto_branch":false});
            fs::write(path, doc.to_string()).unwrap();
        }
        let start = |args: &[&str]| {
            let data: Value = serde_json::from_slice(&fixture.run(args)).unwrap();
            assert_eq!(data["data"]["readiness"], "ready");
            fixture.check_intent(None, false);
            assert_eq!(data["data"]["services"]["started"], json!(["web"]));
            let ps = fixture.observe();
            assert_eq!(ps["data"]["status"], "observed");
            assert!(ps["data"]["run"].is_string());
            let tags = ps["data"]["imageTags"]
                .as_array()
                .expect("active service image resolution");
            assert_eq!(tags.len(), 1);
            assert_eq!(tags[0]["aliases"], json!(["oven/bun:1.4.4-slim"]));
            assert!(!dir.join(".internal/native-runs").exists());
            ps["data"]["run"].clone()
        };
        let exec = |script: &str, changed: bool| {
            let output = fixture
                .command(&["exec", "web", "--", "/bin/sh", "-ec", script])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "authored exec failed with {}",
                output.status
            );
            assert!(output.stdout.is_empty());
            assert_eq!(
                String::from_utf8_lossy(&output.stderr).contains("changed since it started"),
                changed
            );
        };
        let stop = |expected: &str| {
            let down: Value = serde_json::from_slice(&fixture.run(&["down", "--json"])).unwrap();
            assert_eq!(down["status"], expected);
            assert_eq!(down["dataPreserved"], true);
            assert_eq!(down["run"].is_string(), expected == "stopped");
            fixture.check_intent(None, true);
            fixture.quiet();
            down
        };
        let first = if fixture.standard {
            start(&["up", "-d", "--profile", "ui", "--json"])
        } else {
            fixture.first_authored_restart()
        };
        let root = fixture.root.join("project");
        let path = root.to_str().unwrap();
        let snapshot: Value = serde_json::from_slice(&fixture.run(&[
            "--hack-dashboard-status",
            "--no-interactive",
            "ps",
            "--path",
            path,
            "--json",
        ]))
        .unwrap();
        let old = snapshot["data"]["dashboardDirect"].as_str().unwrap();
        assert!(fixture.observe()["data"].get("dashboardDirect").is_none());
        fixture.service_listing("running", "web");
        if let Some(frontend) = &fixture.frontend {
            frontend.verify(&fixture, "first", None);
        }
        fixture.refuses_targeted_start("web", "E_NATIVE_PROJECT_UNSUPPORTED");
        let same = start(&["up", "-d", "--json"]);
        assert_eq!(first, same);
        exec(
            r#"test -e /tmp/alpha && test "$DEST" = alpha && test -z "${SOURCE+x}" && touch /data/keep"#,
            false,
        );
        if let Some(parent) = &primary {
            local(parent, "beta");
        } else {
            input::select(&dir, "beta");
        }
        exec(
            r#"test -e /tmp/alpha && test "$DEST" = beta && test "$SECOND" = beta && test -z "${SOURCE+x}""#,
            true,
        );
        #[cfg(direct_stream)]
        fixture.check_stream("web", true);
        if let Some(parent) = &primary {
            // The checkout wins even when the primary later changes.
            local(&dir, "beta");
            local(parent, "alpha");
            exec(
                r#"test "$DEST" = beta && test "$SECOND" = beta && test -z "${SOURCE+x}""#,
                true,
            );
        }
        let stale = fixture.observe();
        assert_eq!(stale["data"]["env"]["staleServices"], json!(["web"]));
        let changed = fixture
            .command(&["exec", "web", "--env", "base", "--", "false"])
            .output()
            .unwrap();
        assert!(!changed.status.success());
        assert_eq!(fixture.observe()["data"]["run"], first);
        start(&["restart", "--json"]);
        exec(
            r#"test -e /tmp/beta && test "$DEST" = beta && test -e /data/keep"#,
            false,
        );
        assert_eq!(fixture.observe()["data"]["env"]["stale"], false);
        stop("stopped");
        fixture.check_authored_idle();
        fixture.refuses_targeted_start("web", "E_NATIVE_PROJECT_UNSUPPORTED");
        let again = start(&["up", "-d", "--offline", "--json"]);
        assert_ne!(first, again);
        let stale = fixture
            .command(&[
                "--hack-dashboard-direct",
                old,
                "--no-interactive",
                "down",
                "--path",
                path,
            ])
            .output()
            .unwrap();
        assert_eq!(stale.status.code(), Some(1));
        assert_eq!(fixture.observe()["data"]["run"], again);
        if let Some(frontend) = &fixture.frontend {
            frontend.verify(&fixture, "second", None);
        }
        exec("test -e /tmp/beta && test -e /data/keep", false);
        stop("stopped");
        if primary.is_some() && cfg!(direct_finite) {
            // Neither a repeated up, an in-place restart nor another
            // explicit down replays the completed phase.
            let idle = stop("not_started");
            assert_eq!(
                idle,
                json!({"backend":"native","status":"not_started","dataPreserved":true})
            );
            assert_eq!(
                fs::read_to_string(fixture.root.join("events")).unwrap(),
                "setup-first\nstarted-first\ndrain-second\nfinished-second\nsetup-second\nstarted-second\ndrain-second\nfinished-second\n"
            );
        }
        assert!(!fixture.root.join("home/action").exists());
        assert!(!dir.join("docker-compose.yml").exists());
    }
}

#[test]
#[ignore = "requires the installed Apple Silicon CLI and registry access"]
fn installed_authored_pull_profiles() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let parent = Project::create();
    let (project, _) = parent.authored_fixture(false);
    assert!(project.frontend.is_none(), "use the fixture without routes");
    let checkout = project.root.join("project");
    for (selector, project_id, profile, image) in [
        ("--project", "lab", "ui", "docker.io/oven/bun:1.4.4-slim"),
        (
            "--path",
            checkout.to_str().unwrap(),
            "other",
            "docker.io/library/busybox:1.37",
        ),
    ] {
        let out = project
            .command(&[
                "pull",
                selector,
                project_id,
                "--env",
                "qa",
                "--profile",
                profile,
                "--json",
            ])
            .current_dir(&project.root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{selector} pull failed with {}",
            out.status
        );
        super::examples::assert_pull_receipts(&project, &out.stdout, &[image]);
        project.check_pull_only();
        project.check_intent(None, true);
    }
    assert!(!checkout.join(".hack/docker-compose.yml").exists());
}

#[test]
#[ignore = "requires an installed Apple Silicon Direct build and a fresh runtime home"]
fn installed_authored_first_restart() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    let (fixture, _) = project.authored_fixture(false);
    let first = fixture.first_authored_restart();
    fixture.check_web_working_directory();
    let down: Value = serde_json::from_slice(&fixture.run(&["down", "--json"])).unwrap();
    assert_eq!(down["status"], "stopped");
    assert_eq!(down["run"], first);
    assert_eq!(down["dataPreserved"], true);
    fixture.check_authored_idle();
    let runs = fixture
        .root
        .join("project/.hack/.internal/native-authored-runs");
    let record = fs::read_dir(&runs)
        .unwrap()
        .map(|item| item.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let before = fs::read(&record).unwrap();
    let other: Value =
        serde_json::from_slice(&fixture.run(&["down", "--branch", "linked", "--json"])).unwrap();
    assert_eq!(other["data"]["outcome"], "nothing_retained");
    assert_eq!(other["data"]["branch"], "linked");
    assert!(fs::read(&record).unwrap() == before);
    fixture.check_authored_idle();
    assert!(
        !fixture
            .root
            .join("project/.hack/docker-compose.yml")
            .exists()
    );
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation and access to the fixture registry"]
fn installed_inaccessible_image_directory_stops_first_start() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let parent = Project::create();
    let (fixture, _) = parent.authored_fixture(false);
    let file = fixture.root.join("project/.hack/hack.project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    // Pin the Bun image whose default directory is under a mode 0700 home.
    // Entering it as guest root before dropping to the service user would work.
    let web = &mut doc["services"]["web"];
    web["image"] = json!(
        "docker.io/oven/bun@sha256:1846adf22496bd711036aae8be147e57bdebbaea2e5264e3e0b5af1db187d9a4"
    );
    web.as_object_mut().unwrap().remove("working_directory");
    fs::write(&file, doc.to_string()).unwrap();
    let output = fixture
        .command(&["restart", "--profile", "ui", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "E_UNEXPECTED");
    let message = report["error"]["message"].as_str().unwrap();
    assert!(message.contains("Hack stopped the VM"));
    assert!(message.contains("working_directory"));
    assert!(!message.contains('/'));
    assert!(!fixture.root.join("home/action").exists());
    fixture.check_authored_idle();

    // Recover on the same image without changing its permissions or the user.
    doc["services"]["web"]["working_directory"] = json!("/tmp");
    fs::write(file, doc.to_string()).unwrap();
    let retry = fixture.run(&["up", "-d", "--profile", "ui", "--offline", "--json"]);
    let ready: Value = serde_json::from_slice(&retry).unwrap();
    assert_eq!(ready["data"]["readiness"], "ready");
    fixture.check_web_working_directory();
    fixture.run(&["down", "--json"]);
    fixture.check_authored_idle();
}

#[test]
#[ignore = "requires an isolated installed Direct CLI and a guest with image access"]
fn installed_handwritten_up_registers_before_any_checkout_read() {
    let fixture = Project::unregistered(|root| {
        let dir = root.join(".hack");
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("hack.config.json"),
            json!({"schema_version":1,"name":"lab","services":{
                "web":{"image":"busybox:1.37","command":{"exec":["sleep","3600"]}}
            }})
            .to_string(),
        )
        .unwrap();
    });
    let path = "/usr/bin:/bin:/usr/sbin:/sbin";
    assert!(env::split_paths(path).all(|p| !p.join("docker").exists()));
    let neutral = |args: &[&str]| {
        let out = fixture
            .command(args)
            .current_dir(&fixture.root)
            .env("HACK_RUNTIME_BACKEND", "native")
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} failed with {}",
            args[0],
            out.status
        );
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reply["ok"], true);
        reply["data"].clone()
    };
    let root = fixture.root.join("project");
    let checkout = root.to_str().unwrap();
    let registry = fixture.root.join("home/.hack/projects.json");
    let offline = || neutral(&["projects", "--observe", "--summary", "--json"]);
    assert_eq!(offline()["projects"], json!([]));
    assert!(!registry.exists());
    let up = neutral(&["up", "-d", "--wait", "--path", checkout, "--json"]);
    assert_eq!(up["readiness"], "ready");
    // Capture the row before even a read-only CLI call can mask a missed write.
    let saved: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let row = &saved["projects"][0];
    assert_eq!(row["repoRoot"], json!(root));
    assert!(row.get("autostart").is_none());
    let id = row["id"].as_str().unwrap();
    assert!(!id.is_empty());
    for expected in ["running", "stopped"] {
        let before = fs::read(&registry).unwrap();
        let inventory = offline();
        assert_eq!(inventory["projects"].as_array().unwrap().len(), 1);
        assert_eq!(inventory["projects"][0]["project_id"], id);
        let live = neutral(&["projects", "--observe", "--runtime", "--json"]);
        assert_eq!(fs::read(&registry).unwrap(), before);
        assert_eq!(live["projects"].as_array().unwrap().len(), 1);
        let project = &live["projects"][0];
        assert_eq!(project["project_id"], id);
        assert_eq!(project["engine"], "native");
        assert_eq!(project["state"], expected);
        if expected == "running" {
            assert_eq!(project["services"].as_array().unwrap().len(), 1);
            assert_eq!(project["services"][0]["name"], "web");
            assert_eq!(project["services"][0]["ready"], true);
            let named = neutral(&["status", "--project", "lab", "--json"]);
            assert_eq!(named["readiness"], "ready");
            let down = fixture
                .command(&["down", "--path", checkout, "--json"])
                .current_dir(&fixture.root)
                .env("HACK_RUNTIME_BACKEND", "native")
                .env("PATH", path)
                .output()
                .unwrap();
            assert!(down.status.success());
            let result: Value = serde_json::from_slice(&down.stdout).unwrap();
            assert_eq!(result["status"], "stopped");
        }
    }
    fixture.quiet();
}

#[test]
#[ignore = "requires an installed standard Apple Silicon CLI, pinned Caddy and image downloads"]
fn installed_unedited_starter() {
    let mut fixture = Project::unregistered(|root| {
        // The parent remains private. The guest must be able to traverse
        // the shared checkout and read its two files even under umask 077.
        fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
        for (name, contents) in [
            (
                "package.json",
                r#"{"name":"lab","private":true,"scripts":{"dev":"bun index.ts"}}"#,
            ),
            (
                "index.ts",
                r#"const boot = crypto.randomUUID();
Bun.serve({hostname:"0.0.0.0",port:3000,fetch:()=>new Response("starter:"+boot)});
"#,
            ),
        ] {
            let path = root.join(name);
            fs::write(&path, contents).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    });
    assert!(fixture.standard, "set HACK_TEST_DIRECT_STANDARD=1");
    fixture.frontend = Frontend::selected();
    let frontend = fixture.frontend.as_ref().expect("pinned Caddy");
    let dir = fixture.root.join("project/.hack");
    let config = dir.join("hack.config.json");
    let init = ["init", "--auto", "--name", "lab"];
    let message = fixture.run(&init);
    let guide = String::from_utf8_lossy(&message);
    assert!(guide.contains("HACK_NATIVE_SHARED_SOURCE=1"));
    assert!(guide.contains("including ignored files"));
    assert!(!guide.contains("global install"));
    let written = fs::read(&config).unwrap();
    let doc: Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert!(doc["runtime"]["engine"].is_null());
    assert!(!dir.join("docker-compose.yml").exists());
    assert_eq!(doc["services"]["lab"]["mounts"][0]["access"], "read-only");
    assert_eq!(doc["routes"]["http"]["lab"]["port"], 3000);
    assert_eq!(
        fixture.command(&init).output().unwrap().status.code(),
        Some(1)
    );
    assert_eq!(fs::read(&config).unwrap(), written);
    fixture.run(&["config", "validate", "--json"]);

    let check = || {
        let body = frontend.get(&fixture, "lab.hack.local", &["open", "--json"]);
        let boot = body
            .strip_prefix(b"starter:")
            .expect("expected the generated service");
        assert_eq!(boot.len(), 36);
        assert_eq!(fixture.observe()["data"]["status"], "observed");
        assert!(!fixture.root.join("home/inventory").exists());
        body
    };
    let up = ["up", "--detach", "--wait", "--json"];
    let refused = fixture
        .command(&up)
        .env_remove("HACK_NATIVE_SHARED_SOURCE")
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let cause = String::from_utf8_lossy(&refused.stdout).into_owned()
        + &String::from_utf8_lossy(&refused.stderr);
    assert!(cause.contains("E_PERMISSION") && cause.contains("HACK_NATIVE_SHARED_SOURCE"));
    assert!(!fixture.root.join("home/action").exists());
    assert!(!fixture.root.join("home/inventory").exists());
    fixture.run(&up);
    let initial = check();
    // A one-command source grant suffices. Check both service and one-off
    // commands from a new process with the grant removed.
    for op in ["exec", "run"] {
        let child = fixture
            .command(&[
                op,
                "lab",
                "--",
                "/bin/sh",
                "-ec",
                "test -r index.ts; echo starter-ok",
            ])
            .env_remove("HACK_NATIVE_SHARED_SOURCE")
            .output()
            .unwrap();
        assert!(child.status.success(), "{op} failed");
        assert_eq!(child.stdout, b"starter-ok\n");
    }
    fixture.run(&up);
    assert_eq!(check(), initial);
    fixture.run(&["restart", "--json"]);
    assert_ne!(check(), initial);
    // Machine-wide discovery normally probes Docker. The registered Direct
    // project must still appear when Docker is entirely absent.
    let path = "/usr/bin:/bin:/usr/sbin:/sbin";
    assert!(env::split_paths(path).all(|p| !p.join("docker").exists()));
    let all = fixture
        .command(&["projects", "--json"])
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(all.status.success());
    let view: Value = serde_json::from_slice(&all.stdout).unwrap();
    let rows = view["projects"].as_array().expect("project list");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "lab");
    assert_eq!(rows[0]["backend"], "native");
    assert_eq!(rows[0]["state"], "running");
    assert_eq!(rows[0]["engine"], "native");
    assert_eq!(rows[0]["services"].as_array().unwrap().len(), 1);
    fixture.run(&["down", "--json"]);
    assert!(!fixture.root.join("home/action").exists());
    assert!(!fixture.root.join("home/inventory").exists());
    assert_eq!(fs::read(&config).unwrap(), written);
    fixture.quiet();
    frontend.check_released();
}

#[test]
#[ignore = "requires an installed Apple Silicon Rust CLI and pinned Caddy"]
fn installed_routed_port_change() {
    let project = Project::create();
    let (fixture, _) = project.authored_fixture(false);
    let frontend = fixture.frontend.as_ref().expect("pinned Caddy");
    fixture.run(&["up", "-d", "--profile", "ui", "--json"]);
    frontend.verify(&fixture, "first", None);
    let run = fixture.observe()["data"]["run"].clone();
    assert!(run.is_string());
    frontend.check_route_readers(&fixture, true);
    assert_eq!(fixture.observe()["data"]["run"], run);
    fixture.run(&["up", "-d", "--json"]);
    assert_eq!(fixture.observe()["data"]["run"], run);
    input::select(&fixture.root.join("project/.hack"), "beta");

    // A failed check after dispatch would still expose the new response.
    let invalid = fixture
        .command(&["restart", "--json"])
        .env("HACK_NATIVE_HTTPS_PORT", (frontend.port ^ 1).to_string())
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    frontend.verify(&fixture, "first", None);
    fixture.run(&["restart", "--json"]);
    frontend.verify(&fixture, "second", None);
    fixture.run(&["down", "--json"]);
    frontend.check_route_readers(&fixture, false);
    fixture.quiet();
}

#[test]
#[ignore = "requires installed Apple Silicon Rust and TypeScript CLIs and pinned Caddy"]
fn installed_routed_authored_worktree() {
    let project = Project::create();
    let reference = project.reference().expect("TypeScript CLI path");
    let (fixture, _) = project.authored_fixture(true);
    let frontend = fixture.frontend.as_ref().expect("pinned Caddy");
    // HACK-3048. A Git-derived hostname cannot be served by the base run.
    let refused = fixture
        .command(&["up", "-d", "--profile", "ui", "--json"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let error: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_NATIVE_SETUP_REQUIRED");
    for name in ["events", "n", "project/.hack/.internal", "home/action"] {
        assert!(!fixture.root.join(name).exists());
    }
    // Observe the linked VM from a separate registry rooted at the primary.
    // Keep the launcher's registration intact for shutdown.
    let home = fixture.root.join("observer");
    fs::create_dir_all(home.join(".hack")).unwrap();
    let primary = fixture.root.join("primary");
    let linked = fixture.root.join("project");
    let seen = "2026-02-02T00:00:00Z";
    let registry = home.join(".hack/projects.json");
    let saved = json!({"version":1,"projects":[{
        "id":"observer","name":"lab","repoRoot":primary,"projectDir":primary.join(".hack"),
        "projectDirName":".hack","createdAt":seen,
        "worktrees":[{"path":linked,"lastSeenAt":seen,"branch":"different"}]
    }]})
    .to_string();
    fs::write(&registry, &saved).unwrap();
    let list = |binary: &std::path::Path, branch: &str, observe: bool| {
        let mut cmd = fixture.command_at(
            binary,
            &[
                "projects",
                "--no-daemon",
                "--project",
                "lab",
                "--branch",
                branch,
                "--json",
            ],
        );
        if observe {
            cmd.args(["--observe", "--runtime"]).current_dir(&primary);
        }
        cmd.env("HOME", &home).output()
    };
    let data: Value = serde_json::from_slice(&fixture.run(&[
        "up",
        "-d",
        "--branch",
        "linked",
        "--profile",
        "ui",
        "--json",
    ]))
    .unwrap();
    assert_eq!(data["data"]["readiness"], "ready");
    frontend.verify(&fixture, "first", Some("linked"));
    // Observe both spellings before and after shutdown. The rendered
    // filter is normalized, but the selected run is case-sensitive.
    let compare = |observe: bool| {
        ["linked", "Linked"].map(|name| {
            (
                list(&fixture.hack, name, observe),
                list(&reference, name, observe),
            )
        })
    };
    let observations = [true, false].map(compare);
    let down: Value =
        serde_json::from_slice(&fixture.run(&["down", "--branch", "linked", "--json"])).unwrap();
    assert_eq!(down["status"], "stopped");
    fixture.quiet();
    let row = |result: std::io::Result<std::process::Output>| {
        let output = result.unwrap();
        assert!(
            output.status.success(),
            "branch observation failed with {}",
            output.status
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let data = if let Some(data) = report.get("data") {
            assert_eq!(report["ok"], true);
            assert_eq!(data["observe"], true);
            data
        } else {
            &report
        };
        assert_eq!(data["branch"], "linked");
        let rows = data["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        rows[0].clone()
    };
    let check = |(rust, ts), matched: bool, running: bool| {
        let current = row(rust);
        let state = if running { "running" } else { "stopped" };
        for field in ["state", "status", "runtime_status"] {
            assert_eq!(current[field], state);
        }
        assert!(current["state_reason"].is_null());
        let records = current["native_branch_runtime"].as_array().unwrap();
        assert_eq!(records.len(), usize::from(matched));
        if matched {
            assert_eq!(records[0]["checkout"]["root"], json!(linked));
            assert_eq!(records[0]["checkout"]["kind"], "worktree");
            assert_eq!(records[0]["branch"], "linked");
            assert_eq!(records[0]["state"], "recorded");
        }
        let services = current["services"].as_array().unwrap();
        assert_eq!(services.len(), usize::from(running));
        if running {
            assert_eq!(services[0]["name"], "web");
            assert_eq!(services[0]["state"], "running");
            assert_eq!(services[0]["ready"], true);
        }
        let expected = row(ts);
        assert!(
            current == expected,
            "linked listing differs (exact match: {matched}, running: {running})"
        );
    };
    for [exact, alias] in observations {
        check(exact, true, true);
        check(alias, false, false);
    }
    for [exact, alias] in [true, false].map(compare) {
        check(exact, true, false);
        check(alias, false, false);
    }
    assert_eq!(fs::read_to_string(&registry).unwrap(), saved);
    for base in ["home", "observer"] {
        assert!(!fixture.root.join(base).join("action").exists());
    }
}
