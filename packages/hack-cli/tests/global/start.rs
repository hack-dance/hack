use super::{Fixture, fixture};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn setup() -> Fixture {
    let f = fixture();
    f.script("docker",r#"
test -z "${HACK_ENV_SECRET_KEY+x}"
echo "$*" >> "$HOME/ops"
id=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
case "$1" in
 info) echo ready ;;
 version)
    if test -e "$HOME/late-edit";then echo mine > "$HOME/global/caddy/Corefile";fi
    if test -e "$HOME/late-logging";then mkdir "$HOME/global/logging";echo owned > "$HOME/global/logging/docker-compose.yml";fi
    echo 24.0.9 ;;
 network) echo '[{}]' ;;
 context) echo default ;;
 compose)
    if test "$2" = version;then
        if test -e "$HOME/plugin";then exit 1;fi
        echo 2.40.0
        exit 0
    fi
    test "$2" = -f
    case "$4" in
       up)
          test "$5" = -d
          test "$6" = --remove-orphans
          test -s "$HOME/global/caddy/ingress-change.lock"
          grep -q '"settled":false' "$HOME/global/caddy/ingress-generation.json"
          if test -e "$HOME/mutate";then echo 'changed' >> "$3";fi
          if test -e "$HOME/fail";then exit 7;fi
          printf 'started\n' >&2
          ;;
       ps)
          if test "$5" = --all;then
             health=healthy
             if test -e "$HOME/unhealthy";then health=unhealthy;fi
             if test -e "$HOME/bad-logging" && test "$3" = "$HOME/global/logging/docker-compose.yml";then health=unhealthy;fi
             if test -e "$HOME/empty";then echo '[]';exit 0;fi
             if test -e "$HOME/exit";then echo '{"Name":"gone","State":"exited","ExitCode":42}';exit 0;fi
             printf '{"Name":"fixture","Service":"caddy","State":"running","Health":"%s"}\n' "$health"
          elif test -e "$HOME/detached";then
             printf '{"ID":"%s","Name":"proxy","Service":"caddy","State":"running"}\n' "$id"
          fi ;;
       down)
          if test -e "$HOME/detached";then mv "$HOME/detached" "$HOME/repaired";fi ;;
       exec)
          test "$5" = -T && test "$6" = caddy && test "$7" = nslookup
          test "$8" = schemas.hack.local && test "$9" = coredns
          if test -e "$HOME/unsupported";then exit 127;fi
          printf 'Server: coredns\nAddress: 192.0.2.53\nName: %s\nAddress: 192.0.2.2\n' "$8"
          ;;
    esac ;;
 exec)
    test "$2" = "$id" && test "$3" = nslookup && test "$4" = schemas.hack.local && test "$5" = coredns || exit 9
    if test -e "$HOME/unsupported";then exit 127;fi
    printf 'Server: coredns\nAddress: 192.0.2.53\nName: %s\nAddress: 192.0.2.2\n' "$4"
    if test -e "$HOME/churn";then touch "$HOME/replaced";fi ;;
 ps)
    case "$*" in
      *--all*"com.docker.compose.service=caddy"*)
        # Each file in caddies/ is the inspect record of the container it names.
        if test -e "$HOME/blind";then exit 1;fi
        for file in "$HOME"/caddies/*;do
            if ! test -e "$file";then continue;fi
            case "$*" in *status=created*) if ! grep -q '"status":"created"' "$file";then continue;fi ;; esac
            echo "${file##*/}"
        done ;;
      *"com.docker.compose.service=caddy"*) if test -e "$HOME/replaced";then echo aaaaaaaaaaaa;else echo "$id";fi ;;
      *"project=hack-logging"*)
        if test -e "$HOME/previous";then printf 'aaaaaaaaaaaa\t%s/global/logging\nbbbbbbbbbbbb\t%s/other/logging\n' "$HOME" "$HOME";fi ;;
    esac ;;
 inspect)
    if test "$2" = --format && test "$3" = '{{.State.Error}}';then
      shift 3
      for id;do sed 's/.*"error":"\([^"]*\)".*/\1/' "$HOME/caddies/$id";done
    elif test "$2" = --type;then
      case "$5" in
         *.State.Error*)
            shift 5
            for id;do cat "$HOME/caddies/$id";done
            if test -e "$HOME/late";then mv "$HOME/late" "$HOME/caddies/$id";fi ;;
         *'range .NetworkSettings.Networks'*) echo 192.0.2.2 ;;
         *) printf '{"id":"%s","running":true,"project":"hack-dev-proxy","service":"caddy","networks":{"test":{"IPAddress":"192.0.2.2"}},"ports":{}}\n' "$id" ;;
      esac
    elif test "$2" = "$id";then
      echo '[{"Name":"/proxy","Config":{"Labels":{"com.docker.compose.service":"caddy"}},"State":{"Running":true,"Restarting":false,"Paused":false},"NetworkSettings":{"Networks":{}}}]'
    else
      echo '[]'
    fi ;;
 stop) test "$#" = 2 && test "$2" = aaaaaaaaaaaa || exit 8; touch "$HOME/confirmed" ;;
 rm)
    test "$#" = 2
    if test -e "$HOME/held";then exit 1;fi
    rm "$HOME/caddies/$2" ;;
 cp) exit 1 ;;
esac
"#);
    f.script("getent", "exit 4");
    for tool in ["ss", "lsof"] {
        f.script(
            tool,
            r#"if test -e "$HOME/listeners";then cat "$HOME/listeners";else exit 1;fi"#,
        );
    }
    f
}
fn invoke(f: &Fixture, exe: &Path, args: &[&str]) -> (i32, Value) {
    fs::write(f.path.join("ops"), "").unwrap();
    let out = f
        .command_at(exe)
        .env("HACK_HOME", f.path.join("global"))
        .env("HACK_ENV_SECRET_KEY", "test-marker-only")
        .env("HACK_HOST_PROBES_DISABLE", "0")
        .args(["--no-interactive", "global", "up", "--json"])
        .args(args)
        .output()
        .unwrap();
    let value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("args={args:?} ops={} {out:?}", ops(f)));
    (out.status.code().unwrap(), value)
}
fn ops(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("ops")).unwrap()
}
fn settled(f: &Fixture) {
    let p = f.path.join("global/caddy");
    assert!(!p.join("ingress-change.lock").exists());
    let data: Value =
        serde_json::from_slice(&fs::read(p.join("ingress-generation.json")).unwrap()).unwrap();
    assert_eq!(data["settled"], true);
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn candidate_global_up_does_not_start_a_daemon_in_the_compose_home() {
    let f = setup();
    let home = f.path.join("global");
    f.script("hack-v5", "touch \"$HOME/attempted\"; exit 1");
    let out = f
        .cmd()
        .env("HACK_HOME", &home)
        .env("HACK_HOST_PROBES_DISABLE", "0")
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env_remove("HACK_DAEMON_AUTOSTART_DISABLE")
        .args(["global", "up", "--no-interactive", "--no-logging", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Skipping hackd start"));
    assert!(!f.path.join("attempted").exists());
    assert!(!home.join("daemon").exists());
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 1);
    settled(&f);
}

#[test]
fn startup_checks_network_ownership_readiness_and_per_home_shutdown() {
    let f = setup();
    for file in ["previous", "detached"] {
        fs::write(f.path.join(file), "").unwrap();
    }
    let (exit, data) = invoke(&f, &f.binary, &["--no-logging"]);
    assert_eq!(exit, 0, "{data} / {}", ops(&f));
    assert!(f.path.join("repaired").exists());
    assert!(f.path.join("confirmed").exists());
    assert_eq!(data["data"]["routes"]["dns"]["state"], "ready");
    assert_eq!(data["data"]["routes"]["https"]["state"], "unknown");
    let raw = fs::read(f.path.join("global/hack.config.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["logging"]["enabled"],
        false
    );
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 1);
    settled(&f);
    fs::write(f.path.join("bad-logging"), "").unwrap();
    let (exit, data) = invoke(&f, &f.binary, &["--logging"]);
    assert_eq!(exit, 1, "{data}");
    assert_eq!(data["error"]["code"], "E_GLOBAL_NOT_READY");
    assert_eq!(data["error"]["detail"]["failedStage"], "logging");
    assert_eq!(data["error"]["detail"]["routes"]["dns"]["state"], "ready");
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 2);
    settled(&f);
}

#[test]
fn startup_never_replays_a_failed_or_ambiguous_proxy() {
    let f = setup();
    for (file, status, code) in [
        ("fail", 7, "E_GLOBAL_INFRA_DOWN"),
        ("empty", 1, "E_GLOBAL_NOT_READY"),
        ("exit", 1, "E_GLOBAL_STOPPED"),
        ("mutate", 1, "E_GLOBAL_INFRA_DOWN"),
    ] {
        let path = f.path.join(file);
        fs::write(&path, "").unwrap();
        let (exit, data) = invoke(&f, &f.binary, &[]);
        assert_eq!(exit, status, "{data}");
        assert_eq!(data["error"]["code"], code, "{file} {data}");
        assert_eq!(data["error"]["detail"]["failedStage"], "routing");
        assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 1);
        assert!(!ops(&f).contains(" nslookup "));
        settled(&f);
        fs::remove_file(path).unwrap();
    }
}

const IN_USE: &str = "failed to bind host port 0.0.0.0:443/tcp: address already in use";
const HINT: &str = "hack config set --global proxy.bind_address 127.0.0.1 && hack global install";

fn record(f: &Fixture, id: &str, status: &str, error: &str) -> Value {
    let started = if status == "created" {
        "0001-01-01T00:00:00Z"
    } else {
        "2026-12-22T01:02:03Z"
    };
    serde_json::json!({
        "id": id, "status": status, "started": started, "error": error,
        "project": "hack-dev-proxy", "service": "caddy", "oneoff": "False",
        "dir": f.path.join("global/caddy"),
    })
}
/// Replace the containers left by the simulated Compose failure.
fn leave(f: &Fixture, records: &[Value]) {
    let dir = f.path.join("caddies");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    for record in records {
        let id = record["id"].as_str().unwrap();
        fs::write(dir.join(id), format!("{record}\n")).unwrap();
    }
}
fn remaining(f: &Fixture) -> Vec<String> {
    let mut ids = fs::read_dir(f.path.join("caddies"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}
fn removals(f: &Fixture) -> Vec<String> {
    ops(f)
        .lines()
        .filter(|l| l.starts_with("rm"))
        .map(String::from)
        .collect()
}
/// One failed start keeps its exit status, code and stage. Nothing replays it.
fn refused(f: &Fixture) -> String {
    let (exit, data) = invoke(f, &f.binary, &["--no-logging"]);
    assert_eq!(exit, 7, "{data}");
    assert_eq!(data["error"]["code"], "E_GLOBAL_INFRA_DOWN");
    assert_eq!(data["error"]["detail"]["failedStage"], "routing");
    let calls = ops(f);
    assert_eq!(calls.matches(" up -d --remove-orphans").count(), 1);
    assert!(!calls.contains("stop ") && !calls.contains(" down") && !calls.contains("--force"));
    settled(f);
    data["error"]["message"].as_str().unwrap().to_owned()
}

#[test]
fn a_refused_port_names_the_setting_and_removes_only_the_unstarted_proxy() {
    let f = setup();
    fs::write(f.path.join("fail"), "").unwrap();
    let [created, exited, foreign] = ["a", "b", "c"].map(|c| c.repeat(64));
    let mut other = record(&f, &foreign, "created", IN_USE);
    other["dir"] = "/other/.hack/caddy".into();
    leave(
        &f,
        &[
            record(&f, &created, "created", IN_USE),
            record(&f, &exited, "exited", ""),
            other,
        ],
    );
    let message = refused(&f);
    assert!(message.contains("could not start on ports 80 and 443"));
    assert!(message.contains(HINT), "{message}");
    assert_eq!(removals(&f), [format!("rm {created}")]);
    assert_eq!(remaining(&f), [exited.clone(), foreign]);
    // The recorded error was read before its container was removed.
    let calls = ops(&f);
    assert!(calls.find(".State.Error").unwrap() < calls.find("rm ").unwrap());

    // A stopped proxy that failed to start again still explains the failure.
    leave(&f, &[record(&f, &exited, "exited", IN_USE)]);
    assert!(refused(&f).contains(HINT));
    assert!(removals(&f).is_empty());
    assert_eq!(remaining(&f), [exited]);

    // Freeing the port is enough. The next start succeeds.
    fs::remove_file(f.path.join("fail")).unwrap();
    let (exit, data) = invoke(&f, &f.binary, &["--no-logging"]);
    assert_eq!(exit, 0, "{data}");
}

#[test]
fn another_start_error_never_blames_a_port() {
    let f = setup();
    fs::write(f.path.join("fail"), "").unwrap();
    let id = "a".repeat(64);
    for records in [vec![], vec![record(&f, &id, "created", "no such device")]] {
        leave(&f, &records);
        let message = refused(&f);
        assert!(message.contains("did not report a problem with ports 80 or 443"));
        assert!(!message.contains("proxy.bind_address"), "{message}");
        assert_eq!(removals(&f).len(), records.len());
        assert!(remaining(&f).is_empty());
    }
}

#[test]
fn an_unconfirmed_proxy_is_never_removed() {
    let f = setup();
    fs::write(f.path.join("fail"), "").unwrap();
    let id = "a".repeat(64);
    let created = record(&f, &id, "created", IN_USE);
    let generic = |f: &Fixture| {
        let message = refused(f);
        assert!(message.contains(HINT), "{message}");
        assert!(removals(f).is_empty());
        assert_eq!(remaining(f).len(), 1);
    };
    // Docker could not list the containers.
    leave(&f, std::slice::from_ref(&created));
    fs::write(f.path.join("blind"), "").unwrap();
    generic(&f);
    fs::remove_file(f.path.join("blind")).unwrap();
    // It started between the diagnosis and the cleanup.
    let running = record(&f, &id, "running", "");
    fs::write(f.path.join("late"), format!("{running}\n")).unwrap();
    generic(&f);
    // The listing returned an abbreviated ID, or an incomplete record.
    let mut short = created.clone();
    short["id"] = "a".repeat(12).into();
    let mut incomplete = created.clone();
    incomplete["started"] = Value::Null;
    for (key, value) in [
        ("project", "hack-dev-proxy-copy"),
        ("service", "coredns"),
        ("oneoff", "True"),
        ("oneoff", ""),
        ("oneoff", "true"),
        ("dir", ""),
    ] {
        let mut row = created.clone();
        row[key] = value.into();
        leave(&f, &[row]);
        generic(&f);
    }
    for row in [short, incomplete] {
        leave(&f, &[row]);
        generic(&f);
    }
    // Docker refused the removal. The diagnosis and exit status stand.
    leave(&f, &[created]);
    fs::write(f.path.join("held"), "").unwrap();
    assert!(refused(&f).contains(HINT));
    assert_eq!(removals(&f), [format!("rm {id}")]);
    assert_eq!(remaining(&f), [id]);
}

/// The listing format of this platform's tool, `lsof` or `ss`.
fn listening(f: &Fixture) {
    let text = if cfg!(target_os = "macos") {
        "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\nvpn 42 me 4u IPv4 0x0 0t0 TCP 192.0.2.8:443 (LISTEN)\n"
    } else {
        "LISTEN 0 128 192.0.2.8:443 0.0.0.0:* users:((\"vpn\",pid=42,fd=4))\n"
    };
    fs::write(f.path.join("listeners"), text).unwrap();
}

#[test]
fn a_running_proxy_must_not_be_reported_as_its_own_port_conflict() {
    let f = setup();
    fs::write(f.path.join("fail"), "").unwrap();
    let id = "a".repeat(64);
    leave(&f, &[record(&f, &id, "running", "")]);
    listening(&f);
    let message = refused(&f);
    assert!(message.contains("Caddy is already running"), "{message}");
    assert!(!message.contains("proxy.bind_address") && !message.contains("vpn (pid"));
    assert!(removals(&f).is_empty());
    assert_eq!(remaining(&f), [id]);
}

#[cfg(target_os = "linux")]
#[test]
fn listener_check_ignores_an_empty_search_entry_before_the_tool() {
    let f = setup();
    fs::write(f.path.join("fail"), "").unwrap();
    leave(&f, &[]);
    listening(&f);
    let tools = f.path.join("tools");
    fs::create_dir(&tools).unwrap();
    fs::rename(f.path.join("ss"), tools.join("ss")).unwrap();
    f.script("ss", r#": >"$HOME/unexpected"; exit 1"#);
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("global"))
        .env("HACK_HOST_PROBES_DISABLE", "0")
        .env(
            "PATH",
            format!(":{}:{}:/usr/bin:/bin", tools.display(), f.path.display()),
        )
        .args(["--no-interactive", "global", "up", "--json", "--no-logging"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert!(!f.path.join("unexpected").exists());
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        data["error"]["message"]
            .as_str()
            .unwrap()
            .contains("vpn (pid 42)")
    );
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 1);
    settled(&f);
}

#[test]
fn a_visible_listener_is_named_only_when_it_holds_the_published_address() {
    let f = setup();
    fs::write(f.path.join("fail"), "").unwrap();
    leave(&f, &[]);
    listening(&f);
    let message = refused(&f);
    assert!(
        message.contains("- 192.0.2.8:443 vpn (pid 42)"),
        "{message}"
    );
    assert!(message.contains(HINT));
    fs::write(
        f.path.join("global/caddy/docker-compose.yml"),
        "services:\n  caddy:\n    ports:\n      - \"127.0.0.1:80:80\"\n      - \"127.0.0.1:443:443\"\n",
    )
    .unwrap();
    leave(&f, &[record(&f, &"a".repeat(64), "created", IN_USE)]);
    let message = refused(&f);
    assert!(
        message.contains("ports 80 and 443 (127.0.0.1)"),
        "{message}"
    );
    assert!(!message.contains("vpn (pid"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_refused_port_stops_the_install_with_the_same_advice() {
    let f = fresh();
    let install = || {
        super::cmd(&f, "install")
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
            .output()
            .unwrap()
    };
    let id = "a".repeat(64);
    leave(&f, &[record(&f, &id, "created", IN_USE)]);
    fs::write(f.path.join("fail"), "").unwrap();
    let failed = install();
    assert_eq!(failed.status.code(), Some(7), "{failed:?}");
    let text = String::from_utf8(failed.stderr).unwrap();
    assert!(text.contains(HINT), "{text}");
    assert!(text.contains("Global install did not finish"));
    assert!(remaining(&f).is_empty());
    assert!(!f.path.join("global/.global-install-version").exists());
    settled(&f);
    fs::remove_file(f.path.join("fail")).unwrap();
    let pass = install();
    assert!(pass.status.success(), "{pass:?}");
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 2);
    settled(&f);
}

#[test]
#[ignore = "requires the TypeScript reference"]
fn compare_refused_proxy_advice_and_cleanup() {
    let f = setup();
    let reference = PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    fs::write(f.path.join("fail"), "").unwrap();
    let id = "a".repeat(64);
    let compare = |records: &[Value]| {
        let run = |exe: &Path| {
            leave(&f, records);
            let result = invoke(&f, exe, &["--no-logging"]);
            (result, removals(&f), remaining(&f))
        };
        let expected = run(&reference);
        assert_eq!(run(&f.binary), expected);
        assert_eq!(expected.0.0, 7);
        settled(&f);
    };
    let created = record(&f, &id, "created", IN_USE);
    compare(std::slice::from_ref(&created));
    compare(&[record(&f, &id, "exited", IN_USE)]);
    compare(&[record(&f, &id, "created", "no such device")]);
    compare(&[record(&f, &id, "created", "")]);
    compare(&[]);
    listening(&f);
    compare(&[created]);
}

#[test]
#[ignore = "requires the TypeScript reference"]
fn compare_global_up_envelopes_and_effects() {
    let f = setup();
    let reference = PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    let compare = |args: &[&str]| {
        let effects = || {
            ops(&f)
                .lines()
                .filter(|l| l.contains(" up -d") || l.ends_with(" down") || l.starts_with("stop "))
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let expected = invoke(&f, &reference, args);
        let calls = effects();
        let actual = invoke(&f, &f.binary, args);
        assert_eq!(actual, expected, "{args:?}");
        assert_eq!(effects(), calls);
        assert!(!f.path.join("replayed").exists());
    };
    compare(&["--logging", "--no-logging"]);
    let file = f.path.join("global/caddy/docker-compose.yml");
    fs::remove_file(&file).unwrap();
    compare(&[]);
    fs::write(file, "services: {}").unwrap();
    for scenario in [
        "plugin",
        "unhealthy",
        "unsupported",
        "previous",
        "bad-logging",
    ] {
        let path = f.path.join(scenario);
        fs::write(&path, "").unwrap();
        compare(if scenario == "bad-logging" {
            &["--logging"]
        } else {
            &["--no-logging"]
        });
        fs::remove_file(path).unwrap();
        settled(&f);
    }
    compare(&["--logging"]);
    settled(&f);
}

#[cfg(target_os = "macos")]
#[test]
fn only_needed_dns_recovery_selects_the_privileged_owner() {
    let f = setup();
    f.script(
        "brew",
        r#"
if test "$1" = list;then exit 0;fi
test "$1 $2" = 'services list'
echo "dnsmasq started root /example.plist"
"#,
    );
    let (code, _) = invoke(&f, &f.binary, &[]);
    assert_eq!(code, 0);
    let path = f.path.join("global/caddy/ingress-generation.json");
    let before = fs::read(&path).unwrap();
    f.script(
        "brew",
        r#"
if test "$1" = list;then exit 0;fi
echo "dnsmasq stopped"
"#,
    );
    let out = super::cmd(&f, "up").output().unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn logging_choice_refuses_ambiguous_transports_before_any_writes() {
    let f = setup();
    let out = super::cmd(&f, "up")
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("DOCKER_HOST", "ssh://example.invalid")
        .arg("--logging")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert!(!f.path.join("global/hack.config.json").exists());
    assert!(!f.path.join("global/caddy/ingress-generation.json").exists());
    assert!(!f.path.join("ops").exists());
}

#[test]
fn changed_proxy_cannot_supply_a_ready_result() {
    let f = setup();
    fs::write(f.path.join("churn"), "").unwrap();
    let (code, data) = invoke(&f, &f.binary, &[]);
    assert_eq!(code, 1, "{data}");
    assert_eq!(data["error"]["detail"]["failedStage"], "routing");
    assert_eq!(ops(&f).matches(" nslookup ").count(), 1);
    assert_eq!(ops(&f).matches(" up -d").count(), 1);
    settled(&f)
}

#[test]
fn slim_reports_routing_failure_without_engine_access() {
    let f = setup();
    for args in [&["--logging", "--no-logging"][..], &["--no-logging"][..]] {
        let raw = super::cmd(&f, "up")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_EXECUTION_MODE", "slim")
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&raw.stdout).unwrap();
        assert_eq!(raw.status.code(), Some(1));
        if args.len() == 2 {
            assert_eq!(value["error"]["code"], "E_USAGE");
            assert!(!f.path.join("global/hack.config.json").exists());
        } else {
            assert_eq!(value["error"]["code"], "E_GLOBAL_INFRA_DOWN");
            assert_eq!(value["error"]["detail"]["failedStage"], "routing");
            let raw = fs::read(f.path.join("global/hack.config.json")).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&raw).unwrap()["logging"]["enabled"],
                false
            );
        }
        assert!(!f.path.join("ops").exists());
        assert!(!f.path.join("replayed").exists());
    }
}

#[cfg(target_os = "linux")]
fn fresh() -> Fixture {
    let f = setup();
    fs::rename(f.path.join("global"), f.path.join("old")).unwrap();
    f
}

#[cfg(target_os = "linux")]
#[test]
fn fresh_global_install_materializes_once_and_records_only_a_ready_generation() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let f = fresh();
    let home = f.path.join("global");
    let marker = home.join(".global-install-version");
    let install = || {
        super::cmd(&f, "install")
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
            .output()
            .unwrap()
    };
    fs::write(f.path.join("unhealthy"), "").unwrap();
    let failed = install();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(!marker.exists());
    settled(&f);
    let proxy = home.join("caddy/docker-compose.yml");
    let first = proxy.metadata().unwrap().ino();
    fs::remove_file(f.path.join("unhealthy")).unwrap();
    let pass = install();
    assert!(pass.status.success(), "{pass:?}");
    assert_eq!(first, proxy.metadata().unwrap().ino());
    assert_eq!(fs::read_dir(home.join("schemas")).unwrap().count(), 4);
    assert!(!home.join("logging").exists());
    assert!(!fs::read_to_string(&proxy).unwrap().contains("ipv4_address"));
    assert!(fs::read_to_string(&proxy).unwrap().contains("interval: 2s"));
    assert_eq!(
        marker.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!fs::read_to_string(&marker).unwrap().trim().is_empty());
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 2);
    settled(&f);
}

#[cfg(target_os = "linux")]
#[test]
fn reinstall_applies_an_explicit_proxy_address_only_to_managed_files() {
    let f = fresh();
    let home = f.path.join("global");
    let config = home.join("hack.config.json");
    let proxy = home.join("caddy/docker-compose.yml");
    let install = || super::cmd(&f, "install").output().unwrap();
    assert!(install().status.success());
    let initial = fs::read_to_string(&proxy).unwrap();
    assert!(initial.contains("\"443:443\""));
    for (address, prefix) in [("127.0.0.1", "127.0.0.1"), ("::1", "[::1]")] {
        let before = fs::read(&proxy).unwrap();
        let set = f
            .cmd()
            .env("HACK_HOME", &home)
            .args(["config", "set", "--global", "proxy.bind_address", address])
            .output()
            .unwrap();
        assert!(set.status.success(), "{set:?}");
        assert_eq!(fs::read(&proxy).unwrap(), before);
        let result = install();
        assert!(result.status.success(), "{result:?}");
        let expected = initial
            .replace("\"80:80\"", &format!("\"{prefix}:80:80\""))
            .replace("\"443:443\"", &format!("\"{prefix}:443:443\""));
        assert_eq!(fs::read_to_string(&proxy).unwrap(), expected);
        settled(&f);
    }
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 3);

    // With no setting, a restricted file needs a separate binding migration.
    // An edited file needs the owner's backup path even with a new address.
    let restricted = fs::read_to_string(&proxy).unwrap();
    let configured = r#"{"proxy":{"bind_address":"127.0.0.1"}}"#;
    let mixed = restricted.replace("[::1]:80:80", "127.0.0.1:80:80");
    assert_ne!(mixed, restricted);
    for (settings, file) in [
        ("{}", restricted.clone()),
        (configured, format!("{restricted}# keep\n")),
        (configured, mixed),
    ] {
        fs::write(&config, settings).unwrap();
        fs::write(&proxy, &file).unwrap();
        fs::write(f.path.join("ops"), "").unwrap();
        assert_eq!(install().status.code(), Some(42));
        assert_eq!(fs::read_to_string(&proxy).unwrap(), file);
        assert_eq!(fs::read_to_string(&config).unwrap(), settings);
        assert!(!ops(&f).contains(" up -d"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn install_preserves_late_edits_and_never_replays_on_changed_input() {
    let f = fresh();
    let home = f.path.join("global");
    fs::write(f.path.join("late-edit"), "").unwrap();
    let out = super::cmd(&f, "install").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        fs::read_to_string(home.join("caddy/Corefile")).unwrap(),
        "mine\n"
    );
    assert!(!home.join(".global-install-version").exists());
    assert!(!home.join("caddy/docker-compose.yml").exists());
    assert!(!ops(&f).contains(" up -d"));
    settled(&f);
}

#[test]
fn bad_install_requests_do_not_consult_docker_or_the_compatibility_cli() {
    let f = setup();
    for flag in ["--json", "--plan"] {
        let out = super::cmd(&f, "install")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .arg(flag)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        if flag == "--json" {
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(doc["error"]["code"], "E_USAGE");
        }
    }
    let out = super::cmd(&f, "install")
        .env("HACK_RUNTIME_BACKEND", "native")
        .env("HACK_NATIVE_BINARY", f.path.join("never-run"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let expected = if option_env!("HACK_CLI_STANDARD_NATIVE").is_some_and(|value| value != "off") {
        "Use hack native setup"
    } else {
        "scoped host-domain plan"
    };
    assert!(String::from_utf8_lossy(&out.stderr).contains(expected));
    assert!(!f.path.join("ops").exists());
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn enabling_logging_after_install_materializes_assets_and_respects_late_changes() {
    use std::os::unix::fs::PermissionsExt;
    let f = setup();
    let home = f.path.join("global");
    let logs = home.join("logging");
    fs::rename(&logs, f.path.join("previous-logging")).unwrap();
    let (status, data) = invoke(&f, &f.binary, &["--logging"]);
    assert_eq!(status, 0, "{data} / {}", ops(&f));
    assert_eq!(data["data"]["logging"]["enabled"], true);
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 2);
    let mounted = logs.join("grafana/dashboards");
    assert_eq!(
        mounted.metadata().unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(mounted.join("hack-logs.json").is_file());
    let compose = logs.join("docker-compose.yml");
    assert!(fs::read_to_string(&compose).unwrap().contains("grafana:"));
    settled(&f);
    fs::rename(&logs, f.path.join("first-logging")).unwrap();
    fs::write(f.path.join("late-logging"), "").unwrap();
    let (status, _) = invoke(&f, &f.binary, &["--logging"]);
    assert_eq!(status, 1);
    assert!(!ops(&f).contains(" up -d"));
    assert_eq!(fs::read_to_string(&compose).unwrap(), "owned\n");
    settled(&f);
}

#[cfg(target_os = "linux")]
#[test]
fn existing_logging_directory_is_honored_across_install_and_reinstall() {
    let f = fresh();
    let home = f.path.join("global");
    fs::create_dir_all(home.join("logging")).unwrap();
    for _ in 0..2 {
        let o = super::cmd(&f, "install")
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let cfg: Value =
            serde_json::from_slice(&fs::read(home.join("hack.config.json")).unwrap()).unwrap();
        assert_eq!(cfg["logging"]["enabled"], true);
        settled(&f);
    }
    assert_eq!(ops(&f).matches(" up -d --remove-orphans").count(), 4);
}
