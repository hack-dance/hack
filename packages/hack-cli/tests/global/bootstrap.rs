//! Compose installation with absent or simulated Docker executables.
//! Use a private PATH. An unpinned fixture version cannot download a package.
use super::*;
use std::path::Path;

fn command(f: &Fixture, bin: &Path) -> Command {
    let mut cmd = f.command_at(bin);
    cmd.env("PATH", &f.path)
        .env("HACK_HOME", f.path.join("global"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_MUTAGEN_VERSION", "fixture")
        .env("DOCKER_HOST", format!("unix://{}/absent", f.path.display()))
        .args(["global", "install"]);
    cmd
}

fn clean(f: &Fixture) {
    for path in [
        "global/caddy",
        "global/logging",
        "global/.global-install-version",
        "replay",
        "forbidden",
    ] {
        assert!(!f.path.join(path).exists(), "{path}");
    }
}

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("global")).unwrap();
    f.script("hack-cli-compat", ": > replay; exit 84");
    for tool in ["sudo", "security", "curl", "launchctl"] {
        f.script(tool, ": > forbidden; exit 89");
    }
    f
}

fn compare(peer: Option<&Path>) {
    let f = setup();
    let home = f.path.join("global");
    fs::write(
        home.join("hack.config.json"),
        r#"{"sessions":{"mux":"tmux"}}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"sessions":{"mux":"none"}}"#,
    )
    .unwrap();
    for (mux, expected, warning) in [
        ("", 0, "sessions.mux is set to tmux"),
        ("auto", 0, "sessions.mux is auto"),
        ("none", 0, ""),
        ("zellij", 1, "sessions.mux=zellij was removed"),
    ] {
        let run = |bin: &Path| {
            let result = command(&f, bin)
                .env("HACK_SESSIONS_MUX", mux)
                .arg("--no-interactive")
                .output()
                .unwrap();
            clean(&f);
            let stdout = String::from_utf8(result.stdout).unwrap();
            let stderr = String::from_utf8(result.stderr).unwrap();
            assert_eq!(result.status.code(), Some(expected), "{mux}: {stderr}");
            assert!(stdout.contains("mutagen not installed"));
            assert!(stderr.contains("unpinned-version"));
            if warning.is_empty() {
                assert!(!stderr.contains("sessions.mux"));
            } else {
                assert!(stderr.contains(warning), "{stderr}");
            }
            let message = stdout
                .find("Docker is not installed")
                .map(|i| stdout[i..].to_owned());
            assert_eq!(message.is_some(), expected == 0);
            (message, stderr)
        };
        let actual = run(&f.binary);
        if let Some(bin) = peer {
            assert_eq!(actual, run(bin));
        }
    }
}

#[test]
fn missing_docker_only_installs_optional_user_tools() {
    compare(None);
}

#[test]
#[ignore = "requires the compiled reference CLI"]
fn compare_without_docker() {
    let peer = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    compare(Some(Path::new(&peer)));
}

#[cfg(target_os = "linux")]
fn terminal_docker_install(peer: Option<&Path>) {
    let f = setup();
    f.script(
        "docker",
        r#"
        echo "$*" >> "$HOME/trace"
        case "$*" in
            info*) exit 0 ;;
            'compose version'*) exit 1 ;;
            *) : > "$HOME/forbidden"; exit 71 ;;
        esac
    "#,
    );
    let exe = peer.unwrap_or(&f.binary);
    let mut cmd = command(&f, exe);
    cmd.env("HACK_SESSIONS_MUX", "tmux");
    let mut tty = pty::Pty::spawn(&mut cmd);
    tty.expect_exit(1);
    assert!(tty.sent("mutagen not installed"));
    assert!(tty.sent("sessions.mux is set to tmux"));
    assert!(tty.sent("Compose"));
    let trace = fs::read_to_string(f.path.join("trace")).unwrap();
    assert_eq!(
        trace
            .lines()
            .filter(|line| line.starts_with("compose version"))
            .count(),
        1,
        "{trace}"
    );
    clean(&f);
}

#[cfg(target_os = "linux")]
#[test]
fn interactive_install_stops_before_network_changes_without_compose() {
    terminal_docker_install(None);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the compiled reference CLI"]
fn compare_interactive_install_stops_before_network_changes_without_compose() {
    let peer = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    terminal_docker_install(Some(Path::new(&peer)));
}

#[cfg(target_os = "linux")]
#[test]
fn docker_install_resolves_user_tools_before_network_changes() {
    let f = setup();
    f.script(
        "docker",
        r#"
        echo "$*" >> trace
        case "$*" in
            info) exit 0 ;;
            'compose version --short') exit 1 ;;
            *) : > forbidden; exit 71 ;;
        esac
    "#,
    );
    for (mode, hint, calls) in [
        ("zellij", "sessions.mux=zellij was removed", "info\n"),
        (
            "tmux",
            "sessions.mux is set to tmux",
            "info\ncompose version --short\n",
        ),
    ] {
        fs::write(f.path.join("trace"), "").unwrap();
        let result = command(&f, &f.binary)
            .env("HACK_SESSIONS_MUX", mode)
            .arg("--no-interactive")
            .output()
            .unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(1), "{stderr}");
        assert_eq!(stdout.matches("mutagen not installed").count(), 1);
        assert!(!stdout.contains("Docker is not installed"));
        assert!(stderr.contains(hint), "{stderr}");
        assert_eq!(fs::read_to_string(f.path.join("trace")).unwrap(), calls);
        clean(&f);
    }
}

#[test]
fn complete_managed_package_and_mux_need_no_install() {
    let f = setup();
    for file in ["global/bin/mutagen", "global/libexec/mutagen-agents.tar.gz"] {
        let path = f.path.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"fixture").unwrap();
    }
    f.script("tmux", ": > forbidden; exit 87");
    let result = command(&f, &f.binary).output().unwrap();
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("mutagen already installed"));
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!error.contains("sessions.mux") && !error.contains("unpinned-version"));
    clean(&f);
}

#[cfg(target_os = "macos")]
#[test]
fn optional_brew_packages_need_separate_consent_and_restore_the_terminal() {
    let f = setup();
    f.script(
        "brew",
        r#"echo "$*" >> brew.calls
if [ "$1" = list ];then exit 1;fi
test "$1" = install
exit "${FAIL_BREW:-0}""#,
    );
    let calls = || fs::read_to_string(f.path.join("brew.calls")).unwrap();
    assert!(
        command(&f, &f.binary)
            .arg("--no-interactive")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(calls(), "list chafa\nlist mkcert\n");
    let mut tty = pty::Pty::spawn(&mut command(&f, &f.binary));
    tty.until(|t| t.sent("Install chafa via Homebrew?"));
    tty.send(b"y");
    tty.until(|t| t.sent("Install mkcert via Homebrew?"));
    tty.send(b"n");
    tty.expect_exit(0);
    assert!(calls().ends_with("list chafa\ninstall chafa\nlist mkcert\n"));
    let mut tty = pty::Pty::spawn(&mut command(&f, &f.binary));
    tty.until(|t| t.sent("Install chafa via Homebrew?"));
    tty.send(&[3]);
    tty.expect_exit(130);
    assert!(calls().ends_with("list mkcert\nlist chafa\n"));
    let failed = command(&f, &f.binary)
        .arg("--install-brew-deps")
        .env("FAIL_BREW", "7")
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("brew install chafa failed (exit 7)"));
    assert!(calls().ends_with("list chafa\nlist chafa\ninstall chafa\n"));
    assert!(!calls().contains("install mkcert"));
    clean(&f);
}
