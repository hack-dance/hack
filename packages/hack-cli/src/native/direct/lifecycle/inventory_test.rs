use super::*;
use crate::{
    cli::CLI,
    native::{RuntimeFile, direct::Phase},
    project::Project,
    saved::direct::tests::fixture,
};
use serde_json::Value;
use std::{env, fs, os::unix::fs::PermissionsExt, process::Command, sync::atomic::AtomicUsize};

#[test]
fn fresh_compose_direct_is_visible_outside_the_checkout() {
    const CHILD: &str = "HACK_TEST_COMPOSE_EXTERNAL_INVENTORY";
    const CASE: &str = "native::direct::lifecycle::inventory_test::fresh_compose_direct_is_visible_outside_the_checkout";
    let exe = env::current_exe().unwrap();
    match env::var(CHILD).as_deref() {
        Ok("start") => {
            let root = env::current_dir().unwrap();
            let h = root.parent().unwrap().join("native");
            assert_eq!(env::var_os("HOME").unwrap(), h.as_os_str());
            let cmd = CLI.parse(&["up", "--offline"].map(Into::into)).unwrap();
            let p = Project::select_direct(&cmd).unwrap();
            let native = h.join("fake-runtime");
            let signal = AtomicUsize::new(0);
            let client = Client {
                project: &p,
                branch: None,
                home: &h,
                binary: &native,
                pin: RuntimeFile::executable(&native, true).unwrap().0,
                signal: &signal,
                validate: &|| p.unchanged().then_some(()),
                authority: &|| Some(()),
            };
            let definition = Definition::read(&cmd, &p).unwrap();
            assert!(definition.legacy().is_some());
            let selected = Lifecycle::select(&cmd, &p).unwrap();
            let activity = Intent::select(selected, &cmd, &client, &definition)
                .unwrap()
                .unwrap();
            let local = definition.local_plan(&p).unwrap();
            let mut store = Store::open(&p, &h, None, true).unwrap();
            let request = Request {
                cmd: &cmd,
                exe: &exe,
                client: &client,
                definition: &definition,
                activity: &activity,
                local: Some(&local),
                initial: None,
                build: None,
            };
            let result = request.execute(&mut store, &mut Timings::start().unwrap());
            if h.join("pool").exists() {
                assert!(matches!(result, Some(Outcome::Pool)));
                assert!(store.run().is_none());
                assert_eq!(fs::read_to_string(h.join("calls")).unwrap(), "check\n");
                return;
            }
            let Some(Outcome::Running(active)) = result else {
                panic!("no running reply")
            };
            assert!(active.status.ready());
            assert!(active.local.is_some());
            assert_eq!(store.run().unwrap().direct.phase, Phase::Running);
            assert_eq!(
                fs::read_to_string(h.join("calls"))
                    .unwrap()
                    .lines()
                    .filter(|a| *a == "up")
                    .count(),
                1
            );
            return;
        }
        Ok("observe") => {
            assert_eq!(
                env::current_dir().unwrap().as_os_str(),
                env::var_os("HOME").unwrap()
            );
            let cmd = CLI
                .parse(&["projects", "--observe", "--summary", "--json"].map(Into::into))
                .unwrap();
            assert_eq!(
                crate::projects::observe(&cmd, &exe).unwrap().unwrap(),
                ExitCode::SUCCESS
            );
            return;
        }
        _ => {}
    }
    for scenario in ["ready", "changed", "pool"] {
        let (_base, p, h) = fixture();
        let selected = h.join("preview");
        let registry = selected.join("projects.json");
        fs::write(h.join(scenario), b"").unwrap();
        fs::write(
            p.dir.join("docker-compose.yml"),
            "services:\n  web:\n    image: nginx:1.27-alpine\n",
        )
        .unwrap();
        let native = h.join("fake-runtime");
        fs::write(&native, r#"#!/bin/sh
set -eu
test "$1" = --candidate-root && test "$3" = direct-vmm && test "$4" = project && test "$6" = --json || exit 2
cd "$2"
printf '%s\n' "$5" >>calls
case "$5" in
    check)
        cat >/dev/null
        if test -f pool; then echo '{"eligible":false}'; else echo '{"eligible":true}'; fi ;;
    enroll) cat >/dev/null; echo '{"enrolled":true}' ;;
    up)
        if test -f changed; then
            echo '{"name":"later"}' > ../project/.hack/hack.config.json
        fi
        plan=$(sed -n 's/.*"plan":"\([0-9a-f]*\)".*/\1/p')
        test "$(printf %s "$plan"|wc -c)" -eq 64 || exit 4
        printf '{"phase":"running","boot":"30000000-0000-4000-8000-000000000001","plan":"%s","running":true,"ready":true,"services":["web"],"completed":[],"containers":[{"id":"web","pid":11,"state":"running","exit_code":0,"memory_current_bytes":10}],"forwards":[],"routes":[]}\n' "$plan" ;;
    *) exit 5 ;;
esac
"#).unwrap();
        fs::set_permissions(&native, fs::Permissions::from_mode(0o700)).unwrap();
        let invoke = |op: &str, cwd: &Path| {
            let res = Command::new(&exe)
                .args(["--exact", CASE, "--nocapture"])
                .current_dir(cwd)
                .env_clear()
                .env("HOME", &h)
                .env("PATH", "/usr/bin:/bin")
                .env("HACK_RUNTIME_BACKEND", "native")
                .env("HACK_CANDIDATE_DEFAULT", "native")
                .env("HACK_CANDIDATE_ENTRYPOINT", h.join("hack-next"))
                .env("HACK_CANDIDATE_CLI_HOME", &selected)
                .env("HACK_CANDIDATE_NATIVE_HOME", &h)
                .env("HACK_NATIVE_BINARY", &native)
                .env(CHILD, op)
                .output()
                .unwrap();
            assert!(
                res.status.success() && String::from_utf8_lossy(&res.stdout).contains("1 passed"),
                "step {op} calls {:?} stderr {}",
                fs::read_to_string(h.join("calls")),
                String::from_utf8_lossy(&res.stderr)
            );
            res.stdout
        };
        let observe = || {
            let before = fs::read(&registry).ok();
            let out = invoke("observe", &h);
            assert_eq!(fs::read(&registry).ok(), before);
            let pos = out.iter().position(|b| *b == b'{').unwrap();
            let doc = serde_json::Deserializer::from_slice(&out[pos..])
                .into_iter::<Value>()
                .next()
                .unwrap()
                .unwrap();
            assert_eq!(doc["ok"], true);
            doc["data"]["projects"].as_array().unwrap().clone()
        };
        assert!(observe().is_empty());
        invoke("start", &p.root);
        assert!(!h.join(".hack/projects.json").exists());
        let visible = observe();
        if scenario != "ready" {
            assert!(visible.is_empty(), "{scenario}");
            assert!(!registry.exists());
            continue;
        }
        assert_eq!(
            visible.len(),
            1,
            "ready Compose-file Direct VM missing from external inventory"
        );
        assert_eq!(visible[0]["name"], "project");
        assert_eq!(visible[0]["engine"], "native");
        let registry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let entry = &registry["projects"][0];
        assert_eq!(entry["repoRoot"], p.root.to_str().unwrap());
        assert_eq!(visible[0]["project_id"], entry["id"]);
        assert!(entry.get("autostart").is_none());
    }
}
