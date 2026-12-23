use super::{CLIENTS, Fixture, fixture, reference, run};
use hack_runtime_core::Hex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

// The portable Unix socket limit is shorter than a typical Darwin TMPDIR.
struct Socket(PathBuf);
impl Socket {
    fn new() -> Self {
        let root = Path::new("/tmp").canonicalize().unwrap();
        let path = root.join(format!("hack-mcp-test-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn args(&self, verb: &str) -> String {
        format!(
            "mcp {verb} --all --cli hack --bundle bundle --runtime-directory {}/r",
            self.0.display()
        )
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_dir(self.0.join("r"));
        fs::remove_dir(&self.0).unwrap();
    }
}

fn asset(path: &Path, data: &str, mode: u32) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn bundle(f: &Fixture) {
    let dir = f.path.join("bundle");
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let mut fields = vec![];
    for name in ["adapter", "owner", "backend"] {
        let text = format!("#!/bin/sh\necho {name} > \"$HOME/launched\"\nexit 84\n");
        asset(&dir.join(format!("hack-mcp-{name}")), &text, 0o500);
        let digest = Hex(Sha256::digest(text.as_bytes()));
        fields.push(format!(
            r#""{name}":{{"sha256":"{digest:x}","bytes":{}}}"#,
            text.len()
        ));
    }
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let mut body = format!(
        r#"{{"schemaVersion":1,"startupProtocol":2,"wireProtocol":1,"platform":"{platform}","architecture":"{arch}","files":{{{}}}}}"#,
        fields.join(",")
    );
    let id = Hex(Sha256::digest(body.as_bytes()));
    body.pop();
    asset(
        &dir.join("manifest.json"),
        &format!("{body},\"bundleId\":\"{id:x}\"}}"),
        0o400,
    );
}

#[test]
fn verify_all_files_before_preview_or_runtime_creation() {
    let f = fixture();
    let socket = Socket::new();
    bundle(&f);
    let preview = socket.args("print");
    let install = socket.args("install");
    let run = |args: &str| run(&f, &f.binary, args);
    let (rc, out, err) = run(&preview);
    assert_eq!(rc, 0, "{err}");
    assert_eq!(out.matches("HACK_MCP_COMMAND").count(), 3);
    assert!(!socket.0.join("r").exists());
    assert!(CLIENTS.iter().all(|name| !f.path.join(name).exists()));
    let third = f.path.join("bundle/hack-mcp-backend");
    fs::set_permissions(&third, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run(&install).0, 1);
    asset(&third, "edited", 0o500);
    assert!(run(&install).2.contains("integrity check failed"));
    assert!(!socket.0.join("r").exists());
    assert!(CLIENTS.iter().all(|name| !f.path.join(name).exists()));
}

#[test]
fn selected_bundle_preserves_client_options_and_refuses_to_replace_a_remote_server() {
    let f = fixture();
    let socket = Socket::new();
    bundle(&f);
    let args = socket.args("install");
    let run = || run(&f, &f.binary, &args);
    let claude = f.path.join(".mcp.json");
    let remote = r#"{"mcpServers":{"hack":{"url":"https://example.invalid"}}}"#;
    fs::write(&claude, remote).unwrap();
    fs::create_dir(f.path.join(".codex")).unwrap();
    let file = f.path.join(".codex/config.toml");
    fs::write(&file,"# Header\n[mcp_servers.hack]\ncommand = \"hack\"\ntool_timeout_sec = 10\n[other]\nkey = true\n").unwrap();
    let (rc, _, err) = run();
    assert_eq!(rc, 1, "{err}");
    assert!(err.contains("non-stdio"));
    assert_eq!(fs::read_to_string(&claude).unwrap(), remote);
    let codex = fs::read_to_string(file).unwrap();
    assert!(codex.starts_with("# Header\n[other]\nkey = true\n"));
    let config: toml::Table = toml::from_str(&codex).unwrap();
    assert_eq!(
        config["mcp_servers"]["hack"]["tool_timeout_sec"].as_integer(),
        Some(10)
    );
    fs::write(
        &claude,
        r#"{"mcpServers":{"hack":{"command":"hack","env":{"KEEP":"value"}}}}"#,
    )
    .unwrap();
    let (rc, _, err) = run();
    assert_eq!(rc, 0, "{err}");
    let config: Value = serde_json::from_slice(&fs::read(claude).unwrap()).unwrap();
    assert_eq!(
        config["mcpServers"]["hack"]["env"],
        json!({"KEEP":"value","HACK_MCP_COMMAND":f.binary})
    );
    assert_eq!(run().1.matches("No changes").count(), 3);
    assert_eq!(
        socket.0.join("r").metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn explicit_bundle_preview_and_client_writes_match_typescript() {
    let f = fixture();
    let socket = Socket::new();
    bundle(&f);
    let reference = reference();
    let preview = socket.args("print");
    let expected = run(&f, &reference, &preview);
    assert_eq!(expected.0, 0);
    assert_eq!(expected, run(&f, &f.binary, &preview));
    assert!(!socket.0.join("r").exists());
    let collect = |name: &str, binary: &Path| {
        let dir = f.path.join(name);
        fs::create_dir(&dir).unwrap();
        let install = format!("{} --path {name}", socket.args("install"));
        for _ in 0..2 {
            let (rc, _, err) = run(&f, binary, &install);
            assert_eq!(rc, 0, "{err}");
        }
        CLIENTS.map(|file| fs::read_to_string(dir.join(file)).unwrap())
    };
    assert_eq!(collect("first", &reference), collect("second", &f.binary));
}
