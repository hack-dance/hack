use super::*;
use crate::pty::Pty;
fn start(f: &Fixture, args: &[&str]) -> Pty {
    inventory(f);
    Pty::spawn(
        f.cmd()
            .current_dir(f.path.join("app"))
            .env("HACK_HOME", f.path.join("state"))
            .arg("init")
            .args(args),
    )
}
fn step(p: &mut Pty, wait: &str, input: &[u8]) {
    p.until(|p| p.sent(wait));
    p.bytes.clear();
    p.send(input)
}
fn inventory(f: &Fixture) {
    f.script(
        "docker",
        r#"case "$1" in info) echo daemon-id;; ps|volume) exit 0;; *) exit 90;; esac"#,
    );
}
fn project_name(p: &mut Pty) {
    step(p, "Project name (slug)", b"Example App\r");
    step(p, "example-app.hack.local", b"\r");
    step(p, "Enable OAuth-safe", b"n");
}
#[test]
fn wizard_writes_the_edited_manual_service_then_restores_the_terminal() {
    let f = project();
    let mut p = start(&f, &["--manual"]);
    project_name(&mut p);
    step(&mut p, "Service role", b"\r");
    step(&mut p, "service name", b"server\r");
    step(&mut p, "Image for", b"demo:1\r");
    step(&mut p, "Working dir", b"apps/web\r");
    step(&mut p, "Internal HTTP port", b"65536\r");
    step(&mut p, "Invalid port", b"7171\r");
    step(&mut p, "Container command", b"serve --port 7171\r");
    step(&mut p, "Add another service", b"n");
    step(&mut p, "Which service", b"\r");
    p.expect_exit(0);
    let file = json(&f.path.join("app/.hack/hack.config.json"));
    assert_eq!(file["name"], "example-app");
    assert_eq!(
        file["services"]["server"]["working_directory"],
        "/app/apps/web"
    );
    assert_eq!(file["services"]["server"]["image"], "demo:1");
    assert_eq!(file["routes"]["http"]["server"]["port"], 7171);
    assert!(!f.path.join("app/AGENTS.md").exists());
}
#[test]
fn script_selection_keeps_the_chosen_worker_without_routing_the_removed_service() {
    let f = project();
    fs::write(
        f.path.join("app/package.json"),
        r#"{"scripts":{"dev:web":"vite","dev:worker":"worker"}}"#,
    )
    .unwrap();
    let mut p = start(&f, &["--compose"]);
    project_name(&mut p);
    step(&mut p, "Auto-discover", b"y");
    step(&mut p, "2 selected", b" ");
    step(&mut p, "1 selected", b"\r");
    step(&mut p, "Service role", b"\r");
    step(&mut p, "service name", b"\r");
    step(&mut p, "Container command", b"\r");
    p.expect_exit(0);
    let text = fs::read_to_string(f.path.join("app/.hack/docker-compose.yml")).unwrap();
    let data: Value = serde_yaml_ng::from_str(&text).unwrap();
    assert_eq!(data["services"].as_object().unwrap().len(), 1);
    assert_eq!(data["services"]["worker"]["command"], "bun run dev:worker");
    assert!(data["services"]["worker"].get("labels").is_none());
}
#[test]
fn escape_and_sigint_before_the_last_answer_leave_no_files_or_fallback() {
    for external in [true, false] {
        let f = project();
        f.script("hack-cli-compat", "echo replayed > unexpected; exit 90");
        let mut p = start(&f, &["--manual"]);
        project_name(&mut p);
        p.until(|p| p.sent("Service role"));
        if external {
            // SAFETY: the foreground process is the unreaped child of this fixture.
            assert_eq!(unsafe { libc::kill(p.child.id() as i32, libc::SIGINT) }, 0);
            p.expect_exit(130);
        } else {
            p.send(b"\x1b");
            p.expect_exit(1);
        }
        assert!(!f.path.join("app/.hack").exists());
        assert!(!f.path.join("app/unexpected").exists());
        assert!(!f.path.join("state/projects.json").exists());
    }
}

#[test]
fn onboarding_passes_one_prompt_as_a_literal_argument_after_restoring_the_terminal() {
    let f = project();
    fs::write(
        f.path.join("app/package.json"),
        r#"{"name":"{{host}}","scripts":{"dev":"touch SHOULD_NOT_RUN; echo {{inventory}}"}}"#,
    )
    .unwrap();
    f.script(
        "codex",
        r#"
test "$#" -eq 1
test -t 0
stty -a | grep -q ' icanon'
echo one >> "$HOME/launches"
printf %s "$1" > "$HOME/given"
exit 23
"#,
    );
    f.script("hack-cli-compat", "touch \"$HOME/replayed\"; exit 91");
    let mut tty = Pty::spawn(
        f.cmd()
            .current_dir(f.path.join("app"))
            .args(["agent", "init"]),
    );
    step(&mut tty, "Open hack init prompt in:", b"jj\r");
    tty.expect_exit(23);
    assert_eq!(
        fs::read_to_string(f.path.join("launches")).unwrap(),
        "one\n"
    );
    let expected = f
        .cmd()
        .args(["agent", "init", "--path", "app", "--client", "print"])
        .output()
        .unwrap();
    assert!(expected.status.success());
    let given = fs::read(f.path.join("given")).unwrap();
    assert_eq!(given, expected.stdout);
    assert!(
        String::from_utf8(given)
            .unwrap()
            .contains("root ({{host}}): dev -> touch SHOULD_NOT_RUN; echo {{inventory}}")
    );
    assert!(!f.path.join("app/SHOULD_NOT_RUN").exists());
    let mut tty = Pty::spawn(
        f.cmd()
            .current_dir(f.path.join("app"))
            .args(["agent", "init"]),
    );
    step(&mut tty, "Open hack init prompt in:", b"\x1b");
    tty.expect_exit(1);
    assert!(!f.path.join("replayed").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("launches")).unwrap(),
        "one\n"
    );
}

#[test]
fn malformed_legacy_block_does_not_deliver_other_values_to_an_agent() {
    let f = project();
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
    f.script("codex", "touch \"$HOME/launched\"");
    f.script("hack-cli-compat", "touch \"$HOME/replayed\"");
    for text in [
        "DEV_HOST='missing\nOTHER=sentinel-value\n",
        "KEY=\"never closed\nDEV_HOST=sentinel-value\n",
    ] {
        fs::write(f.path.join(".hack/.env"), text).unwrap();
        let result = f
            .cmd()
            .args(["agent", "init", "--client", "codex"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        assert!(
            !String::from_utf8(result.stderr)
                .unwrap()
                .contains("sentinel-value")
        );
    }
    assert!(!f.path.join("launched").exists());
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn auto_handoff_skips_existing_project_and_does_not_retry_a_failed_client() {
    let f = project();
    f.script(
        "codex",
        r#"
test -e .hack/docker-compose.yml
echo start >> "$HOME/calls"
printf %s "$1" >> "$HOME/body"
exit 31
"#,
    );
    f.script("hack-cli-compat", "touch \"$HOME/replayed\"; exit 92");
    inventory(&f);
    let mut before = None;
    for _ in 0..2 {
        let mut tty = Pty::spawn(init(&f).args(["--compose", "--manual", "--with", "Codex"]));
        tty.expect_exit(0);
        let config = f.path.join("app/.hack/hack.config.json");
        let bytes = fs::read(&config).unwrap();
        if let Some(old) = before.take() {
            assert_eq!(bytes, old);
        } else {
            let value = br#"{"name":"preserved","dev_host":"edited.hack"}"#;
            fs::write(&config, value).unwrap();
            before = Some(value.to_vec());
        }
    }
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "start\nstart\n"
    );
    let body = fs::read_to_string(f.path.join("body")).unwrap();
    assert_eq!(body.matches("this run scaffolded").count(), 1);
    assert_eq!(body.matches("init was skipped").count(), 1);
    assert!(body.contains("(project: preserved)"));
    assert!(!f.path.join("replayed").exists());
}

fn previous_project(f: &Fixture) -> std::path::PathBuf {
    let dir = f.path.join("app/.hack");
    fs::create_dir_all(dir.join(".internal")).unwrap();
    for (name, contents) in [
        ("hack.config.json", r#"{"name":"before"}"#),
        ("docker-compose.yml", "services: {}\n"),
        ("README.md", "manual notes\n"),
        (
            "hack.env.default.yaml",
            "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues: {}\n",
        ),
        (".gitignore", "keep-me\n"),
        ("local-note", "retain\n"),
        (".internal/marker", "untouched\n"),
    ] {
        fs::write(dir.join(name), contents).unwrap();
    }
    f.script("hack-cli-compat", "echo replayed > unexpected;exit 91");
    dir
}
fn refresh_answers(p: &mut Pty) {
    step(p, "Service role", b"\r");
    step(p, "service name", b"site\r");
    step(p, "Image for", b"demo:1\r");
    step(p, "Working dir", b"\r");
    step(p, "Internal HTTP port", b"7070\r");
    step(p, "Container command", b"start\r");
    step(p, "Add another service", b"n");
    step(p, "Which service", b"\r");
}
#[test]
fn existing_compose_wizard_decline_and_cancel_do_not_write_or_transfer() {
    for (answer, expected) in [(b'\r', 0), (b'n', 0), (0x1b, 1)] {
        let f = project();
        let dir = previous_project(&f);
        let mut p = start(&f, &["--manual", "--compose"]);
        project_name(&mut p);
        step(&mut p, "Overwrite scaffold files", &[answer]);
        p.expect_exit(expected);
        assert_eq!(json(&dir.join("hack.config.json"))["name"], "before");
        assert_eq!(
            fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "keep-me\n"
        );
        assert!(!f.path.join("state/projects.json").exists());
        assert!(!f.path.join("app/unexpected").exists());
    }
}

#[test]
fn compose_refresh_updates_scaffold_and_registration_after_confirming() {
    for readonly in [false, true] {
        let f = project();
        let dir = previous_project(&f);
        let ignore = dir.join(".gitignore");
        if readonly {
            fs::set_permissions(&ignore, fs::Permissions::from_mode(0o444)).unwrap();
        }
        let mut p = start(&f, &["--manual", "--compose"]);
        project_name(&mut p);
        step(&mut p, "Overwrite scaffold files", b"y");
        refresh_answers(&mut p);
        p.expect_exit(0);
        let text = fs::read_to_string(&ignore).unwrap();
        assert!(text.starts_with("keep-me\n"));
        assert_eq!(text == "keep-me\n", readonly);
        assert_eq!(json(&dir.join("hack.config.json"))["name"], "example-app");
        let compose: Value =
            serde_yaml_ng::from_slice(&fs::read(dir.join("docker-compose.yml")).unwrap()).unwrap();
        assert_eq!(compose["services"]["site"]["image"], "demo:1");
        assert_eq!(
            fs::read_to_string(dir.join("local-note")).unwrap(),
            "retain\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join(".internal/marker")).unwrap(),
            "untouched\n"
        );
        assert!(
            fs::read_to_string(dir.join("README.md"))
                .unwrap()
                .contains("example-app.hack.local")
        );
        assert!(f.path.join("state/projects.json").is_file());
        assert!(!f.path.join("app/unexpected").exists());
    }
}

#[test]
fn confirmed_init_rechecks_all_outputs_before_writing_the_first_file() {
    for action in ["late-edit", "link", "new-native", "readonly", "directory"] {
        let f = project();
        let dir = previous_project(&f);
        let marker = f.path.join("outside");
        fs::write(&marker, "protected").unwrap();
        let path = dir.join("README.md");
        if action == "readonly" {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        }
        let mut p = start(&f, &["--manual", "--compose"]);
        project_name(&mut p);
        step(&mut p, "Overwrite scaffold files", b"y");
        p.until(|p| p.sent("Service role"));
        match action {
            "late-edit" => fs::write(&path, "new notes").unwrap(),
            "link" => {
                fs::remove_file(&path).unwrap();
                symlink(&marker, &path).unwrap();
            }
            "new-native" => fs::write(dir.join("hack.project.json"), "{}").unwrap(),
            "directory" => {
                fs::rename(&dir, f.path.join("original")).unwrap();
                fs::create_dir(&dir).unwrap();
            }
            _ => (),
        }
        refresh_answers(&mut p);
        p.expect_exit(1);
        if action == "late-edit" {
            assert_eq!(fs::read_to_string(&path).unwrap(), "new notes");
        }
        if action == "directory" {
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        } else {
            assert_eq!(json(&dir.join("hack.config.json"))["name"], "before");
            assert_eq!(
                fs::read_to_string(dir.join(".gitignore")).unwrap(),
                "keep-me\n"
            );
        }
        assert_eq!(fs::read_to_string(marker).unwrap(), "protected");
        assert!(!f.path.join("state/projects.json").exists());
        assert!(!f.path.join("app/unexpected").exists());
    }
}
