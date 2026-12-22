//! Test the one-off's internal override without contacting a daemon or
//! reading trust material from the host. The Docker fixture counts requests.
use super::{Fixture, args, calls, cmd, setup};
use serde_yaml_ng::Value;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
    process::Command,
};

const CONFIG: &str = r#"{"name":"shop","dev_host":"shop.hack.local"}"#;
const PROJECT: &str = r#"name: shop
services:
  worker:
    image: scratch
    networks: [work]
  api:
    image: scratch
    networks:
      hack-dev: {}
    labels:
      caddy: api.shop.hack, outside.test, shop.hack.local, api.shop.hack, api.shop.hack:8443
      caddy_2: admin.shop.hack
  jobs:
    image: scratch
    networks: [work, hack-dev]
"#;

pub(super) fn project() -> Fixture {
    let f = setup();
    fs::write(f.path.join(".hack/hack.config.json"), CONFIG).unwrap();
    fs::write(f.path.join(".hack/docker-compose.yml"), PROJECT).unwrap();
    f
}

fn routed(f: &Fixture, status: &str) -> Command {
    let mut c = cmd(f, status);
    c.env("HACK_COREDNS_IP", " 192.0.2.2 ")
        .env("HACK_CADDY_IP", "192.0.2.3");
    c
}

pub(super) fn trust(f: &Fixture, both: bool) -> PathBuf {
    let pki = f.path.join("state/caddy/pki");
    fs::create_dir_all(&pki).unwrap();
    for name in ["caddy-local-authority.crt", "caddy-host-trust-bundle.pem"] {
        let file = pki.join(name);
        fs::write(&file, "synthetic public export").unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        if !both {
            break;
        }
    }
    pki
}

pub(super) fn stored(f: &Fixture, slug: &str) -> PathBuf {
    let files = args(f);
    let entries = files
        .windows(2)
        .filter(|w| w[0] == "-f")
        .map(|w| PathBuf::from(&w[1]))
        .collect::<Vec<_>>();
    let path = entries
        .iter()
        .find(|p| p.starts_with(f.path.join("state/compose-overrides")))
        .unwrap();
    assert_eq!(
        path.file_name().unwrap().to_str().unwrap(),
        format!("{slug}.yml")
    );
    let parent = path.parent().unwrap();
    assert_eq!(parent.metadata().unwrap().mode() & 0o777, 0o700);
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
    path.clone()
}

#[test]
fn defaults_warn_once_without_a_stack_or_public_ca_and_do_not_create_a_store() {
    let f = project();
    let out = cmd(&f, "27").arg("api").output().unwrap();
    assert_eq!(out.status.code(), Some(27), "{out:?}");
    assert_eq!(out.stdout, b"ran\0");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches("WARN: ").count(), 3);
    assert_eq!(stderr.matches("Publish a service port").count(), 1);
    assert!(stderr.starts_with("WARN: CoreDNS is not reachable"));
    assert!(stderr.contains("\nWARN: Caddy is not reachable"));
    assert!(stderr.contains("\nWARN: Caddy Local CA cert not found"));
    assert!(stderr.ends_with("child stderr\n"));
    assert!(!f.path.join("state/compose-overrides").exists());
    calls(&f, "ps\nrun\n");
}

#[test]
fn explicit_addresses_qualify_branch_hosts_and_scope_dns_to_the_ingress_network() {
    let f = project();
    let pki = trust(&f, true);
    fs::write(
        f.path.join("state/caddy/docker-compose.yml"),
        "services: {}\n",
    )
    .unwrap();
    let mut prior = None;
    for _ in 0..2 {
        let out = routed(&f, "9")
            .env("RUN_BRANCH", "copy")
            .args(["--branch", "copy", "api"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(9), "{out:?}");
        assert_eq!(out.stderr, b"child stderr\n");
        let path = stored(&f, "copy");
        let inode = path.metadata().unwrap().ino();
        assert_eq!(*prior.get_or_insert(inode), inode);
        let dir = f.path.join(".hack");
        let files = args(&f)
            .windows(2)
            .filter(|w| w[0] == "-f")
            .map(|w| PathBuf::from(&w[1]))
            .collect::<Vec<_>>();
        assert_eq!(
            files,
            [
                dir.join("docker-compose.yml"),
                dir.join(".branch/compose.copy.override.yml"),
                path.clone(),
                dir.join(".branch/compose.copy.runtime.override.yml")
            ]
        );
        let text = fs::read_to_string(path).unwrap();
        assert!(text.starts_with("services:\n  api:\n"));
        assert!(!text.contains("synthetic public export"));
        let doc: Value = serde_yaml_ng::from_str(&text).unwrap();
        for name in ["api", "jobs", "worker"] {
            let service = &doc["services"][name];
            if name == "worker" {
                assert!(service.get("dns").is_none());
            } else {
                assert_eq!(service["dns"][0], "192.0.2.2");
            }
            let hosts = &service["extra_hosts"];
            assert_eq!(hosts.as_mapping().unwrap().len(), 2);
            assert_eq!(hosts["api.copy.shop.hack"], "192.0.2.3");
            assert_eq!(hosts["copy.shop.hack.local"], "192.0.2.3");
            let mounts = &service["volumes"];
            assert_eq!(
                mounts[0].as_str().unwrap(),
                format!(
                    "{}/caddy-local-authority.crt:/etc/hack/ca/caddy-local-authority.crt:ro",
                    pki.display()
                )
            );
            assert_eq!(
                mounts[1].as_str().unwrap(),
                format!(
                    "{}/caddy-host-trust-bundle.pem:/etc/hack/ca/trust-bundle.pem:ro",
                    pki.display()
                )
            );
            let env = &service["environment"];
            assert_eq!(
                env["NODE_EXTRA_CA_CERTS"],
                "/etc/hack/ca/caddy-local-authority.crt"
            );
            assert_eq!(env["SSL_CERT_FILE"], "/etc/hack/ca/trust-bundle.pem");
            assert_eq!(env.as_mapping().unwrap().len(), 7);
        }
    }
    calls(&f, "ps\nrun\nps\nrun\n");
}

#[test]
fn a_local_ca_without_a_bundle_never_replaces_public_roots() {
    let f = project();
    trust(&f, false);
    let out = cmd(&f, "0")
        .env("HACK_COREDNS_IP", "192.0.2.2")
        .arg("api")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches("WARN: ").count(), 2);
    assert!(stderr.contains("Caddy is not reachable"));
    assert!(stderr.contains("Publish a service port"));
    assert!(stderr.contains("Combined trust bundle not found"));
    let body = fs::read_to_string(stored(&f, "@base")).unwrap();
    assert!(!body.contains("SSL_CERT_FILE") && !body.contains("extra_hosts"));
    assert_eq!(body.matches("NODE_EXTRA_CA_CERTS:").count(), 3);
    assert_eq!(body.matches("HACK_LOCAL_CA_CERT:").count(), 3);
    calls(&f, "ps\nrun\n");
}

#[test]
fn a_dns_only_override_keeps_services_outside_the_ingress_network_empty() {
    let f = project();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"internal":{"tls":false}}"#,
    )
    .unwrap();
    let out = cmd(&f, "0")
        .env("HACK_COREDNS_IP", "192.0.2.2")
        .arg("api")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        fs::read_to_string(stored(&f, "@base")).unwrap(),
        "services:\n  api:\n    dns:\n      - 192.0.2.2\n  jobs:\n    dns:\n      - 192.0.2.2\n  worker: {}\n"
    );
    calls(&f, "ps\nrun\n");
}

#[test]
fn changed_inputs_or_a_replaced_store_during_ps_stop_before_dispatch() {
    for mode in ["pki-change", "internal", "replace-store", "stack-installed"] {
        let f = project();
        trust(&f, true);
        let out = cmd(&f, mode).arg("api").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{mode} {out:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("E_COMPOSE_FAILED"));
        calls(&f, "ps\n");
    }
}

#[test]
fn uncertain_stack_export_and_store_state_defer_before_usage_or_warnings() {
    for case in ["stack", "mode", "symlink", "store", "invalid"] {
        let f = project();
        let pki = trust(&f, true);
        let cert = pki.join("caddy-local-authority.crt");
        let outside = f.path.join("outside");
        fs::create_dir(&outside).unwrap();
        let mut c = cmd(&f, "0");
        match case {
            "stack" => symlink(&outside, f.path.join("state/caddy/docker-compose.yml")).unwrap(),
            "mode" => fs::set_permissions(&cert, fs::Permissions::from_mode(0o600)).unwrap(),
            "symlink" => {
                fs::rename(&cert, pki.join("other")).unwrap();
                symlink("other", &cert).unwrap();
            }
            "store" => symlink(&outside, f.path.join("state/compose-overrides")).unwrap(),
            _ => {
                c.env("HACK_CADDY_IP", "invalid");
            }
        }
        let out = c.args(["--branch", "copy", "api"]).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{case} {out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert!(!f.path.join(".hack/.internal").exists());
        assert!(!f.path.join(".hack/.branch").exists());
        assert!(!f.path.join("calls").exists());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        if case == "mode" {
            assert_eq!(cert.metadata().unwrap().mode() & 0o777, 0o600);
        }
    }
}
