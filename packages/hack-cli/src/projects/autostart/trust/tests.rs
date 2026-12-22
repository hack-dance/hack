use super::*;
use serde_json::json;
use std::os::unix::{
    fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink},
    net::UnixListener,
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(crate::process::uuid().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn mode(path: &Path, perms: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(perms)).unwrap();
}

#[test]
fn trust_follows_links_before_parent_traversal_and_checks_missing_targets() {
    let f = Fixture::new();
    let p = &f.0;
    fs::create_dir_all(p.join("safe/dir")).unwrap();
    fs::create_dir(p.join("bin")).unwrap();
    symlink("../safe/dir", p.join("bin/dir")).unwrap();
    symlink("dir/../future", p.join("bin/tool")).unwrap();
    let signal = AtomicUsize::new(0);
    let check = || Tree::new(&signal, true).programs(p.join("bin").to_str().unwrap());
    assert!(check().is_some());
    mode(&p.join("safe"), 0o1777);
    assert!(check().is_none());
    mode(&p.join("safe"), 0o700);
    fs::write(p.join("safe/future"), "").unwrap();
    mode(&p.join("safe/future"), 0o662);
    assert!(check().is_none());
    mode(&p.join("safe/future"), 0o700);
    assert!(check().is_some());
    symlink("cycle", p.join("bin/cycle")).unwrap();
    assert!(check().is_none());
}

#[test]
fn selection_rejects_custom_plugins_remote_contexts_and_redirected_socket_parents() {
    let f = Fixture::new();
    let p = &f.0;
    let signal = AtomicUsize::new(0);
    // A missing socket is eligible only below a protected directory.
    // macOS /var/run can be group-writable by daemon, so never assume
    // that path is a positive control.
    let name = crate::process::uuid().unwrap();
    let default = format!("unix:///usr/{name}");
    if let Ok(dir) = fs::metadata("/var/run")
        && !Tree::new(&signal, true).tight(&dir)
    {
        assert!(docker(p, &signal, &[], &format!("unix:///var/run/{name}")).is_none());
    }
    let check = || docker(p, &signal, &[], &default);
    let root = p.join(".docker");
    let config = root.join("config.json");
    fs::create_dir(&root).unwrap();
    assert!(check().is_some());
    fs::write(&config, r#"{"cliPluginsExtraDirs":[]}"#).unwrap();
    assert!(check().is_none());
    fs::write(&config, r#"{"currentContext":"local"}"#).unwrap();
    assert!(check().is_none());
    let ctx = root.join("contexts/meta").join(format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(b"local"))
    ));
    fs::create_dir_all(&ctx).unwrap();
    let choose = |endpoint: &str| {
        fs::write(
            ctx.join("meta.json"),
            json!({"Endpoints":{"docker":{"Host":endpoint}}}).to_string(),
        )
        .unwrap()
    };
    choose("tcp://invalid");
    assert!(check().is_none());
    choose(&default);
    assert!(check().is_some());
    fs::create_dir(p.join("private")).unwrap();
    symlink("private", p.join("run")).unwrap();
    choose(&format!("unix://{}/run/socket", p.display()));
    mode(&p.join("private"), 0o1777);
    assert!(check().is_none());
    mode(&p.join("private"), 0o700);
    fs::write(p.join("private/socket"), "").unwrap();
    assert!(check().is_none());
    fs::remove_file(p.join("private/socket")).unwrap();
    // A socket can grant group access. Its containing directory cannot.
    if p.as_os_str().len() + 16 < 100 {
        let _socket = UnixListener::bind(p.join("private/socket")).unwrap();
        mode(&p.join("private/socket"), 0o660);
        let protected = p
            .ancestors()
            .all(|path| path.metadata().unwrap().mode() & 0o022 == 0);
        assert_eq!(check().is_some(), protected);
    }
    choose(&default);
    assert!(check().is_some());
    fs::create_dir(root.join("cli-plugins")).unwrap();
    symlink("..", root.join("cli-plugins/cycle")).unwrap();
    assert!(check().is_none());
}

#[test]
fn match_login_time_and_do_not_substitute_a_session_uuid() {
    assert_eq!(
        parse_boot("{ sec = 1733834971, usec = 0521 } ignored").as_deref(),
        Some("1733834971:0521")
    );
    assert_eq!(parse_boot("sec = invalid, usec = 1"), None);
    assert_eq!(parse_boot("sec = 1, usec = }"), None);
}
