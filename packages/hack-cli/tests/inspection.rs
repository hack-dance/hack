mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

const COMPOSE: &str = "name: base\nservices:\n  web: {image: one}\n  api.v2: {}\n  other: {}\n";
const GENERATION: &str = "cfg-v0:3b8d3da86da3c87b395e3b84dca4c955";
const CANARY: &str = "omitted-inspection-marker";

fn project() -> Fixture {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), COMPOSE).unwrap();
    for name in ["docker", "hack-native", "hackd", "bun"] {
        f.script(name, "touch \"$HOME/engine\"; exit 90");
    }
    f
}

fn git(root: &Path, args: &[&str]) {
    let result = Command::new("git")
        .env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=git@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

fn read(cmd: &mut Command, success: bool) -> Value {
    let out = cmd.arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(i32::from(!success)), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(CANARY));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn request(f: &Fixture, args: &[&str], success: bool) -> Value {
    let value = read(f.cmd().arg("project").args(args), success);
    assert!(!f.path.join("engine").exists());
    value
}

fn row(root: &Path) -> Value {
    json!({"id":"registered","repoRoot":root,"projectDir":root.join(".hack"),
        "projectDirName":".hack","name":" My_App ","createdAt":"2026-01-01T00:00:00Z"})
}

#[test]
fn owner_refuses_authored_files_before_opening_a_runtime() {
    let f = project();
    fs::write(
        f.path.join(".hack/hack.project.json"),
        r#"{"schema_version":1}"#,
    )
    .unwrap();
    assert_eq!(
        request(&f, &["owner", "show"], false)["error"]["code"],
        "E_NATIVE_PROJECT_CONFLICT"
    );
    fs::remove_file(f.path.join(".hack/docker-compose.yml")).unwrap();
    fs::remove_file(f.path.join(".hack/hack.config.json")).unwrap();
    assert_eq!(
        request(&f, &["owner", "show"], false)["error"]["code"],
        "E_NATIVE_PROJECT_UNSUPPORTED"
    );
}

#[test]
fn owner_is_a_bare_projection_and_never_inherits_a_local_override() {
    let f = project();
    let config = f.path.join(".hack/hack.config.json");
    fs::write(
        &config,
        json!({"name":" Team / demo ","ownership":{"mode":"local","owner_id":CANARY}}).to_string(),
    )
    .unwrap();
    let owner = request(&f, &["owner", "show"], true);
    assert_eq!(
        owner,
        json!({"project_root":f.path,"project_slug":"team-demo","ownership":{
            "mode":"local","owner_type":"user","owner_id":null,"managed_by":"local"
        }})
    );
    fs::write(
        &config,
        r#"{"ownership":{"mode":"shared","owner_type":"team","owner_id":"  a-team "}}"#,
    )
    .unwrap();
    let owner = request(&f, &["owner", "show"], true);
    assert_eq!(owner["project_slug"], Value::Null);
    assert_eq!(
        owner["ownership"],
        json!({"mode":"shared","owner_type":"team","owner_id":"a-team","managed_by":"broker"})
    );
    let out = f.cmd().args(["project", "owner", "show"]).output().unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "\nProject root    {}\nProject slug    \nOwnership mode  shared\nOwner type      team\nOwner id        a-team\nManaged by      broker\n",
            f.path.display()
        )
    );
}

#[test]
fn shared_flags_are_validated_before_task_id_target_and_git() {
    let f = project();
    f.script("git", "touch \"$HOME/queried\"; exit 99");
    fs::create_dir(f.path.join(".git")).unwrap();
    let invalid = format!("x={CANARY}");
    for flag in ["--env", "--project"] {
        let v = request(&f, &["task", "inspect", &invalid, flag, &invalid], false);
        assert_eq!(v["error"]["code"], "E_USAGE");
        assert!(v["error"].get("detail").is_none());
        let out = f
            .cmd()
            .args(["project", "target", flag, &invalid])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.starts_with(b"hack project target "));
        assert!(out.stderr.starts_with(b"ERROR: Invalid --"));
        for bytes in [out.stdout, out.stderr] {
            assert!(!String::from_utf8(bytes).unwrap().contains(CANARY))
        }
    }
    let v = request(
        &f,
        &["task", "inspect", &invalid, "--branch", &invalid],
        false,
    );
    assert_eq!(v["error"]["detail"]["reason"], "invalid_task_id");
    for flag in ["--branch", "--service", "--expect-generation"] {
        let v = request(&f, &["target", flag, &invalid], false);
        assert_eq!(v["error"]["detail"]["reason"], "invalid_selector");
    }
    assert!(!f.path.join("queried").exists());
}

#[test]
fn exact_registration_is_unique_and_selected_from_the_activated_home() {
    let f = project();
    let caller = f.path.join(".hack/projects.json");
    let active = f.path.join("active");
    fs::create_dir(&active).unwrap();
    let registry = active.join("projects.json");
    let original = row(&f.path);
    let nested = f.path.join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(
        &caller,
        json!({"version":1,"projects":[row(&nested)]}).to_string(),
    )
    .unwrap();
    fs::write(
        &registry,
        json!({"version":1,"projects":[original]}).to_string(),
    )
    .unwrap();
    let args = ["project", "target", "--project", "my-app"];
    let select = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &active)
            .env("HACK_CANDIDATE_NATIVE_HOME", active.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env(
                "HACK_GLOBAL_CONFIG_PATH",
                f.path.join(".hack/hack.config.json"),
            )
            .args(args);
        cmd
    };
    let v = read(&mut select(), true);
    assert_eq!(
        v["data"]["project"]["registration"],
        json!({"id":"registered","name":"my_app","match":"root"})
    );
    let v = read(f.cmd().args(args), false);
    assert_eq!(v["error"]["detail"]["reason"], "no_project_context");
    for field in ["id", "name"] {
        let mut conflict = row(&nested);
        conflict[field] = json!("other");
        fs::write(
            &registry,
            json!({"version":1,"projects":[original,conflict]}).to_string(),
        )
        .unwrap();
        let v = read(&mut select(), false);
        assert_eq!(v["error"]["detail"]["reason"], "ambiguous_project");
    }
    assert!(!f.path.join("engine").exists());
}

#[test]
fn generation_fingerprints_presence_bytes_and_order_but_excludes_source() {
    let f = project();
    let args = [
        "target",
        "--branch",
        "Foo_Bar/api.2",
        "--service",
        "api.v2",
        "--env",
        "default",
        "--expect-generation",
        GENERATION,
    ];
    let result = request(&f, &args, true);
    let v = &result["data"];
    assert_eq!(
        v["instance"],
        json!({"source":"explicit","branch":"foo-bar-api2","compose_project":"base--foo-bar-api2"})
    );
    assert_eq!(v["authority"], "none");
    assert_eq!(
        v["runtime"],
        json!({"observed":false,"reason":"not_probed"})
    );
    assert_eq!(v["generation"]["id"], GENERATION);
    assert_eq!(v["services"], json!(["api.v2", "other", "web"]));
    assert_eq!(v["env"], json!({"overlay":null,"source":"base"}));
    fs::write(f.path.join("source"), "unrelated").unwrap();
    request(&f, &args, true);
    fs::write(f.path.join(".hack/hack.toml"), "").unwrap();
    let error = request(&f, &args, false);
    let detail = &error["error"]["detail"];
    assert_eq!(detail["reason"], "stale_generation");
    assert_ne!(detail["observed_generation"], GENERATION);
    assert_eq!(
        detail["observed_generation"],
        request(&f, &["target"], true)["data"]["generation"]["id"]
    );
    let missing = request(&f, &["target", "--service", CANARY], false);
    assert_eq!(missing["error"]["detail"]["reason"], "service_not_found");
}

#[test]
fn target_checks_the_nearest_native_boundary_and_enclosing_worktree() {
    let f = project();
    let repo = f.path.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "topic/Api", "../linked"],
    );
    git(&repo, &["worktree", "add", "-q", "--detach", "../detached"]);
    for name in ["repo", "linked", "detached"] {
        let root = f.path.join(name).join("apps/api");
        let dir = root.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("docker-compose.yml"), COMPOSE).unwrap();
        let select = || {
            let mut cmd = f.cmd();
            cmd.current_dir(&root).args(["project", "target"]);
            cmd
        };
        if name == "detached" {
            let v = read(&mut select(), false);
            assert_eq!(v["error"]["detail"]["reason"], "detached_checkout");
            let v = read(select().args(["--branch", "chosen"]), true);
            assert_eq!(v["data"]["instance"]["compose_project"], "base--chosen");
        } else {
            let v = read(&mut select(), true);
            let expected = if name == "repo" {
                "base"
            } else {
                "base--topic-api"
            };
            assert_eq!(v["data"]["instance"]["compose_project"], expected);
            assert_eq!(v["data"]["checkout"]["root"], json!(root));
        }
        fs::write(
            dir.join("hack.config.json"),
            r#"{"worktree":{"auto_branch":false}}"#,
        )
        .unwrap();
        let v = read(&mut select(), true);
        assert_eq!(v["data"]["instance"]["compose_project"], "base");
        fs::write(dir.join("hack.project.json"), "{}").unwrap();
        let v = read(&mut select(), false);
        assert_eq!(v["error"]["detail"]["reason"], "project_inputs_unsupported");
    }
}

fn recipe() -> Value {
    json!({"id":"check","summary":"Verify the project",
    "runner":{"kind":"compose_service","service":"web","definition_sha256":"92c35803e08cb14b6dfe63bb4c4e0d2d0437d855a91546ac3b71faecb451984e"},
    "argv":["check"],"workdir":null,"env":{"overlay":null,"keys":[]},
    "requires":["checkout_read"],"effects":["reads_checkout","creates_ephemeral_container"],
    "prerequisites":[],"checks":["Pass"],"cleanup":["Clean"],
    "provenance":{"source":"repository_script","review":"verified","inputs":[{
        "path":"package.json","pointer":"/scripts/test~1single",
        "sha256":"1ed6c3f0de29e0e63daf82d42d731662c11c2726b769b8c5159326f5108489c0"
    }]}})
}

fn catalog(f: &Fixture, entries: &[Value]) {
    fs::write(
        f.path.join(".hack/tasks.json"),
        json!({"schema":"hack.tasks.v0","tasks":entries}).to_string(),
    )
    .unwrap();
}

#[test]
fn tracked_pointers_and_service_pins_identify_a_recipe_without_executing_it() {
    let f = project();
    f.script("check", "touch \"$HOME/engine\"");
    git(&f.path, &["init", "-q"]);
    let path = f.path.join("package.json");
    fs::write(&path, r#"{"scripts":{"test/single":"test:pass"}}"#).unwrap();
    catalog(&f, &[recipe()]);
    let args = ["task", "inspect", "check"];
    let v = request(&f, &args, false);
    assert_eq!(v["error"]["detail"]["reason"], "input_path_invalid");
    git(&f.path, &["add", "--", "package.json"]);
    let v = read(
        f.cmd()
            .env("GIT_INDEX_FILE", f.path.join("wrong"))
            .args(["project", "task", "list"]),
        true,
    );
    assert_eq!(v["data"]["tasks"][0]["status"], "reviewed");
    assert_eq!(v["data"]["authority"], "none");
    assert_eq!(v["data"]["execution"], "unavailable");
    let v = request(&f, &args, true);
    assert_eq!(v["data"]["task"], recipe());
    fs::write(&path, r#"{"scripts":{"test/single":"changed"}}"#).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        COMPOSE.replace("one", "two"),
    )
    .unwrap();
    let v = request(&f, &args, false);
    let detail = &v["error"]["detail"];
    assert_eq!(detail["reason"], "stale_recipe");
    assert_eq!(
        detail["stale"]["inputs"],
        json!([{"index":0,"observed_sha256":"9abf9994927acc503ec87e4433239aee75bb937357616bf8cca0290a1f3aa60a"}])
    );
    assert_eq!(
        detail["stale"]["definition_sha256"].as_str().unwrap().len(),
        64
    );
    fs::remove_file(&path).unwrap();
    symlink("hack", &path).unwrap();
    let v = request(&f, &args, false);
    assert_eq!(v["error"]["detail"]["reason"], "input_path_invalid");
}

#[test]
fn catalog_refusals_never_emit_untrusted_arguments_or_unrecognized_capabilities() {
    let f = project();
    let mut unknown = recipe();
    unknown["argv"] = json!(["check", CANARY]);
    unknown["requires"] = json!(["checkout_read", "docker_socket", CANARY]);
    let mut invalid = unknown.clone();
    invalid["id"] = json!("untrusted");
    invalid["provenance"]["source"] = json!("suggested");
    let mut inline = unknown.clone();
    inline["id"] = json!("inline");
    inline["argv"] = json!(["check", "/bin/Python3.12", "-c", CANARY]);
    let mut duplicate = unknown.clone();
    duplicate["id"] = json!("duplicate");
    catalog(
        &f,
        &[
            unknown,
            invalid,
            inline,
            duplicate.clone(),
            duplicate,
            json!({"id":"bad=value"}),
        ],
    );
    let listing = request(&f, &["task", "list"], true);
    let tasks = listing["data"]["tasks"].as_array().unwrap();
    assert_eq!(
        tasks
            .iter()
            .map(|entry| entry["refusal"]["reason"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "missing_capability",
            "untrusted_provenance",
            "inline_command",
            "ambiguous_task",
            "ambiguous_task",
            "recipe_invalid"
        ]
    );
    assert_eq!(tasks[0]["refusal"]["unknown_capabilities"], 1);
    assert_eq!(
        tasks[0]["refusal"]["missing_capabilities"],
        json!(["docker_socket"])
    );
    for entry in &tasks[..4] {
        let id = entry["id"].as_str().unwrap();
        let v = request(&f, &["task", "inspect", id], false);
        assert_eq!(v["error"]["detail"], entry["refusal"]);
    }
    let out = f.cmd().args(["project", "task", "list"]).output().unwrap();
    assert!(out.status.success());
    assert!(!String::from_utf8(out.stdout).unwrap().contains(CANARY));
    let path = f.path.join(".hack/tasks.json");
    fs::write(&path, vec![b' '; 256 * 1024 + 1]).unwrap();
    assert_eq!(
        request(&f, &["task", "list"], false)["error"]["detail"]["reason"],
        "catalog_too_large"
    );
    fs::remove_file(&path).unwrap();
    symlink("../hack", &path).unwrap();
    assert_eq!(
        request(&f, &["task", "list"], false)["error"]["detail"]["reason"],
        "catalog_invalid"
    );
}

#[test]
fn unknown_option_grammars_defer_without_publishing_partial_entries() {
    let f = project();
    f.script("hack-cli-compat", "echo called; exit 78");
    let mut complex = recipe();
    complex["id"] = json!("other");
    complex["argv"] = json!(["python", "-m", "timeit", CANARY]);
    catalog(&f, &[recipe(), complex]);
    let out = f
        .cmd()
        .args(["project", "task", "list", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(78));
    assert_eq!(out.stdout, b"called\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn config_and_catalog_changes_during_git_reads_refuse_the_whole_result() {
    let f = project();
    git(&f.path, &["init", "-q"]);
    fs::write(
        f.path.join("package.json"),
        r#"{"scripts":{"test/single":"test:pass"}}"#,
    )
    .unwrap();
    git(&f.path, &["add", "--", "package.json"]);
    catalog(&f, &[recipe()]);
    f.script("hack-cli-compat", "touch \"$HOME/replay\"; exit 78");
    // Synchronize with the actual read, without sleeps or polling.
    f.script(
        "git",
        r#"
case "$*" in
  *ls-files*)
    if test -f "$HOME/during-catalog";then
      printf '\n' >> "$HOME/.hack/tasks.json"
    else
      printf '\n' >> "$HOME/.hack/hack.config.json"
    fi ;;
esac
exec /usr/bin/git "$@"
"#,
    );
    let args = ["task", "list"];
    let v = request(&f, &args, false);
    assert_eq!(
        v["error"]["detail"]["reason"],
        "generation_changed_during_read"
    );
    fs::write(f.path.join("during-catalog"), "").unwrap();
    let v = request(&f, &args, false);
    assert_eq!(
        v["error"]["detail"]["reason"],
        "catalog_changed_during_read"
    );
    assert!(!f.path.join("replay").exists());
}

#[test]
fn scalar_spellings_with_ambiguous_digests_cannot_approve_a_recipe() {
    let f = project();
    f.script("hack-cli-compat", "exit 78");
    let path = f.path.join(".hack/docker-compose.yml");
    for literal in ["001", "0b10", "1e999"] {
        fs::write(&path, format!("services:\n  web: {{x: {literal}}}\n")).unwrap();
        let out = f
            .cmd()
            .args(["project", "task", "list", "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(78));
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        fs::write(&path, format!("services:\n  web: {{x: '{literal}'}}\n")).unwrap();
        let v = request(&f, &["task", "list"], true);
        assert_eq!(v["data"]["tasks"], json!([]));
    }
}

#[test]
fn catalog_and_target_bound_each_input_before_git_discovery() {
    let f = project();
    f.script("git", "touch \"$HOME/queried\"; exit 99");
    fs::create_dir(f.path.join(".git")).unwrap();
    let path = f.path.join(".hack/hack.config.json");
    fs::write(&path, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    let v = request(&f, &["target"], false);
    assert_eq!(v["error"]["detail"]["reason"], "generation_input_too_large");
    assert!(!f.path.join("queried").exists());
}

#[test]
fn automatic_target_detached_during_task_inspection_cannot_publish_a_recipe() {
    let f = project();
    git(&f.path, &["init", "-q", "-b", "main"]);
    fs::write(
        f.path.join("package.json"),
        r#"{"scripts":{"test/single":"test:pass"}}"#,
    )
    .unwrap();
    catalog(&f, &[recipe()]);
    git(&f.path, &["add", "--", "package.json", ".hack"]);
    git(&f.path, &["commit", "-qm", "fixture"]);
    git(&f.path, &["worktree", "add", "-q", "-b", "topic", "linked"]);
    f.script("hack-cli-compat", "touch \"$HOME/replay\"; exit 78");
    // Change HEAD between selecting the target and finishing the tracked
    // input checks. The configuration and the catalog stay byte-identical.
    f.script(
        "git",
        r#"
case "$*" in
  *ls-files*)
    /usr/bin/git -C "$HOME/linked" update-ref --no-deref HEAD HEAD ;;
esac
exec /usr/bin/git "$@"
"#,
    );
    let inspect = || {
        let mut cmd = f.cmd();
        cmd.current_dir(f.path.join("linked"))
            .args(["project", "task", "inspect", "check"]);
        cmd
    };
    let v = read(&mut inspect(), false);
    assert_eq!(
        v["error"]["detail"]["reason"],
        "generation_changed_during_read"
    );
    let v = read(inspect().args(["--branch", "explicit"]), true);
    assert_eq!(
        v["data"]["target"]["instance"]["compose_project"],
        "base--explicit"
    );
    assert!(!f.path.join("replay").exists());
}

#[test]
fn replacing_the_enclosing_git_marker_during_selection_defers_the_entire_read() {
    let f = project();
    git(&f.path, &["init", "-q", "-b", "main"]);
    git(&f.path, &["add", "--", ".hack"]);
    git(&f.path, &["commit", "-qm", "fixture"]);
    git(&f.path, &["worktree", "add", "-q", "-b", "topic", "linked"]);
    f.script("hack-cli-compat", "echo compatibility; exit 78");
    f.script(
        "git",
        r#"
case "$*" in
  *--show-current*)
    /usr/bin/git "$@"
    mv "$HOME/linked/.git" "$HOME/old"
    cp "$HOME/old" "$HOME/linked/.git"
    exit 0 ;;
esac
exec /usr/bin/git "$@"
"#,
    );
    let out = f
        .cmd()
        .current_dir(f.path.join("linked"))
        .args(["project", "target", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(78));
    assert_eq!(out.stdout, b"compatibility\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn inline_flags_are_case_insensitive_and_never_disclose_arguments() {
    let f = project();
    git(&f.path, &["init", "-q"]);
    fs::write(
        f.path.join("package.json"),
        r#"{"scripts":{"test/single":"test:pass"}}"#,
    )
    .unwrap();
    git(&f.path, &["add", "--", "package.json"]);
    for argv in [
        json!(["cmd", "/C", CANARY]),
        json!(["cmd.exe", "/K", CANARY]),
        json!(["wrapper", "cMd.ExE", "/C", CANARY]),
        json!(["perl", "-e", CANARY]),
        json!(["php", "-b", CANARY]),
        json!(["python", "-C", CANARY]),
    ] {
        let mut task = recipe();
        task["argv"] = argv;
        catalog(&f, &[task]);
        let list = request(&f, &["task", "list"], true);
        let refusal = &list["data"]["tasks"][0]["refusal"];
        assert_eq!(refusal["reason"], "inline_command");
        let inspect = request(&f, &["task", "inspect", "check"], false);
        assert_eq!(inspect["error"]["detail"], *refusal);
    }
}

#[test]
fn native_preflight_reports_consent_separately_from_a_skipped_runtime_review() {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: demo\nservices:\n  app: {image: scratch}\n",
    )
    .unwrap();
    f.script("docker", "touch \"$HOME/contact\"; exit 1");
    for grant in [false, true] {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_NATIVE_SHARED_SOURCE", if grant { "1" } else { "0" })
            .args([
                "doctor",
                "--native-preflight",
                "--profile",
                "worker",
                "--path",
                "later/app",
                "--json",
            ])
            .output()
            .unwrap();
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.success(), grant);
        assert_eq!(body["ok"], true);
        let data = &body["data"];
        assert_eq!(data["report_version"], 2);
        assert_eq!(data["ready"], false);
        assert_eq!(data["runtime_review"]["status"], "skipped");
        assert_eq!(data["blockers"], json!([]));
        assert_eq!(
            data["consent_needed"].as_array().unwrap().len(),
            usize::from(!grant)
        );
        assert!(!f.path.join("later").exists());
        assert!(!f.path.join("contact").exists());
    }
}

#[test]
fn doctor_checks_an_unselected_local_layer_without_printing_its_contents() {
    let f = Fixture::new();
    f.script("docker", "echo fixture");
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services:\n  web:\n    image: web:1\n",
    )
    .unwrap();
    let file = f.path.join(".hack/hack.env.preview.local.yaml");
    let layer = "version: 1\nsecretsprovider: project_key\nenvironment: preview\nvalues:\n  global:\n    ITEM:\n      secure: SYNTHETIC_CANARY\n";
    fs::write(&file, layer).unwrap();
    let output = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env(
            "DOCKER_HOST",
            format!("unix://{}/no-engine.sock", f.path.display()),
        )
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("SYNTHETIC_CANARY"));
    }
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    let check = doc["data"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "secret integrity")
        .unwrap();
    assert_eq!(check["status"], "error");
    assert!(
        check["detail"]
            .as_str()
            .unwrap()
            .contains("hack.env.preview.local.yaml holds 1 secret"),
        "{check}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), layer);
    assert!(!f.path.join(".hack.secret.key").exists());
}

#[test]
fn doctor_rejects_incompatible_modes_and_native_inputs_before_other_checks() {
    let f = Fixture::new();
    f.script("docker", "touch \"$HOME/contact\"; exit 1");
    fs::write(f.path.join(".hack/hack.project.json"), "{}").unwrap();
    for (args, part) in [
        (
            &["--machine", "--native-preflight"][..],
            "--machine accepts",
        ),
        (
            &["--native-preflight", "--fix"],
            "--native-preflight accepts",
        ),
        (&["--profile", "worker"], "--profile applies"),
        (&["--native-preflight"], "native project inputs"),
    ] {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["doctor", "--json"])
            .args(args)
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(doc["error"]["code"], "E_USAGE");
        assert!(doc["error"]["message"].as_str().unwrap().contains(part));
        assert!(!f.path.join("contact").exists());
    }
}

#[test]
fn native_preflight_warns_for_each_missing_reference_without_echoing_values() {
    let f = Fixture::new();
    f.script("hack-cli-compat", r#"touch "$HOME/transfer"; exit 79"#);
    let compose = r#"services:
  web:
    image: one
    environment:
      LABEL: '${FIRST_MISSING} $SECOND_MISSING $FIRST_MISSING $$ESCAPED ${FALLBACK:-ok} $PRESENT'
"#;
    fs::write(f.path.join(".hack/docker-compose.yml"), compose).unwrap();
    for json in [true, false] {
        let mut command = f.cmd();
        command
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_NATIVE_SHARED_SOURCE", "1")
            .env("PRESENT", CANARY)
            .args(["doctor", "--native-preflight"]);
        if json {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert!(!f.path.join("transfer").exists());
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text.matches("key LABEL: an unresolved input is empty.")
                .count(),
            3
        );
        for private in [
            CANARY,
            "FIRST_MISSING",
            "SECOND_MISSING",
            "ESCAPED",
            "FALLBACK",
        ] {
            assert!(!text.contains(private));
        }
        if json {
            let report: Value = serde_json::from_str(&text).unwrap();
            let warnings = report["data"]["warnings"].as_array().unwrap();
            assert_eq!(warnings.len(), 3);
            assert!(warnings.iter().all(|w| w["service"] == "web"
                && w["code"] == "environment_notice"
                && w["field"] == "environment"));
        }
    }
}

#[test]
fn native_preflight_bounds_repeated_warning_labels_across_services() {
    let f = Fixture::new();
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/calls"; exit 79"#,
    );
    // Each service fits the label budget on its own. The two together
    // would copy more than 256 KiB of labels from a small Compose file.
    let key = "X".repeat(256);
    let service = json!({"image":"one", "environment":{(key): "$UNKNOWN ".repeat(510)}});
    for (doc, expected) in [
        (json!({"services":{"web":service}}), 0),
        (json!({"services":{"web":service,"api":service}}), 79),
    ] {
        fs::write(f.path.join(".hack/docker-compose.yml"), doc.to_string()).unwrap();
        let result = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_NATIVE_SHARED_SOURCE", "1")
            .args(["doctor", "--native-preflight", "--json"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(expected));
        if expected == 0 {
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(report["data"]["warnings"].as_array().unwrap().len(), 510);
            assert!(!f.path.join("calls").exists());
        } else {
            assert!(result.stdout.is_empty() && result.stderr.is_empty());
            assert_eq!(
                fs::read_to_string(f.path.join("calls")).unwrap(),
                "transfer\n"
            );
        }
    }
}

#[test]
fn native_preflight_lists_project_and_service_blockers_even_without_a_runtime() {
    let f = Fixture::new();
    let body = format!(
        "services:\n  z: {{image: one, platform: linux/amd64}}\n  a: {{command: {CANARY}}}\nvolumes:\n  data: {{external: true}}\n"
    );
    fs::write(f.path.join(".hack/docker-compose.yml"), body).unwrap();
    let result = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["doctor", "--native-preflight", "--json"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&result.stdout).contains(CANARY));
    let body: Value = serde_json::from_slice(&result.stdout).unwrap();
    let errors = body["data"]["blockers"].as_array().unwrap();
    assert_eq!(
        errors
            .iter()
            .map(|row| row["code"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["external_volume", "foreign_platform", "missing_image"]
    );
    assert_eq!(errors[1]["service"], "z");
    assert_eq!(errors[2]["service"], "a");
    assert_eq!(
        body["data"]["consent_needed"][0]["code"],
        "shared_source_grant_required"
    );
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: [\n").unwrap();
    let output = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["doctor", "--native-preflight"])
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("1 blocker:") && text.contains("[compose_file_unreadable]"));
    assert!(!text.contains("Consent needed"));
}

#[test]
fn bundled_setup_check_neither_executes_the_installer_nor_creates_a_home() {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services:\n  app: {image: scratch}\n",
    )
    .unwrap();
    f.script("hack-native", "touch \"$HOME/setup\"; exit 1");
    let home = f.path.join("fresh-runtime");
    // The candidate launcher keeps the pool protocol even on a Direct-only
    // host. An explicit path to the adjacent binary does not select a pool.
    for (candidate, grant) in [(false, false), (false, true), (true, false)] {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env("HACK_NATIVE_HOME", &home);
        if candidate {
            cmd.env("HACK_CANDIDATE_DEFAULT", "native")
                .env("HACK_CANDIDATE_ENTRYPOINT", f.path.join("hack"));
        }
        if grant {
            cmd.env("HACK_NATIVE_SHARED_SOURCE", "1");
        }
        let out = cmd
            .args(["doctor", "--native-preflight", "--json"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let data = &report["data"];
        assert_eq!(report["ok"], true);
        assert_eq!(data["ready"], false);
        assert_eq!(data["runtime_review"]["status"], "skipped");
        if !candidate
            && cfg!(all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ))
        {
            assert_eq!(out.status.code(), Some(if grant { 0 } else { 1 }));
            assert_eq!(data["runtime_setup"]["state"], "unavailable");
            assert_eq!(data["runtime_setup"]["code"], "direct_setup_not_required");
            assert_eq!(data["runtime_review"]["code"], "direct_review_unavailable");
            assert_eq!(data["blockers"], json!([]));
            if grant {
                assert_eq!(data["consent_needed"], json!([]));
            } else {
                assert_eq!(
                    data["consent_needed"][0]["code"],
                    "shared_source_grant_required"
                );
            }
        } else {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(data["runtime_review"]["code"], "native_setup_incomplete");
            assert_eq!(data["blockers"][0]["code"], "native_runtime_setup");
        }
        assert!(!home.exists() && !f.path.join("setup").exists());
    }
}

#[test]
fn native_preflight_selects_files_with_the_requested_profiles_and_redacts_service_values() {
    let f = Fixture::new();
    let path = f.path.join(".hack/docker-compose.yml");
    fs::write(&path,format!("services:\n  job:\n    image: scratch\n    profiles: [worker]\n    env_file: missing.env\n    environment:\n      INTERNAL_LABEL: {CANARY}\n      UNRESOLVED: null\n")).unwrap();
    for (shell, flag, blocked) in [
        ("", "", false),
        ("", "web, worker,worker", true),
        ("", "*", true),
        ("worker", "", true),
        ("worker", "web", false),
    ] {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_NATIVE_SHARED_SOURCE", "1")
            .env("COMPOSE_PROFILES", shell)
            .args(["doctor", "--native-preflight", "--json"]);
        if !flag.is_empty() {
            cmd.args(["--profile", flag]);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.success(), !blocked, "{shell} {flag}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains(CANARY));
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        let data = &body["data"];
        assert_eq!(data["ready"], false);
        if blocked {
            assert_eq!(data["blockers"][0]["code"], "environment_file_input");
            assert_eq!(data["blockers"][0]["service"], "job");
            assert_eq!(data["warnings"], json!([]));
        } else {
            assert_eq!(data["warnings"][0]["code"], "environment_notice");
            assert!(
                data["warnings"][0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("key UNRESOLVED")
            );
        }
    }
    fs::write(path,format!("services:\n  job:\n    image: scratch\n    extra_hosts: [host.docker.internal:host-gateway, {CANARY}.hack:host-gateway]\n")).unwrap();
    let out = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["doctor", "--native-preflight"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("2 host-gateway alias(es)") && text.contains("host.docker.internal"));
    assert!(!text.contains(CANARY));
}
