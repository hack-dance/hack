//! A login shell is a fixture executable. Never start a user's real profile.
mod common;
#[path = "common/compiler.rs"]
mod compiler;
#[path = "host/nested.rs"]
mod nested;
#[path = "common/repository.rs"]
mod repository;
use common::Fixture;
use repository::git;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Stdio},
};

const COMPOSE: &str =
    "services:\n  web:\n    image: example/web:1\n  db:\n    image: example/db:1\n";
const BASE: &str = r#"version: 1
secretsprovider: project_key
values:
  global:
    DB_HOST: db
    DATABASE_URL: pg://user:pass@db:5432/path?db
    LAYER: base
    REMOVED: lower
    SHARED: global
  web:
    LAYER: web
    SHARED: service
  host:
    LAYER: host
"#;
fn project() -> Fixture {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), COMPOSE).unwrap();
    fs::write(f.path.join(".hack/hack.env.default.yaml"), BASE).unwrap();
    f
}
fn shell(f: &Fixture, family: &str) -> Command {
    let mut c = f.cmd();
    c.env("SHELL", f.path.join("login")).args([family, "shell"]);
    c
}
fn private(path: &Path, doc: &str) {
    fs::write(path, doc).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn shell_selects_scope_before_rewriting_only_the_host_view() {
    let f = project();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("hack.config.json"),
        br#"{"name":"demo","env":{"default_overlay":"qa"}}"#,
    )
    .unwrap();
    fs::write(dir.join("hack.env.qa.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    LAYER: overlay\n    REMOVED: null\n").unwrap();
    f.script(
        "login",
        r#"
test "$#" = 1 && test "$1" = -l
test "$PWD" = "$HOME"
echo launched >> starts
printf '%s\n' "$DB_HOST" "$DATABASE_URL" "$LAYER" "$SHARED" "${REMOVED-absent}"
cat
echo note >&2
exit 23"#,
    );
    fs::create_dir(f.path.join("nested")).unwrap();
    for (family, flags, expected) in [
        (
            "host",
            &["--scope", "web", "--service", "web"][..],
            "127.0.0.1\npg://user:pass@127.0.0.1:5432/path?db\noverlay\nservice\nabsent",
        ),
        (
            "env",
            &["--service", "web", "--target", "compose", "--env", "base"],
            "db\npg://user:pass@db:5432/path?db\nweb\nservice\nlower",
        ),
        (
            "host",
            &["--env", "missing", "--no-interactive"],
            "127.0.0.1\npg://user:pass@127.0.0.1:5432/path?db\nhost\nglobal\nlower",
        ),
    ] {
        let mut child = shell(&f, family)
            .current_dir(f.path.join("nested"))
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"input\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(23), "{out:?}");
        assert_eq!(out.stdout, format!("{expected}\ninput\n").as_bytes());
        assert_eq!(out.stderr, b"note\n");
    }
    assert_eq!(
        fs::read_to_string(f.path.join("starts"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

#[test]
fn a_declared_host_is_a_service_and_named_selection_uses_the_registry_root() {
    let f = project();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        format!("{COMPOSE}  host:\n    image: example/host:1\n"),
    )
    .unwrap();
    fs::write(f.path.join(".hack/projects.json"),serde_json::to_vec(&serde_json::json!({
        "version":1,"projects":[{"id":"demo","name":"demo","repoRoot":f.path,"projectDirName":".hack",
            "projectDir":f.path.join(".hack"),"createdAt":"2026-01-01T00:00:00Z"}]
    })).unwrap()).unwrap();
    f.script("login", r#"printf '%s\n' "$LAYER" "$PWD""#);
    for scope in ["web", "host"] {
        let out = shell(&f, "host")
            .args(["--project", "demo", "--scope", scope])
            .current_dir(f.path.parent().unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            out.stdout,
            format!("{scope}\n{}\n", f.path.display()).as_bytes()
        );
    }
}

#[test]
fn candidate_trust_and_plaintext_overrides_cannot_leak_launcher_keys() {
    let f = project();
    let cli = f.path.join("managed");
    let pki = cli.join("caddy/pki");
    fs::create_dir_all(&pki).unwrap();
    for file in ["caddy-local-authority.crt", "caddy-host-trust-bundle.pem"] {
        fs::write(pki.join(file), b"fixture").unwrap();
    }
    private(
        &f.path.join(".hack/hack.env.local.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    HACK_GATEWAY_TOKEN: SYNTHETIC\n    SHELL: overlay\n    SSL_CERT_FILE: chosen\n    HACK_LOCAL_CA_CERT: ignored\n",
    );
    f.script("login",r#"
test "$SHELL" = overlay
test "$HACK_HOME" = "$HOME/managed"
test "$HACK_NATIVE_HOME" = "$HOME/native"
test "$HACK_RUNTIME_BACKEND" = native
test -z "${HACK_ENV_SECRET_KEY+x}${HACK_GATEWAY_TOKEN+x}"
test -z "${HACK_DAEMON_LOGIN_SERVICE+x}${HACK_AUTOSTART_PROJECT_ID+x}"
test -z "${HACK_CANDIDATE_DEFAULT+x}${HACK_CANDIDATE_CLI_HOME+x}${HACK_CANDIDATE_NATIVE_HOME+x}${HACK_GLOBAL_CONFIG_PATH+x}"
test "$HACK_LOCAL_CA_CERT" = "$HACK_HOME/caddy/pki/caddy-local-authority.crt"
test "$HACK_HOST_TRUST_BUNDLE" = "$HACK_HOME/caddy/pki/caddy-host-trust-bundle.pem"
test "$CURL_CA_BUNDLE" = "$HACK_HOST_TRUST_BUNDLE"
test "$NODE_EXTRA_CA_CERTS" = "$HACK_LOCAL_CA_CERT"
test "$SSL_CERT_FILE" = chosen
echo ready"#);
    let out = shell(&f, "env")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_CLI_HOME", cli)
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("HACK_GLOBAL_CONFIG_PATH", f.path.join("old.json"))
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .env("HACK_DAEMON_LOGIN_SERVICE", "1")
        .env("HACK_AUTOSTART_PROJECT_ID", "fixture")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ready\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn empty_compose_inputs_use_the_selected_legacy_backend_before_shell_launch() {
    let f = project();
    f.script("login", "echo direct");
    f.script("hack-cli-compat", "exit 42");
    let enabled = r#"{"controlPlane":{"secrets":{"storePlaintextInBackend":true}}}"#;
    let global = f.path.join("global.json");
    let env = f.path.join(".hack/hack.env.default.yaml");
    let config = f.path.join(".hack/hack.config.json");
    fs::write(&global, enabled).unwrap();
    let invoke = || {
        let mut cmd = shell(&f, "host");
        cmd.env("HACK_GLOBAL_CONFIG_PATH", &global);
        cmd
    };
    // A plaintext YAML layer uses the modern resolver, even if legacy
    // storage would require a provider for this same project.
    assert_eq!(invoke().output().unwrap().stdout, b"direct\n");
    fs::remove_file(&env).unwrap();
    let check = |mut cmd: Command| {
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
    };
    check(invoke());
    let home = f.path.join("candidate");
    fs::create_dir(&home).unwrap();
    let candidate = || {
        let mut cmd = invoke();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &home)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"));
        cmd
    };
    assert_eq!(candidate().output().unwrap().stdout, b"direct\n");
    fs::write(home.join("hack.config.json"), enabled).unwrap();
    check(candidate());
    fs::write(&global, "{}").unwrap();
    assert_eq!(invoke().output().unwrap().stdout, b"direct\n");
    fs::write(&config, enabled).unwrap();
    check(invoke());
}

#[test]
fn shell_signal_is_reported_as_an_exit_code_without_a_second_launch() {
    let f = project();
    f.script(
        "login",
        r#"echo launched >> starts
kill -TERM "$$""#,
    );
    f.script("hack-cli-compat", "exit 42");
    let out = shell(&f, "host").output().unwrap();
    assert_eq!(out.status.code(), Some(143), "{out:?}");
    assert_eq!(fs::read(f.path.join("starts")).unwrap(), b"launched\n");
}

#[test]
fn loose_local_values_warn_once_before_each_distinct_mode_and_allow_a_single_login() {
    let f = project();
    f.script("login", "echo started >> starts");
    f.script("hack-cli-compat", "exit 42");
    let path = f.path.join(".hack/hack.env.local.yaml");
    private(&path, BASE);
    for (mode, show) in [(0o644, true), (0o644, false), (0o640, true)] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        let result = shell(&f, "host").output().unwrap();
        assert!(result.status.success() && result.stdout.is_empty());
        let err = String::from_utf8(result.stderr).unwrap();
        assert_eq!(!err.is_empty(), show);
        if show {
            assert!(err.contains(&format!("mode {mode:04o}")));
            assert!(!err.contains("DATABASE_URL") && !err.contains("pg://"));
        }
    }
    assert_eq!(
        fs::read_to_string(f.path.join("starts")).unwrap(),
        "started\nstarted\nstarted\n"
    );
}

#[test]
fn unsupported_inputs_transfer_before_launch_without_exposing_values() {
    let f = project();
    f.script("login", "echo started >> starts");
    f.script("hack-cli-compat", "exit 42");
    let check = |flags: &[&str]| {
        let out = shell(&f, "host").args(flags).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{flags:?} {out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert!(!f.path.join("starts").exists());
    };
    check(&["--scope", "web", "--service", "db"]);
    check(&["--scope", "unknown"]);
    check(&["--target", "invalid"]);
    let invalid = shell(&f, "host")
        .args(["--env", "BAD=EXAMPLE"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("Invalid --env value."));
    assert!(!String::from_utf8_lossy(&invalid.stdout).contains("BAD=EXAMPLE"));
    assert!(!String::from_utf8_lossy(&invalid.stderr).contains("BAD=EXAMPLE"));
    assert!(!f.path.join("starts").exists());
    let dir = f.path.join(".hack");
    for (name, content) in [
        (".env", "NAME=SYNTHETIC"),
        ("hack.env.json", "{}"),
        (
            "hack.env.local.yaml",
            "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    X: {secure: SYNTHETIC}\n",
        ),
        (
            "hack.env.local.yaml",
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    X: {ref: example}\n",
        ),
    ] {
        let path = dir.join(name);
        private(&path, content);
        check(&[]);
        fs::remove_file(path).unwrap();
    }
    let link = dir.join("hack.env.local.yaml");
    symlink(dir.join("hack.env.default.yaml"), &link).unwrap();
    check(&[]);
    fs::remove_file(link).unwrap();
    let hash = hack_runtime_core::Hex(Sha256::digest(f.path.to_str().unwrap().as_bytes()));
    let slot = dir.join("env-migrations").join(format!("{hash:x}"));
    fs::create_dir_all(&slot).unwrap();
    fs::write(slot.join("journal.json"), "{}").unwrap();
    check(&[]);
}

#[path = "common/pty.rs"]
mod pty;

#[test]
fn login_keeps_the_controlling_terminal_and_accepts_input() {
    let f = project();
    f.script(
        "login",
        r#"
test -t 0 && test -t 1 && test -t 2
echo waiting-for-input
read -r line
test "$line" = accept
echo "read-$LAYER" >&2
exit 9"#,
    );
    let mut p = pty::Pty::spawn(&mut shell(&f, "env"));
    p.until(|p| p.sent("waiting-for-input"));
    p.send(b"accept\n");
    p.expect_exit(9);
    assert!(p.sent("read-host"));
}

#[test]
fn linked_project_inherits_primary_only_at_the_exact_project_root() {
    let f = project();
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    fs::create_dir(&primary).unwrap();
    fs::rename(f.path.join(".hack"), primary.join(".hack")).unwrap();
    git(&primary, &["init", "-q", "-b", "main"]);
    git(&primary, &["add", ".hack"]);
    git(&primary, &["commit", "-qm", "fixture"]);
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "topic", "../linked"],
    );
    let local = |root: &Path, value: &str| {
        private(
            &root.join(".hack/hack.env.local.yaml"),
            &format!(
                "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    LAYER: {value}\n"
            ),
        );
    };
    local(&primary, "primary");
    f.script("login", r#"echo "$LAYER""#);
    f.script("hack-cli-compat", "exit 42");
    let read = |path: &Path| shell(&f, "host").current_dir(path).output().unwrap();
    assert_eq!(read(&linked).stdout, b"primary\n");
    local(&linked, "checkout");
    assert_eq!(read(&linked).stdout, b"checkout\n");
    let nested = linked.join("apps/api");
    fs::create_dir_all(nested.join(".hack")).unwrap();
    fs::write(nested.join(".hack/docker-compose.yml"), COMPOSE).unwrap();
    private(
        &nested.join(".hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    LAYER: base\n",
    );
    assert_eq!(read(&nested).stdout, b"base\n");
    local(&nested, "nested");
    assert_eq!(read(&nested).stdout, b"nested\n");
    let local_path = ".hack/hack.env.local.yaml";
    git(&nested, &["add", "--force", "--", local_path]);
    let out = shell(&f, "host")
        .env("GIT_DIR", primary.join(".git"))
        .env("GIT_WORK_TREE", &primary)
        .current_dir(&nested)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "nested host exited with {}",
        out.status
    );
    assert_eq!(out.stdout, b"base\n");
}

fn native_project(root: &Path, value: &str) {
    let dir = root.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        br#"{"schema_version":1,"name":"site","services":{"web":{"image":"example/web:1"}}}"#,
    )
    .unwrap();
    private(
        &dir.join("hack.env.default.yaml"),
        &format!(
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: {value}\n"
        ),
    );
}

fn native_provider(root: &Path) {
    native_project(root, "{ref: op://fixture/alpha/text}");
}

fn approve_after_staging(f: &Fixture, root: &Path) {
    native_provider(root);
    f.script(
        "op",
        r#"cd "$STAGE"
printf x >> calls
printf ok > unrelated
git add -- unrelated
printf fixture-answer"#,
    );
    let result = f
        .cmd()
        .current_dir(root)
        .env("STAGE", root)
        .env("HACK_OP_PATH", f.path.join("op"))
        .args([
            "env",
            "exec",
            "--",
            "/bin/sh",
            "-c",
            r#"test "$DEMO" = fixture-answer && printf y >> child"#,
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "env exec exited with {}",
        result.status
    );
    git(root, &["ls-files", "--error-unmatch", "--", "unrelated"]);
    assert_eq!(fs::read(root.join("calls")).unwrap(), b"x");
    assert_eq!(fs::read(root.join("child")).unwrap(), b"y");
    assert!(result.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("fixture-answer"));
}

#[test]
fn native_provider_allows_unrelated_staging() {
    let f = Fixture::new();
    compiler::protocol(&f);
    let primary = f.path.join("primary");
    fs::create_dir(&primary).unwrap();
    git(&primary, &["init", "-q", "-b", "main", "--template="]);
    let nested = primary.join("apps/site");
    fs::create_dir_all(&nested).unwrap();
    approve_after_staging(&f, &nested);
    approve_after_staging(&f, &primary);
}

#[test]
fn native_provider_at_separate_git_root_needs_no_repository_key() {
    let f = Fixture::new();
    compiler::protocol(&f);
    let metadata = f.path.join("metadata");
    git(
        &f.path,
        &[
            "init",
            "-q",
            "--template=",
            "--separate-git-dir",
            metadata.to_str().unwrap(),
            "site",
        ],
    );
    approve_after_staging(&f, &f.path.join("site"));
}

#[test]
fn nested_native_provider_cannot_retarget_the_checkout_or_replay() {
    let f = Fixture::new();
    compiler::protocol(&f);
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    fs::create_dir(&primary).unwrap();
    git(&primary, &["init", "-q", "-b", "main", "--template="]);
    git(&primary, &["commit", "--allow-empty", "-qm", "fixture"]);
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "topic", "../linked"],
    );
    for parent in [linked, primary, f.path.join("standalone")] {
        let nested = parent.join("apps/site");
        native_provider(&nested);
        // The test provider creates a nearer Git root during the approval window.
        f.script(
            "op",
            r#"printf x >> "$MARK"
git init -q --template= "$NEARER"
printf fixture-answer"#,
        );
        let result = f
            .cmd()
            .current_dir(&nested)
            .env("HACK_OP_PATH", f.path.join("op"))
            .env("NEARER", parent.join("apps"))
            .env("MARK", parent.join("calls"))
            .args([
                "env",
                "exec",
                "--",
                "/bin/sh",
                "-c",
                r#"touch "$MARK.child""#,
            ])
            .output()
            .unwrap();
        assert!(parent.join("apps/.git").is_dir());
        assert_eq!(fs::read(parent.join("calls")).unwrap(), b"x");
        assert!(!parent.join("calls.child").exists());
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("No provider request was replayed"));
        assert!(!error.contains("fixture-answer"));
    }
}

#[test]
fn nested_plain_host_needs_no_git_probe_without_an_ambiguous_layer() {
    let f = project();
    git(&f.path, &["init", "-q", "-b", "main"]);
    let nested = f.path.join("packages/example");
    fs::create_dir_all(&nested).unwrap();
    fs::rename(f.path.join(".hack"), nested.join(".hack")).unwrap();
    f.script("hack-cli-compat", "exit 42");
    f.script("login", r#"echo "$LAYER""#);
    f.script("git", r#"touch "$HOME/unexpected-probe"; exit 12"#);
    let out = shell(&f, "host").current_dir(&nested).output().unwrap();
    assert!(
        out.status.success(),
        "nested host exited with {}",
        out.status
    );
    assert_eq!(out.stdout, b"host\n");
    assert!(!f.path.join("unexpected-probe").exists());
}

#[test]
fn nested_index_cancellation_cannot_launch_or_transfer() {
    use std::time::{Duration, Instant};
    let f = project();
    git(&f.path, &["init", "-q", "-b", "main"]);
    let nested = f.path.join("apps/example");
    fs::create_dir_all(&nested).unwrap();
    fs::rename(f.path.join(".hack"), nested.join(".hack")).unwrap();
    private(&nested.join(".hack/hack.env.local.yaml"), BASE);
    f.script("login", r#"touch "$HOME/launched""#);
    f.script("hack-cli-compat", r#"touch "$HOME/transferred"; exit 81"#);
    f.script(
        "git",
        r#"case "$*" in
      *ls-files*) touch "$HOME/query"; exec sleep 10 ;;
    esac
    exec /usr/bin/git "$@""#,
    );
    let mut child = shell(&f, "host")
        .current_dir(&nested)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f.path.join("query").is_file() {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the nested Git query never started");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: the wrapper is our own unreaped test child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let start = Instant::now();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(!f.path.join("launched").exists());
    assert!(!f.path.join("transferred").exists());
}

#[test]
fn changing_the_tracked_role_of_a_local_layer_before_launch_invalidates_it() {
    let f = project();
    git(&f.path, &["init", "-q", "-b", "main"]);
    private(&f.path.join(".hack/hack.env.local.yaml"), BASE);
    f.script("login", "echo started >> starts");
    f.script("hack-cli-compat", "exit 42");
    f.script(
        "git",
        r#"
case "$*" in
  *ls-files*)
    if test -f "$HOME/seen"; then printf '.hack/hack.env.local.yaml\0'; else touch "$HOME/seen"; fi
    exit 0;;
esac
exec /usr/bin/git "$@""#,
    );
    let out = shell(&f, "host").output().unwrap();
    assert!(f.path.join("seen").is_file());
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert!(!f.path.join("starts").exists());
}

#[test]
fn ps_persists_a_confirmed_interruption_and_omits_private_fields() {
    let f = Fixture::new();
    let home = f.path.join("managed");
    let dir = home.join("host-commands");
    fs::create_dir_all(&dir).unwrap();
    let id = "11111111-1111-4111-8111-111111111111";
    let file = dir.join(format!("{id}.json"));
    let record = serde_json::json!({
        "version":1,"id":id,"project":"demo","projectRoot":f.path,"executable":"task",
        "wrapper":{"pid":2000000001,"birth":"gone"},"child":{"pid":2000000002,"birth":null},
        "ownsProcessGroup":true,"processGroupId":2000000002,"lifetime":"command",
        "timeoutMs":null,"startedAt":"2026-01-01T00:00:00.000Z","finishedAt":null,
        "status":"running","exitCode":null,"cpuTimeMs":null,"maxRssBytes":null,"args":["NOT_PROJECTED"]
    });
    private(&file, &record.to_string());
    f.script("ps", "touch \"$HOME/used-path\"; exit 99");
    let query = |cmd: &[&str]| {
        f.cmd()
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &home)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .args(["host", "ps"])
            .args(cmd)
            .output()
            .unwrap()
    };
    let filtered = query(&["--json", "--project", "other"]);
    assert!(filtered.status.success(), "{filtered:?}");
    let result: serde_json::Value = serde_json::from_slice(&filtered.stdout).unwrap();
    assert_eq!(result["commands"], serde_json::json!([]));
    assert_eq!(result["snapshotAvailable"], true);
    let updated: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(updated["status"], "interrupted");
    assert!(updated["interruptedAt"].is_string() && !updated.to_string().contains("NOT_PROJECTED"));
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let inspect = || {
        let response = query(&["--json"]);
        let doc: serde_json::Value = serde_json::from_slice(&response.stdout).unwrap();
        assert_eq!(doc["commands"][0]["attention"], "completion_unknown");
        assert!(doc["lifecycle"].as_array().unwrap().is_empty());
        doc["commands"][0]["elapsedMs"].as_i64().unwrap()
    };
    assert_eq!(inspect(), inspect());
    let body = String::from_utf8(query(&[]).stdout).unwrap();
    assert!(body.contains("interrupted") && body.contains("n/a"));
    assert!(!f.path.join("used-path").exists());
}

#[test]
fn lifecycle_inspection_retains_its_own_supervisor_before_record_updates() {
    let f = project();
    f.script("hack-cli-compat", "exit 42");
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("projects.json"),
        serde_json::to_vec(&serde_json::json!({
            "version":1,"projects":[{"id":"demo","name":"demo","repoRoot":f.path,"projectDir":dir,
                "projectDirName":".hack","createdAt":"2026-01-01T00:00:00.000Z"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let query = || f.cmd().args(["host", "ps", "--json"]).output().unwrap();
    assert!(query().status.success());
    assert!(!dir.join("host-commands").exists());
    fs::create_dir_all(dir.join(".internal/lifecycle")).unwrap();
    assert_eq!(query().status.code(), Some(42));
}

#[test]
fn a_blocked_host_listing_cancels_in_both_output_modes() {
    use std::{
        io::Read,
        time::{Duration, Instant},
    };
    let f = Fixture::new();
    let dir = f.path.join(".hack/host-commands");
    fs::create_dir(&dir).unwrap();
    for n in 0..65 {
        let id = format!("11111111-1111-4111-8111-{n:012}");
        let r = serde_json::json!({
            "version":1,"id":id,"project":"fixture","projectRoot":f.path,
            "executable":"e".repeat(8192),"wrapper":{"pid":1,"birth":null},"child":{"pid":2,"birth":null},
            "ownsProcessGroup":false,"processGroupId":null,"lifetime":"command","timeoutMs":null,
            "startedAt":"2026-01-01T00:00:00.000Z","finishedAt":"2026-01-01T00:00:01.125Z",
            "status":"exited","exitCode":0,"cpuTimeMs":123,"maxRssBytes":0
        });
        private(&dir.join(format!("{id}.json")), &r.to_string());
    }
    for flags in [&["--json"][..], &[]] {
        let mut child = f
            .cmd()
            .args(["host", "ps"])
            .args(flags)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = [0u8];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut first)
            .unwrap();
        // SAFETY: the unreaped wrapper is our own child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let deadline = Instant::now() + Duration::from_secs(4);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("blocked on a paused reader");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(143));
    }
}
