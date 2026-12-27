use super::*;
use serde_json::{Value, json};

fn controls(boot: &PoolBoot, request: &[&str]) -> Value {
    let mut child = Command::new("hack-native");
    child.env_clear();
    let args = request
        .iter()
        .map(|arg| (*arg).to_string())
        .collect::<Vec<_>>();
    boot.apply(&mut child, &args);
    let mut result = json!({});
    for (key, value) in child.get_envs() {
        result[key.to_str().unwrap()] = json!(value.unwrap().to_str().unwrap());
    }
    result
}

#[test]
fn pool_controls_only_reach_boot_and_retain_the_exact_reuse_setting() {
    let boot = PoolBoot::parse(
        Some("off".into()),
        Some(" node_modules, !./vendor/ok/ ".into()),
        Some("000000".into()),
    )
    .unwrap();
    assert!(boot.needs_pool(false));
    let expected = json!({
        "HACK_NATIVE_HOT_RELOAD": "off",
        "HACK_NATIVE_HOT_RELOAD_SKIP": "node_modules,!./vendor/ok/",
        "HACK_NATIVE_ADMISSION_REUSE_SECONDS": "000000",
    });
    for request in [
        &["runtime", "up", "--json"][..],
        &["runtime", "up", "--profile", "development"],
    ] {
        assert_eq!(controls(&boot, request), expected);
    }
    for request in [
        &["runtime", "recover", "--json"][..],
        &["runtime", "ensure-image"],
        &["runtime", "status"],
        &["runtime", "update"],
        &["graph", "up"],
        &["direct-vmm", "up"],
    ] {
        assert_eq!(controls(&boot, request), json!({}));
    }
    let empty = PoolBoot::parse(Some(String::new()), None, Some(String::new())).unwrap();
    assert!(empty.is_empty());
    assert!(!empty.needs_pool(false));
    let reuse = PoolBoot::parse(Some("auto".into()), None, Some("600".into())).unwrap();
    assert!(!reuse.is_empty());
    assert!(!reuse.needs_pool(false));
}

fn forwarded(family: &str, raw: Option<&str>) -> Value {
    let mut cmd = Command::new("hack-native");
    cmd.env_clear();
    if let Err(reason) = apply_reclaim(&mut cmd, OsStr::new(family), raw.map(OsStr::new)) {
        return json!(reason);
    }
    let mut result = json!({});
    for (key, value) in cmd.get_envs() {
        result[key.to_str().unwrap()] = json!(value.unwrap().to_str().unwrap());
    }
    result
}

#[test]
fn reclaim_is_opt_in_scoped_to_pool_requests_and_pinned_by_the_owner() {
    for group in ["runtime", "graph"] {
        assert_eq!(forwarded(group, None), json!({}));
        assert_eq!(forwarded(group, Some("")), json!({}));
        assert_eq!(forwarded(group, Some("1")), json!({RECLAIM:"1"}));
        for invalid in ["0", "true", " 1", "1 ", "01"] {
            assert_eq!(forwarded(group, Some(invalid)), json!(INVALID_RECLAIM));
        }
    }
    for group in ["direct-vmm", "project", "runtime-other"] {
        assert_eq!(forwarded(group, Some("1")), json!({}));
        assert_eq!(forwarded(group, Some("0")), json!({}));
    }
    let mut boot = PoolBoot::default();
    assert!(boot.is_empty());
    assert!(
        serde_json::to_value(&boot)
            .unwrap()
            .get("reclaim")
            .is_none()
    );
    boot.reclaim = true;
    assert!(!boot.is_empty());
    assert!(!boot.needs_pool(false));
    assert_eq!(serde_json::to_value(&boot).unwrap()["reclaim"], true);
}

#[test]
fn direct_receives_watcher_settings_only_at_boot() {
    const CHILD: &str = "HACK_TEST_DIRECT_BOOT_SETTINGS";
    const NAME: &str = "native::boot::tests::direct_receives_watcher_settings_only_at_boot";
    let Some(mode) = env::var_os(CHILD) else {
        for (mode, reload) in [("valid", "on"), ("invalid", "true")] {
            let result = Command::new(env::current_exe().unwrap())
                .env_clear()
                .env(CHILD, mode)
                .env(hot_reload::SETTING, reload)
                .env(hot_reload::SKIP_SETTING, "dist, !apps/web/dist")
                .env(admission::REUSE_SETTING, "600")
                .args(["--nocapture", "--exact", NAME])
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && out.contains("1 passed"),
                "{mode}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        return;
    };
    let sent = |action| {
        let mut child = Command::new("hack-native");
        child.env_clear();
        forward_direct(&mut child, action).map(|()| {
            child
                .get_envs()
                .map(|(key, value)| (key.to_owned(), value.unwrap().to_owned()))
                .collect::<Vec<_>>()
        })
    };
    for action in ["check", "enroll", "restart", "ps", "exec", "logs", "down"] {
        assert_eq!(sent(action), Ok(vec![]), "{action}");
    }
    if mode == "invalid" {
        assert_eq!(sent("up"), Err(RELOAD));
        return;
    }
    assert_eq!(
        sent("up"),
        Ok(vec![
            (hot_reload::SETTING.into(), "on".into()),
            (
                hot_reload::SKIP_SETTING.into(),
                "dist,!apps/web/dist".into()
            ),
        ])
    );
    let boot = PoolBoot::read().unwrap();
    assert!(boot.needs_pool(false) && !boot.needs_pool(true));
}

#[test]
fn invalid_controls_are_never_truncated_or_rounded() {
    for value in ["-1", "+1", "1.2", "601", " 12", "12 ", "１２", "0000000"] {
        assert_eq!(
            PoolBoot::parse(None, None, Some(value.into())).err(),
            Some(REUSE)
        );
    }
    assert_eq!(
        PoolBoot::parse(Some(" auto".into()), None, None).err(),
        Some(RELOAD)
    );
    for value in ["../outside", "a,,b", "!", ".git,*", " ", "/x/../y"] {
        assert_eq!(
            PoolBoot::parse(None, Some(value.into()), None).err(),
            Some(SKIP)
        );
    }
    assert_eq!(
        PoolBoot::parse(None, Some(["x"; 65].join(",")), None).err(),
        Some(COUNT)
    );
}

#[test]
#[ignore = "requires the TypeScript CLI sources and pinned Bun"]
fn compare_pool_boot_settings_with_the_typescript_client() {
    use std::process::Stdio;
    let script = r#"
        import { nativePostStartReclaimEnvironment as reclaim } from "./src/backends/native-memory-reclaim.ts";
        import { nativeAdmissionReuseEnvironment as reuse } from "./src/backends/native-admission-reuse.ts";
        import { nativeHotReloadEnvironment as reload } from "./src/backends/native-hot-reload-notice.ts";
        const args = ["runtime", "up"];
        import { parseNativePreparedBase, preparedBaseArguments } from "./src/backends/native-prepared-base.ts";
        import { parseNativeAllowedHosts } from "./src/backends/native-project-network.ts";
        const {cases, requests, selections} = await Bun.stdin.json();
        const out = cases.map(([mode,skip,seconds]) => {
          const env = {HACK_NATIVE_HOT_RELOAD:mode,HACK_NATIVE_HOT_RELOAD_SKIP:skip,HACK_NATIVE_ADMISSION_REUSE_SECONDS:seconds};
          try { return {...reload(args,env), ...reuse(args,env)}; }
          catch (error) { if (error.code !== "E_CONFIG_INVALID") throw error; return error.message; }
        });
        for (const [family, value] of requests) {
            try { out.push(reclaim([family], {HACK_NATIVE_POST_START_RECLAIM: value})); }
            catch (error) { if (error.code !== "E_CONFIG_INVALID") throw error; out.push(error.message); }
        }
        for (const [hosts, mode, store] of selections) {
            try {
                const base = parseNativePreparedBase({HACK_NATIVE_PREPARED_BASE:mode,HACK_NATIVE_PREPARED_BASE_STORE:store});
                out.push([parseNativeAllowedHosts(hosts),preparedBaseArguments(base)]);
            } catch (error) { if (error.code !== "E_CONFIG_INVALID") throw error; out.push(null); }
        }
        process.stdout.write(JSON.stringify(out));
    "#;
    let mut cases = vec![
        ["".to_string(), "".into(), "".into()],
        ["auto".into(), "  .cache, !src/out ".into(), "000000".into()],
        ["on".into(), "\u{feff}cache,./tmp/".into(), "600".into()],
        ["off".into(), ["folder"; 64].join(","), "0".into()],
        ["OFF".into(), "".into(), "".into()],
        ["auto".into(), "nested/../other".into(), "".into()],
        ["on".into(), ["one"; 65].join(","), "1".into()],
        ["auto".into(), "é".repeat(129), "".into()],
    ];
    for bound in ["42", "601", "0.5", "+3", "0000000"] {
        cases.push(["".into(), "".into(), bound.into()]);
    }
    let mut child = Command::new("bun")
        .current_dir(env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .args(["--no-env-file", "-e", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = ["runtime", "graph", "project", "direct-vmm"]
        .into_iter()
        .flat_map(|group| ["", "1", "0", " 1", "1 ", "01", "true"].map(|raw| [group, raw]))
        .collect::<Vec<_>>();
    let selections = [
        ["z.example.org,a.example.org", "off", ""],
        ["one.example.org", "prefer", "/var/bases"],
        ["one.example.org", "require", ""],
        ["one.example.org", "require", "relative"],
        ["one.example.org", "off", "/var/bases"],
        ["one.example.org", "missing", ""],
        ["", "prefer", ""],
        ["Bad.example.org", "off", ""],
        ["one.example.org,one.example.org", "", ""],
        ["one.example.org,*.example.org", "require", ""],
        ["one.local", "require", ""],
        ["192.0.2.1", "off", ""],
    ];
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &json!({"cases": cases, "requests": requests, "selections": selections}),
    )
    .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let expected: Vec<Value> = serde_json::from_slice(&result.stdout).unwrap();
    let offset = cases.len() + requests.len();
    assert_eq!(expected.len(), offset + selections.len());
    for ([list, mode, store], want) in selections.into_iter().zip(&expected[offset..]) {
        let value = Creation::resolve(&Value::Null, |key| {
            Some(match key {
                "HACK_NATIVE_ALLOW_HOSTS" => Some(list.to_owned()),
                "HACK_NATIVE_PREPARED_BASE" => Some(mode.to_owned()),
                "HACK_NATIVE_PREPARED_BASE_STORE" => Some(store.to_owned()),
                _ => None,
            })
        })
        .map(|v| (v.approved, v.base));
        assert_eq!(&json!(value), want, "{list} {mode} {store}");
    }
    for ([family, raw], want) in requests.into_iter().zip(&expected[cases.len()..]) {
        assert_eq!(&forwarded(family, Some(raw)), want, "{family} {raw:?}");
    }
    for ([mode, skip, reuse], expected) in cases.into_iter().zip(expected) {
        let actual = match PoolBoot::parse(Some(mode), Some(skip), Some(reuse)) {
            Ok(boot) => controls(&boot, &["runtime", "up"]),
            Err(reason) => json!(reason),
        };
        assert_eq!(actual, expected);
    }
}

#[test]
fn balloon_setting_reaches_only_direct_vm_requests_unchanged() {
    let sent = |family: &str, raw: Option<&str>| {
        let mut command = Command::new("hack-native");
        command.env_clear();
        apply_balloon(&mut command, OsStr::new(family), raw.map(OsStr::new));
        command
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.unwrap().to_owned()))
            .collect::<Vec<_>>()
    };
    for raw in ["0", "false", "off", "1"] {
        assert_eq!(
            sent("direct-vmm", Some(raw)),
            [("SMOLVM_BALLOON_RECLAIM".into(), raw.into())]
        );
        for family in ["runtime", "graph", "project"] {
            assert_eq!(sent(family, Some(raw)), [], "{family}");
        }
    }
    assert_eq!(sent("direct-vmm", None), []);
}
