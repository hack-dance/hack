//! Exercise explicit client mutations in an empty private home. Neither the
//! real client nor an installed agent may run just because setup was selected.
mod common;
#[path = "setup/migrate.rs"]
mod migrate;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "setup/native.rs"]
mod native;
#[path = "common/pty.rs"]
mod pty;

use common::Fixture;
use pty::Pty;
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.script("tmux", "touch \"$HOME/launched\";exit 94");
    f
}

fn run(f: &Fixture, binary: &Path, args: &str) -> (i32, String, String) {
    let out = f
        .command_at(binary)
        .args(args.split_whitespace())
        .env("HACK_NO_INTERACTIVE", "1")
        .output()
        .unwrap();
    let normalize = |data| {
        String::from_utf8(data)
            .unwrap()
            .replace(f.path.to_str().unwrap(), "ROOT")
    };
    assert!(!f.path.join("launched").exists());
    (
        out.status.code().unwrap(),
        normalize(out.stdout),
        normalize(out.stderr),
    )
}

fn reference() -> PathBuf {
    let path =
        PathBuf::from(env::var_os("HACK_CLI_REFERENCE").expect("compiled TypeScript reference"));
    assert!(path.is_absolute() && path.is_file());
    path
}

#[test]
fn retired_commands_never_install_or_remove_instructions() {
    let f = fixture();
    fs::write(f.path.join("AGENTS.md"), "keep this\n").unwrap();
    for args in [
        "setup sync --install-missing --all-scopes",
        "setup claude --remove",
        "setup cursor --check",
        "setup agents --agents-md --remove",
        "mcp install --all --docs",
        "mcp install --agents-md",
        "mcp install --claude-md",
    ] {
        let (code, out, err) = run(&f, &f.binary, args);
        assert_eq!(code, 1);
        assert!(
            out.is_empty() && err.contains("retired in v5"),
            "{args}: {err}"
        );
    }
    let (code, out, err) = run(&f, &f.binary, "setup sync --json");
    assert_eq!(code, 1);
    assert!(err.is_empty());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap()["error"]["code"],
        "E_USAGE"
    );
    assert_eq!(fs::read(f.path.join("AGENTS.md")).unwrap(), b"keep this\n");
    for name in [".cursor", ".claude", ".codex", "CLAUDE.md"] {
        assert!(!f.path.join(name).exists());
    }
}

#[test]
fn tmux_round_trip_keeps_user_content_and_permissions() {
    let f = fixture();
    let config = f.path.join(".tmux.conf");
    let run = |args| run(&f, &f.binary, args);
    assert_eq!(run("setup tmux --check").0, 1);
    assert!(!f.path.join(".config").exists());
    let original = "set -g mouse on\n";
    fs::write(&config, original).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(run("setup tmux").0, 0);
    let doc = fs::read_to_string(&config).unwrap();
    assert_eq!(
        doc,
        format!(
            "{original}\n# hack session picker\nbind-key s display-popup -E -w 40% -h 60% \"hack session\"\n"
        )
    );
    assert_eq!(run("setup tmux").0, 0);
    assert_eq!(run("setup tmux --check").0, 0);
    assert_eq!(run("setup tmux --check --remove").0, 1);
    assert_eq!(fs::read_to_string(&config).unwrap(), doc);
    assert_eq!(run("setup tmux --remove").0, 0);
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let edited = doc.replace("40%", "85%");
    fs::write(&config, &edited).unwrap();
    assert_eq!(run("setup tmux --remove").0, 0);
    assert_eq!(fs::read_to_string(config).unwrap(), edited);
}

#[test]
fn tmux_rejects_links_and_missing_clients_without_side_effects() {
    let f = fixture();
    let target = f.path.join("target");
    fs::write(&target, "keep").unwrap();
    symlink(&target, f.path.join(".tmux.conf")).unwrap();
    assert_eq!(run(&f, &f.binary, "setup tmux").0, 1);
    assert_eq!(fs::read(target).unwrap(), b"keep");
    let out = f
        .cmd()
        .env("PATH", f.path.join(".hack"))
        .args(["setup", "tmux", "--check"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("tmux not found in PATH")
    );
}

#[test]
fn tmux_prompt_restores_terminal_and_rechecks_after_confirmation() {
    let f = fixture();
    let start = || Pty::spawn(f.cmd().args(["setup", "tmux"]));
    let mut p = start();
    p.until(|t| t.sent("Where should we create one?"));
    p.send(b"\r");
    p.until(|t| t.sent("recommended tmux binding"));
    p.send(b"\x03");
    p.expect_exit(1);
    assert!(!f.path.join(".config").exists());
    let config = f.path.join(".tmux.conf");
    fs::write(&config, "before").unwrap();
    let mut p = start();
    p.until(|t| t.sent("recommended tmux binding"));
    fs::write(&config, "changed while waiting\n").unwrap();
    p.send(b"\r");
    p.expect_exit(1);
    assert_eq!(fs::read(&config).unwrap(), b"changed while waiting\n");
    let mut p = start();
    p.until(|t| t.sent("recommended tmux binding"));
    p.send(b"j\r");
    p.expect_exit(0);
    assert!(
        fs::read_to_string(config)
            .unwrap()
            .contains("bind-key S display-popup")
    );
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn tmux_and_retirement_match_the_existing_cli() {
    let compare = |reference: Option<PathBuf>| {
        let f = fixture();
        let binary = reference.as_deref().unwrap_or(&f.binary);
        let config = f.path.join(".config/tmux/tmux.conf");
        [
            "setup tmux --check",
            "setup tmux",
            "setup tmux --check",
            "setup tmux",
            "setup tmux --remove",
            "setup tmux --remove",
            "setup tmux --check --remove",
            "setup cursor",
            "setup agents --check",
            "setup claude --remove",
            "setup sync --json",
            "mcp install --docs",
        ]
        .map(|args| (run(&f, binary, args), fs::read(&config).ok()))
    };
    let expected = compare(Some(reference()));
    assert_eq!(compare(None), expected);
}

const CLI: &str = ".codex/skills/hack-cli/SKILL.md";
const INIT: &str = ".codex/skills/hack-init/SKILL.md";

#[test]
fn setup_resolves_scope_without_installing_other_instructions() {
    let f = fixture();
    let project = f.path.join("project");
    let work = project.join("deep/sub");
    fs::create_dir_all(&work).unwrap();
    fs::write(project.join("package.json"), "{}").unwrap();
    let run = |args| run(&f, &f.binary, args);
    assert_eq!(run("setup codex --path project/deep/sub --check").0, 1);
    assert!(!project.join(".codex").exists());
    assert_eq!(run("setup codex --path project/deep/sub").0, 0);
    assert_eq!(run("setup codex --path project --check").0, 0);
    assert_eq!(
        fs::read_to_string(project.join(CLI)).unwrap(),
        include_str!("../../../.codex/skills/hack-cli/SKILL.md")
    );
    assert_eq!(
        fs::read_to_string(project.join(INIT)).unwrap(),
        include_str!("../../../.codex/skills/hack-init/SKILL.md")
    );
    assert!(!work.join(".codex").exists() && !f.path.join(CLI).exists());
    assert_eq!(run("setup codex --global --path project/deep").0, 0);
    assert_eq!(run("setup codex --global --remove").0, 0);
    assert!(!f.path.join(CLI).exists() && project.join(CLI).exists());
    assert!(!project.join("AGENTS.md").exists());
    assert!(!project.join(".codex/config.toml").exists());
    fs::create_dir(work.join(".hack")).unwrap();
    fs::write(work.join(".hack/hack.project.json"), "{}").unwrap();
    assert_eq!(run("setup codex --path project/deep/sub").0, 0);
    assert!(work.join(INIT).is_file());
    fs::write(work.join(".hack/hack.config.json"), "{}").unwrap();
    assert_eq!(run("setup codex --path project/deep/sub --remove").0, 1);
    assert!(work.join(INIT).is_file());
}

#[test]
fn installation_and_removal_respect_local_edits_siblings_and_links() {
    let f = fixture();
    let run = |args| run(&f, &f.binary, args);
    let cli = f.path.join(CLI);
    let init = f.path.join(INIT);
    assert_eq!(run("setup codex").0, 0);
    let neighbor = cli.with_file_name("local.md");
    fs::write(&neighbor, "keep").unwrap();
    fs::write(&init, "name: hack-init\nkeep local notes").unwrap();
    for args in ["setup codex", "setup codex --remove"] {
        let (rc, _, err) = run(args);
        assert_eq!(rc, 0);
        assert!(err.contains("Preserved") && err.contains(INIT));
        assert_eq!(
            fs::read_to_string(&init).unwrap(),
            "name: hack-init\nkeep local notes"
        );
    }
    assert!(!cli.exists());
    assert_eq!(fs::read(&neighbor).unwrap(), b"keep");
    symlink(&init, &cli).unwrap();
    for args in ["setup codex", "setup codex --remove"] {
        let (rc, _, err) = run(args);
        assert_eq!(rc, 0);
        assert!(err.contains("Preserved") && err.contains(CLI));
        assert!(cli.is_symlink());
        assert_eq!(
            fs::read_to_string(&init).unwrap(),
            "name: hack-init\nkeep local notes"
        );
    }
    let external = f.path.join("do-not-write");
    fs::create_dir(&external).unwrap();
    fs::create_dir(f.path.join("project")).unwrap();
    symlink(&external, f.path.join("project/.codex")).unwrap();
    assert_eq!(run("setup codex --path project").0, 1);
    assert_eq!(fs::read_dir(external).unwrap().count(), 0);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn codex_setup_matches_both_skill_files_and_preservation_outcomes() {
    let compare = |reference: Option<PathBuf>| {
        let f = fixture();
        let binary = reference.as_deref().unwrap_or(&f.binary);
        let root = f.path.join("work");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("package.json"), "{}").unwrap();
        let mut results = Vec::new();
        for (step, args) in [
            "--check",
            "",
            "--check",
            "",
            "--remove",
            "--remove",
            "",
            "--check",
            "",
            "--remove",
            "--check --remove",
        ]
        .into_iter()
        .enumerate()
        {
            if step == 7 {
                fs::write(root.join(CLI), "name: hack-cli\nedited").unwrap();
            }
            let output = run(&f, binary, &format!("setup codex --path work {args}"));
            let files = [CLI, INIT].map(|name| fs::read(root.join(name)).ok());
            results.push((output, files));
        }
        results
    };
    let expected = compare(Some(reference()));
    let actual = compare(None);
    for (step, ((want, before), (got, after))) in expected.iter().zip(&actual).enumerate() {
        assert_eq!(want, got, "step {step}");
        assert!(before == after, "unexpected skill files at step {step}");
    }
}

const CLIENTS: [&str; 3] = [".cursor/mcp.json", ".mcp.json", ".codex/config.toml"];

#[test]
fn mcp_setup_uses_the_repo_while_direct_install_uses_the_exact_path() {
    let f = fixture();
    let repo = f.path.join("repo");
    let nested = repo.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(repo.join("package.json"), "{}").unwrap();
    let run = |args| run(&f, &f.binary, args);
    assert_eq!(run("setup mcp --path repo/nested --all --check").0, 1);
    assert_eq!(run("mcp print --path repo/nested --all").0, 0);
    assert!(!nested.join(".cursor").exists() && !repo.join(".cursor").exists());
    assert_eq!(run("setup mcp --path repo/nested --all").0, 0);
    assert_eq!(run("setup mcp --path repo/nested --all --check").0, 0);
    assert!(
        CLIENTS
            .iter()
            .all(|client| repo.join(client).is_file() && !nested.join(client).exists())
    );
    assert_eq!(run("mcp install --path repo/nested --claude").0, 0);
    assert!(nested.join(".mcp.json").is_file() && !nested.join(".cursor").exists());
    assert_eq!(run("setup mcp --path repo/nested --all --remove").0, 0);
    assert_eq!(run("setup mcp --path repo/nested --all --check").0, 1);
    assert!(
        fs::read_to_string(nested.join(".mcp.json"))
            .unwrap()
            .contains("hack")
    );
}

#[test]
fn mcp_selection_is_required_and_cancel_restores_the_terminal_before_any_write() {
    let f = fixture();
    let start = || Pty::spawn(f.cmd().args(["mcp", "install"]));
    let mut p = start();
    p.until(|t| t.sent("Select MCP clients"));
    p.send(b"\r");
    p.until(|t| t.sent("Select at least one client"));
    p.send(b"\x03");
    p.expect_exit(1);
    assert!(CLIENTS.iter().all(|client| !f.path.join(client).exists()));
    let mut p = start();
    p.until(|t| t.sent("Select MCP clients"));
    p.send(b"j j \r");
    p.expect_exit(0);
    assert!(!f.path.join(".cursor").exists());
    assert!(f.path.join(".mcp.json").is_file() && f.path.join(".codex/config.toml").is_file());
}

#[test]
fn invalid_or_linked_client_data_is_unchanged_and_not_printed() {
    let f = fixture();
    let path = f.path.join(".mcp.json");
    for bytes in [
        r#"{"mcpServers":7,"other":"private-value"}"#,
        r#"{"same":"private-value","same":2}"#,
        r#"{"mcpServers":{"hack":"private-value"}}"#,
    ] {
        fs::write(&path, bytes).unwrap();
        let (rc, out, err) = run(&f, &f.binary, "mcp install --all");
        assert_eq!(rc, 1);
        assert!(!out.contains("private-value") && !err.contains("private-value"));
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
    assert_eq!(
        run(&f, &f.binary, "setup mcp --cursor --codex --check").0,
        0
    );
    let victim = f.path.join("keep");
    fs::rename(&path, &victim).unwrap();
    symlink(&victim, &path).unwrap();
    assert_eq!(run(&f, &f.binary, "setup mcp --claude --remove").0, 1);
    assert!(path.is_symlink());
    assert_eq!(
        fs::read_to_string(victim).unwrap(),
        r#"{"mcpServers":{"hack":"private-value"}}"#
    );
}

#[test]
fn codex_mcp_changes_preserve_custom_commands_limits_and_unrelated_tables() {
    let f = fixture();
    fs::create_dir(f.path.join(".codex")).unwrap();
    let path = f.path.join(".codex/config.toml");
    let start = "# mine\r\n[other]\r\nx = 1\r\n\r\n";
    let end = "# keep this too\r\n[last]\r\ny = true\r\n";
    let run = |args| run(&f, &f.binary, args);
    let entry = "[mcp_servers.'hack'] # client\r\ncommand = 'custom'\r\n";
    fs::write(
        &path,
        format!("{start}{entry}[mcp_servers.hack.env]\r\nFOO = 'bar'\r\n{end}"),
    )
    .unwrap();
    assert_eq!(run("mcp install --codex").0, 0);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        format!(
            "{start}{entry}tool_timeout_sec = 660\r\n[mcp_servers.hack.env]\r\nFOO = 'bar'\r\n{end}"
        )
    );
    let custom = text.replace("660", "29");
    fs::write(&path, &custom).unwrap();
    assert_eq!(run("mcp install --codex").0, 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), custom);
    assert_eq!(run("setup mcp --codex --remove").0, 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), format!("{start}{end}"));
    let dotted = "mcp_servers.hack.command = 'custom'\n";
    fs::write(&path, dotted).unwrap();
    assert!(run("mcp install --codex").1.contains("manually"));
    assert_eq!(run("setup mcp --codex --remove").0, 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), dotted);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn mcp_preview_and_config_round_trip_match_the_typescript_cli() {
    let compare = |reference: Option<PathBuf>| {
        let f = fixture();
        let binary = reference.as_deref().unwrap_or(&f.binary);
        fs::write(
            f.path.join(".mcp.json"),
            r#"{"unrelated":[{"keep":true}],"mcpServers":{"second":{"command":"custom"}}}"#,
        )
        .unwrap();
        let mut results = vec![];
        for args in [
            "setup mcp",
            "mcp install",
            "mcp print",
            "mcp print --scope wrong --codex",
            "mcp print --cli other --cursor",
            "mcp print --bundle some --claude",
            "setup mcp --all --check",
            "mcp print --all",
            "mcp install --all",
            "setup mcp --all",
            "setup mcp --all --check",
            "setup mcp --all --remove",
            "setup mcp --all --remove",
            "mcp install --scope user --all",
            "setup mcp --global --all --check",
            "setup mcp --global --all --remove",
        ] {
            let output = run(&f, binary, args);
            let files = [CLIENTS[0], CLIENTS[1], CLIENTS[2], ".claude.json"]
                .map(|name| fs::read(f.path.join(name)).ok());
            results.push((args, output, files));
        }
        results
    };
    let expected = compare(Some(reference()));
    let actual = compare(None);
    for ((args, want, before), (_, got, after)) in expected.iter().zip(&actual) {
        assert_eq!(want, got, "{args}");
        assert_eq!(before, after, "{args}");
    }
}

#[path = "setup/bundle.rs"]
mod bundle;

#[test]
fn nested_setup_accepts_both_git_boundary_shapes_without_package_json() {
    let f = fixture();
    for name in ["primary", "linked"] {
        let dir = f.path.join(name);
        fs::create_dir_all(dir.join("sub/source")).unwrap();
        if name == "primary" {
            fs::create_dir(dir.join(".git")).unwrap();
        } else {
            fs::write(
                dir.join(".git"),
                "gitdir: ../primary/.git/worktrees/linked\n",
            )
            .unwrap();
        }
        for command in ["setup codex", "setup mcp --cursor"] {
            let (exit, _, err) = run(
                &f,
                &f.binary,
                &format!("{command} --path {name}/sub/source"),
            );
            assert_eq!(exit, 0, "{err}");
        }
        assert!(dir.join(CLI).is_file() && dir.join(".cursor/mcp.json").is_file());
        assert!(
            !dir.join("sub/source/.codex").exists() && !dir.join("sub/source/.cursor").exists()
        );
    }
}
