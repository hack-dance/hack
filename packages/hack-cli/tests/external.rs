//! Synthetic executable and references only. No keychain, real CLI or vault.
mod common;
use common::Fixture;
use std::{
    fs,
    os::unix::fs::symlink,
    process::{Command, Output},
};

const FILE: &str = "repo/.hack/hack.env.default.yaml";
const ONE: &str = "    DEMO: {ref: op://fixture/alpha/text}\n";

fn prepare(f: &Fixture, entries: &str) {
    let dir = f.path.join("repo/.hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("hack.config.json"), br#"{"name":"demo"}"#).unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: alpine:3.20\n",
    )
    .unwrap();
    fs::write(f.path.join(FILE), format!("version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n{entries}")).unwrap();
}
fn command(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.current_dir(f.path.join("repo"))
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_OP_PATH", f.path.join("op"))
        .env("MARK", f.path.join("seen"))
        .env("LAYER", f.path.join(FILE));
    cmd
}
fn get(f: &Fixture) -> Output {
    command(f).args(["env", "get", "DEMO"]).output().unwrap()
}
fn exec(f: &Fixture) -> Output {
    command(f)
        .args([
            "env",
            "exec",
            "--",
            "/bin/sh",
            "-c",
            r#"printf '%s:%s' "$DEMO" "$OTHER" > "$MARK.child""#,
        ])
        .output()
        .unwrap()
}
fn refused(output: Output, reason: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let msg = String::from_utf8_lossy(&output.stderr);
    assert!(msg.contains(reason), "{msg}");
    for private in ["fixture/alpha", "private-stderr", "private-answer"] {
        assert!(!msg.contains(private));
    }
}
#[test]
fn exact_bytes_and_bounded_failures() {
    let f = Fixture::new();
    prepare(&f, ONE);
    f.script(
        "op",
        r#"printf 'private-stderr' >&2
head -c 65536 /dev/zero | tr '\000' 'x'"#,
    );
    let out = get(&f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.len(), 65536);
    assert!(out.stdout.iter().all(|b| *b == b'x'));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private-stderr"));
    for (body, reason) in [
        ("head -c 65537 /dev/zero", "64 KiB"),
        (r#"printf 'a\000b'"#, "not text"),
        (r#"printf '\377'"#, "not text"),
        (
            "printf private-answer; echo private-stderr >&2; exit 5",
            "signed in",
        ),
    ] {
        f.script("op", body);
        refused(get(&f), reason);
    }
}

#[test]
fn preflight_all_winners_then_read_each_once() {
    let f = Fixture::new();
    f.script("op", r#"printf x >> "$MARK"; printf private-answer"#);
    let shared = format!("{ONE}    OTHER: {{ref: op://fixture/alpha/text}}\n");
    prepare(
        &f,
        &format!("{shared}    UNKNOWN: {{ref: other://fixture/location}}\n"),
    );
    refused(exec(&f), "UNKNOWN");
    assert!(!f.path.join("seen").exists());
    let mut too_many = shared.clone();
    for n in 0..64 {
        too_many.push_str(&format!(
            "    MORE_{n}: {{ref: op://fixture/item-{n}/text}}\n"
        ));
    }
    prepare(&f, &too_many);
    refused(exec(&f), "at most 64");
    assert!(!f.path.join("seen").exists());
    prepare(&f, &shared);
    let out = exec(&f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    assert_eq!(fs::read(f.path.join("seen")).unwrap(), b"x");
    assert_eq!(
        fs::read(f.path.join("seen.child")).unwrap(),
        b"private-answer:private-answer"
    );
}

#[test]
fn changed_layer_prevents_command_and_replay() {
    let f = Fixture::new();
    prepare(&f, ONE);
    f.script(
        "op",
        r#"printf x >> "$MARK"
printf '\n    EXTRA: updated\n' >> "$LAYER"
printf private-answer"#,
    );
    refused(exec(&f), "No provider request was replayed");
    assert_eq!(fs::read(f.path.join("seen")).unwrap(), b"x");
    assert!(!f.path.join("seen.child").exists());
}

#[test]
fn inherited_writer_must_settle_before_delivery() {
    let f = Fixture::new();
    prepare(&f, ONE);
    f.script(
        "op",
        r#"(trap '' TERM; sleep 2; printf leaked > "$MARK.late") &
printf private-answer"#,
    );
    refused(get(&f), "signed in");
    std::thread::sleep(std::time::Duration::from_millis(2050));
    assert!(!f.path.join("seen.late").exists());
}
#[test]
fn no_provider_from_a_registered_checkout_or_ambiguous_repository() {
    let f = Fixture::new();
    prepare(&f, ONE);
    f.script("op", r#"printf called > "$MARK"; printf private-answer"#);
    let git = f.path.join("repo/.git/worktrees/sibling");
    fs::create_dir_all(&git).unwrap();
    fs::write(
        f.path.join("repo/.git/config"),
        "[core]\n    bare = false\n",
    )
    .unwrap();
    let sibling = f.path.join("sibling");
    fs::create_dir(&sibling).unwrap();
    fs::write(git.join("gitdir"), format!("{}/.git\n", sibling.display())).unwrap();
    fs::write(git.join("commondir"), "../..\n").unwrap();
    fs::write(sibling.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
    fs::copy(f.path.join("op"), sibling.join("op")).unwrap();
    symlink(sibling.join("op"), f.path.join("alias")).unwrap();
    let out = command(&f)
        .env("HACK_OP_PATH", f.path.join("alias"))
        .args(["env", "get", "DEMO"])
        .output()
        .unwrap();
    refused(out, "never run");
    assert!(!f.path.join("seen").exists());
    f.script("op", "printf success");
    assert_eq!(get(&f).stdout, b"success");
    fs::write(git.join("gitdir"), "").unwrap();
    refused(get(&f), "layout");
    assert!(!f.path.join("seen").exists());
}

#[test]
fn only_a_winning_reference_selects_the_single_target_resolver() {
    let f = Fixture::new();
    f.script("op", "printf called > \"$MARK\"");
    f.script("hack-cli-compat", "exit 42");
    let data = "    DEMO: ordinary\n  web:\n    PRIVATE: {secure: SYNTHETIC}\n    OTHER: {ref: op://fixture/alpha/text}\n";
    prepare(&f, data);
    let run = || {
        command(&f)
            .args([
                "env",
                "exec",
                "--",
                "/bin/sh",
                "-c",
                r#"printf '%s' "$DEMO""#,
            ])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ordinary");
    assert!(!f.path.join("seen").exists());
    fs::write(
        f.path.join("repo/.hack/hack.env.local.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    OTHER: local\n",
    )
    .unwrap();
    let blocked = run();
    assert_eq!(blocked.status.code(), Some(42), "{blocked:?}");
    assert!(blocked.stdout.is_empty());
    assert!(!f.path.join("seen").exists());
}

fn stack(f: &Fixture) {
    prepare(
        f,
        &format!("{ONE}  web:\n    OTHER: {{ref: op://fixture/alpha/text}}\n"),
    );
    fs::write(
        f.path.join("repo/.hack/hack.config.json"),
        r#"{"name":"demo","internal":{"dns":false,"tls":false},"oauth":{"enabled":true}}"#,
    )
    .unwrap();
    fs::write(f.path.join("repo/.hack/docker-compose.yml"),"services:\n  web:\n    image: alpine:3.20\n    labels:\n      caddy: demo.hack # managed\n").unwrap();
    f.script("op", r#"printf x >> "$MARK"; printf private-answer"#);
    f.script(
        "hack-cli-compat",
        "printf replay > \"$MARK.retry\"; exit 42",
    );
    f.script("docker",r#"
if [ "$1" = info ];then echo fixture-daemon;exit 0;fi
if [ "$1" != compose ] || [ "$2" = version ];then exit 0;fi
if [ "$DEMO" != "" ] || [ "$OTHER" != "" ];then echo own >> "$MARK.leak";fi
count=$(env | grep -Ec '^HACK_ENV_[A-F0-9]+_(DEMO|OTHER)=private-answer$' || :)
case " $* " in
 *" up "*|*" run "*) printf '%s\n' "$count" >> "$MARK.delivered";;
 *) if [ "$count" != 0 ];then echo extra >> "$MARK.leak";fi;;
esac
case " $* " in
 *" config "*)
   if [ -f "$MARK.bad" ];then echo '{"HACK_ENV_FAKE":{}}';else echo '{}';fi ;;
 *" ps "*) printf '{"ID":"a1","Service":"web","State":"running","ExitCode":0,"Labels":"com.docker.compose.project.working_dir=%s"}\n' "$PWD";;
esac
exit 0"#);
}
fn compose(f: &Fixture, args: &[&str]) -> Output {
    command(f)
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("DEMO", "ambient")
        .env("OTHER", "ambient")
        .env("HACK_NO_INTERACTIVE", "1")
        .args(args)
        .output()
        .unwrap()
}
#[test]
fn generated_names_only_and_stale_detection_without_a_provider() {
    let f = Fixture::new();
    stack(&f);
    let up = compose(&f, &["up", "--detach", "--json"]);
    assert!(up.status.success(), "{up:?}");
    let file = f.path.join("repo/.hack/docker-compose.yml");
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("demo.hack, demo.hack.gy # managed")
    );
    let check = || compose(&f, &["exec", "web", "--", "true"]);
    let same = check();
    assert!(same.status.success(), "{same:?}");
    assert!(!String::from_utf8_lossy(&same.stderr).contains("changed since it started"));
    let next = fs::read_to_string(f.path.join(FILE))
        .unwrap()
        .replace("alpha", "beta");
    fs::write(f.path.join(FILE), next).unwrap();
    let drift = check();
    assert!(drift.status.success(), "{drift:?}");
    assert!(String::from_utf8_lossy(&drift.stderr).contains("changed since it started"));
    assert_eq!(fs::read(f.path.join("seen")).unwrap(), b"x");
    let counts = fs::read_to_string(f.path.join("seen.delivered")).unwrap();
    assert!(
        !counts.is_empty() && counts.lines().all(|c| c == "2"),
        "{counts}"
    );
    for name in ["runtime-state.json", "compose.env.override.yml"] {
        let text = fs::read_to_string(f.path.join("repo/.hack/.internal").join(name)).unwrap();
        assert!(!text.contains("private-answer") && !text.contains("fixture/alpha"));
    }
    assert!(!f.path.join("seen.leak").exists());
    assert!(!f.path.join("seen.retry").exists());
}
#[test]
fn stale_compose_and_shared_helper_controls_stop_before_launch() {
    let f = Fixture::new();
    stack(&f);
    let config = f.path.join("repo/.hack/hack.config.json");
    let initial = fs::read(&config).unwrap();
    fs::write(&config,r#"{"name":"demo","lifecycle":{"sharedHelpers":[{"name":"gateway","command":["true"],"port":4321,"env":["DEMO"]}]}}"#).unwrap();
    let up = || compose(&f, &["up", "--detach", "--json"]);
    let denied = up();
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stdout).contains("Refusing to use DEMO"),
        "{denied:?}"
    );
    assert!(!f.path.join("seen").exists());
    // Keep the policy ahead of schema validation and the provider read
    // even when the same reference would otherwise pass helper validation.
    fs::write(&config,r#"{"name":"demo","lifecycle":{"sharedHelpers":[{"name":"gateway","command":["true"],"port":4321,"upstreamEnv":"DEMO"}]}}"#).unwrap();
    let denied = up();
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stdout).contains("Refusing to use DEMO"),
        "{denied:?}"
    );
    assert!(!f.path.join("seen").exists());
    assert!(!f.path.join("seen.retry").exists());
    fs::write(config, initial).unwrap();
    f.script(
        "op",
        r#"printf x >> "$MARK"; touch "$MARK.bad"; printf private-answer"#,
    );
    let stopped = up();
    assert!(!stopped.status.success());
    let body = String::from_utf8_lossy(&stopped.stdout);
    assert!(
        body.contains("changed while this command was running"),
        "{stopped:?}"
    );
    assert!(!body.contains("private-answer"));
    assert_eq!(fs::read(f.path.join("seen")).unwrap(), b"x");
    assert!(!f.path.join("seen.delivered").exists());
    assert!(!f.path.join("seen.retry").exists());
    assert!(!f.path.join("repo/.hack/.internal").exists());
}
