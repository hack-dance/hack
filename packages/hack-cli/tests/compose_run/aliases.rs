//! Exercise the commands and the generated file using the same checkout.
//! A compatibility stub makes an unexpected transfer visible.
use super::{
    Fixture,
    branch::linked,
    calls, cmd,
    internal::{project, stored},
    setup,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

fn manage(f: &Fixture, root: &Path, args: &[&str]) -> Command {
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .args(["internal", "extra-hosts"])
        .args(args)
        .args(["--path", &format!(" {} ", root.display())]);
    c
}

fn map(root: &Path, text: &str) -> PathBuf {
    let dir = root.join(".hack/.internal");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("extra-hosts.json");
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

#[test]
fn edits_are_private_idempotent_and_do_not_copy_project_settings() {
    let f = setup();
    let root = &f.path;
    let nested = root.join("subdir");
    fs::create_dir(&nested).unwrap();
    fs::write(
        root.join(".hack/hack.config.json"),
        r#"{"internal":{"extra_hosts":{"static.test":"host-gateway"}}}"#,
    )
    .unwrap();
    let dir = root.join(".hack/.internal");
    let list = manage(&f, &nested, &["list"]).output().unwrap();
    assert_eq!(list.stdout, b"{}\n");
    let miss = manage(&f, &nested, &["unset", "static.test"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(1));
    assert_eq!(
        miss.stderr,
        b"WARN: No internal extra_hosts entry for static.test\n"
    );
    assert!(!dir.exists());
    let set = || {
        manage(&f, &nested, &["set", "  dev.test ", " ::1 "])
            .output()
            .unwrap()
    };
    let first = set();
    assert!(first.status.success(), "{first:?}");
    assert_eq!(first.stdout,b"Set internal extra_hosts: dev.test -> ::1\nNext: run `hack restart` (or `hack up`) to apply.\n");
    assert!(first.stderr.is_empty());
    let path = dir.join("extra-hosts.json");
    let before = path.metadata().unwrap();
    assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
    assert_eq!(before.mode() & 0o777, 0o600);
    assert_eq!(fs::read(&path).unwrap(), b"{\n  \"dev.test\": \"::1\"\n}\n");
    assert!(set().status.success());
    assert_eq!(path.metadata().unwrap().ino(), before.ino());
    assert_eq!(
        path.metadata().unwrap().modified().unwrap(),
        before.modified().unwrap()
    );
    let removed = manage(&f, root, &["unset", " dev.test "])
        .env("HACK_LOGGER", " Plain ")
        .output()
        .unwrap();
    assert!(removed.status.success() && removed.stdout.is_empty());
    assert_eq!(removed.stderr,b"SUCCESS: Removed internal extra_hosts: dev.test\nINFO: Next: run `hack restart` (or `hack up`) to apply.\n");
    assert_eq!(fs::read(&path).unwrap(), b"{}\n");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    assert!(!root.join("calls").exists() && !root.join("transfers").exists());
}

#[test]
fn listing_and_edits_match_the_javascript_order_after_trimming() {
    let f = setup();
    let path = map(
        &f.path,
        r#"{" b ":" one ","0":"zero","7":"seven","z":null,"3":"three","02":"two","a":"after","b":"new"}"#,
    );
    let out = manage(&f, &f.path, &["list"]).output().unwrap();
    assert_eq!(out.stdout,b"{\n  \"0\": \"zero\",\n  \"3\": \"three\",\n  \"7\": \"seven\",\n  \"b\": \"new\",\n  \"02\": \"two\",\n  \"a\": \"after\"\n}\n");
    let set = manage(&f, &f.path, &["set", "2", "new"]).output().unwrap();
    assert!(set.status.success(), "{set:?}");
    let text = fs::read_to_string(path).unwrap();
    assert!(text.starts_with("{\n  \"0\": \"zero\",\n  \"2\": \"new\",\n  \"3\": \"three\","));
    assert!(text.contains("\"b\": \"new\",\n  \"z\": null,"));
}

#[test]
fn a_linked_checkout_hides_an_alias_across_primary_edits_and_reports_the_winning_file() {
    let f = setup();
    let root = linked(&f);
    let parent = map(
        &f.path,
        r#"{"one.test":"one","two.test":"two","three.test":"three"}"#,
    );
    let local = root.join(".hack/.internal/extra-hosts.json");
    let update = |args: &[&str]| {
        let out = manage(&f, &root, args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    update(&["unset", "one.test"]);
    update(&["set", "two.test", "checkout"]);
    update(&["set", "four.test", "first"]);
    update(&["unset", "four.test"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&local).unwrap()).unwrap(),
        json!({"one.test":null,"two.test":"checkout","four.test":null})
    );
    let later = r#"{"one.test":"changed","two.test":"changed","three.test":"changed","four.test":"changed"}"#;
    fs::write(&parent, later).unwrap();
    let list = manage(&f, &root, &["list", "--origins"]).output().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&list.stdout).unwrap(),
        json!({"hosts":{"three.test":"changed","two.test":"checkout"},"origins":{"three.test":parent,"two.test":local}})
    );
    for (key, value) in [
        ("HACK_WORKTREE_INHERIT_LOCAL", "off"),
        ("CI", "true"),
        ("HACK_EXECUTION_MODE", "slim"),
    ] {
        let out = manage(&f, &root, &["list"])
            .env(key, value)
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"{\n  \"two.test\": \"checkout\"\n}\n", "{key}");
    }
    fs::write(
        root.join(".hack/hack.config.json"),
        r#"{"worktree":{"inherit_local":false}}"#,
    )
    .unwrap();
    update(&["unset", "two.test"]);
    assert!(!fs::read_to_string(local).unwrap().contains("two.test"));
    assert_eq!(fs::read_to_string(parent).unwrap(), later);
    assert!(!f.path.join("transfers").exists() && !f.path.join("calls").exists());
}

#[test]
fn set_uses_only_the_local_map_but_a_bad_inherited_source_cannot_be_ignored_by_list_or_unset() {
    let f = setup();
    let root = linked(&f);
    let primary = map(&f.path, "[1]");
    let original = manage(&f, &root, &["set", "example.test", "host-gateway"])
        .output()
        .unwrap();
    assert!(original.status.success(), "{original:?}");
    let path = root.join(".hack/.internal/extra-hosts.json");
    let before = fs::read(&path).unwrap();
    for args in [&["list"][..], &["unset", "example.test"]] {
        let result = manage(&f, &root, args).output().unwrap();
        assert_eq!(result.status.code(), Some(42), "{result:?}");
    }
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(fs::read(primary).unwrap(), b"[1]");
}

#[test]
fn invalid_or_redirected_maps_defer_before_ownership_and_leave_the_original_alone() {
    for text in [
        "{",
        "[]",
        r#"{"bad":23}"#,
        r#"{" ":"ok"}"#,
        r#"{"bad":" "}"#,
        "link",
        "directory",
        "public",
        "native",
    ] {
        let f = setup();
        let path = map(&f.path, text);
        let target = f.path.join("outside");
        fs::write(&target, b"{}").unwrap();
        match text {
            "link" | "directory" => {
                fs::remove_file(&path).unwrap();
                if text == "link" {
                    symlink(&target, &path).unwrap();
                } else {
                    fs::create_dir(&path).unwrap();
                }
            }
            "public" => {
                fs::write(&path, "{}").unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            }
            "native" => {
                fs::write(&path, "{}").unwrap();
                fs::write(f.path.join(".hack/hack.project.json"), "{}").unwrap();
            }
            _ => {}
        }
        let before = fs::read(&path).ok();
        let set = manage(&f, &f.path, &["set", "foo.test", "host-gateway"])
            .output()
            .unwrap();
        assert_eq!(set.status.code(), Some(42), "{text}: {set:?}");
        if text != "public" {
            let out = cmd(&f, "0")
                .args(["--branch", "copy", "api"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(42), "{text}: {out:?}");
            assert!(out.stdout.is_empty() && out.stderr.is_empty());
        }
        assert_eq!(fs::read(path).ok(), before);
        assert_eq!(fs::read(target).unwrap(), b"{}");
        assert!(!f.path.join(".hack/.branch").exists());
        assert!(!f.path.join(".hack/.internal/branch-usage.json").exists());
        assert!(!f.path.join("calls").exists());
    }
}

#[test]
fn managed_aliases_replace_routes_in_place_but_a_hidden_alias_leaves_the_route_visible() {
    let f = project();
    fs::write(f.path.join(".hack/hack.config.json"), r#"{"internal":{"tls":false,"extra_hosts":{" z.test ":" host-gateway ","api.shop.hack":"192.0.2.8","a.test":"192.0.2.10","outside.test":"192.0.2.20","ignored":2," ":"ignored"}}}"#).unwrap();
    let local = map(
        &f.path,
        r#"{"outside.test":null,"a.test":"::1","b.test":"2001:db8::42","last.test":"host-gateway"}"#,
    );
    let before = fs::read(&local).unwrap();
    let out = cmd(&f, "0")
        .env("HACK_COREDNS_IP", "192.0.2.2")
        .env("HACK_CADDY_IP", "192.0.2.3")
        .arg("api")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = fs::read_to_string(stored(&f, "@base")).unwrap();
    assert!(text.contains("      &extra_hosts\n      api.shop.hack: 192.0.2.8\n      outside.test: 192.0.2.3\n      shop.hack.local: 192.0.2.3\n      z.test: host-gateway\n      a.test: \"::1\"\n      b.test: 2001:db8::42\n      last.test: host-gateway\n"),"{text}");
    assert_eq!(text.matches("*extra_hosts").count(), 2);
    assert!(!text.contains("ignored"));
    assert_eq!(fs::read(local).unwrap(), before);
    calls(&f, "ps\nrun\n");
}

#[test]
fn alias_only_override_demonstrates_primary_then_config_then_checkout_without_copying_the_map() {
    let f = setup();
    let root = linked(&f);
    let parent = map(
        &f.path,
        r#"{"z.test":"primary","a.test":"primary","c.test":"primary","hide.test":"primary"}"#,
    );
    let local = map(
        &root,
        r#"{"c.test":"local","hide.test":null,"other.test":"local"}"#,
    );
    let original = (fs::read(&parent).unwrap(), fs::read(&local).unwrap());
    for inherit in [true, false] {
        fs::write(root.join(".hack/hack.config.json"),
            format!(r#"{{"dev_host":"shop.hack.local","worktree":{{"inherit_local":{inherit}}},"internal":{{"dns":false,"tls":false,"extra_hosts":{{"a.test":"static","c.test":"static","hide.test":"static","first.test":"static"}}}}}}"#)).unwrap();
        let out = cmd(&f, "0")
            .current_dir(&root)
            .env("HOME", &root)
            .env("RUN_BRANCH", "feature-copy")
            .arg("api")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let args = fs::read_to_string(root.join("args")).unwrap();
        let path = args
            .split('\0')
            .find(|arg| arg.ends_with("/feature-copy.yml"))
            .unwrap();
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text.contains("z.test: primary"), inherit);
        assert!(
            !text.contains("hide.test") && !text.contains("dns:") && !text.contains("volumes:")
        );
        assert!(text.contains("      a.test: static\n      c.test: local\n      first.test: static\n      other.test: local\n"),"{text}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("Linked worktree detected"));
    }
    assert_eq!(
        (fs::read(parent).unwrap(), fs::read(local).unwrap()),
        original
    );
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "ps\nrun\nps\nrun\n"
    );
}

#[test]
fn reordering_an_alias_during_the_probe_stops_before_launch_even_with_identical_values() {
    let f = setup();
    map(
        &f.path,
        r#"{"first":"host-gateway","second":"host-gateway"}"#,
    );
    let out = cmd(&f, "aliases").arg("api").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_COMPOSE_FAILED"));
    calls(&f, "ps\n");
}

#[test]
fn a_primary_change_during_the_probe_cannot_run_or_replay_the_linked_request() {
    let f = setup();
    let root = linked(&f);
    map(&f.path, r#"{"inherited.test":"host-gateway"}"#);
    let out = cmd(&f, "inherited")
        .current_dir(&root)
        .env("HOME", &root)
        .env("RUN_BRANCH", "feature-copy")
        .arg("api")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_COMPOSE_FAILED"));
    assert!(!root.join("transfers").exists());
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ps\n");
}
