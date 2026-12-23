//! Registry acquisition tests against an in-process fake OCI distribution registry on
//! loopback. The fake registry is admitted only through an explicit `http://` local
//! registry opt-in; no test reaches a public registry, the user's Docker configuration,
//! a credential store or a runtime.
use super::*;

#[test]
fn build_admission_rechecks_stored_proof_without_the_registry() {
    let mut resolved = test_manifest_resolution();
    let (selection, requests) = count_requests(|| {
        resolved.proof.verified_build_base(
            &resolved.pinned_reference,
            ImagePolicy::default().archive_limit,
        )
    });
    let selection = selection.unwrap();
    assert_eq!(requests, 0);
    assert_eq!(selection.source_digest, resolved.source_digest);
    assert_eq!(selection.image_id, resolved.image_id);
    assert_eq!(
        resolved
            .proof
            .verified_build_base(&resolved.pinned_reference, 1)
            .unwrap_err()
            .code,
        "native_build_base_image"
    );
    resolved.proof.config.push(' ');
    assert!(
        resolved
            .proof
            .verified_build_base(
                &resolved.pinned_reference,
                ImagePolicy::default().archive_limit
            )
            .is_err()
    );
}
use crate::provider::image_load::tests::{Layer, compress};
use crate::provider::image_policy::LocalRegistry;
use crate::provider::registry_credentials::tests::DockerFixture;
use crate::provider::test_socket::closing_loopback_tcp;
use base64::Engine as _;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    net::{IpAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
    thread::JoinHandle,
};

const REPOSITORY: &str = "team/sub/app";
const USER: &str = "fixture-user";
const PASSWORD: &str = "fixture-password";

#[derive(Clone, Debug)]
struct Request {
    method: String,
    path: String,
    authorization: Option<String>,
    body: String,
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Send only this many body bytes (after the full `Content-Length`), then close.
    cut: Option<usize>,
    /// Retain the connection until fixture teardown without blocking later requests.
    hold_open: bool,
}

impl Reply {
    fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
            cut: None,
            hold_open: false,
        }
    }
    fn cut(mut self, bytes: usize) -> Self {
        self.cut = Some(bytes);
        self
    }
    fn before_headers() -> Self {
        Self::new(0, [])
    }
    fn stall(mut self) -> Self {
        self.hold_open = true;
        self
    }
    fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Auth {
    None,
    /// Bearer realm on the registry origin; anonymous tokens cannot pull.
    Bearer,
    /// Basic authentication on every registry request.
    Basic,
}

#[derive(Clone)]
struct Content {
    manifests: BTreeMap<String, (String, Vec<u8>)>,
    blobs: BTreeMap<String, Vec<u8>>,
    tag: String,
    index_digest: String,
    manifest_digest: String,
    config_digest: String,
    layer_digests: Vec<String>,
}

fn descriptor(media_type: &str, bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({"mediaType": media_type, "digest": digest(bytes), "size": bytes.len()})
}

/// One multi-platform image: a zstd and a gzip layer for Linux ARM64, a decoy AMD64
/// manifest and an attestation-style entry, indexed under tag `v1`.
fn content() -> Content {
    let payloads: Vec<Vec<u8>> = vec![
        (0..40_000_u32).map(|n| (n % 241) as u8).collect(),
        (0..30_000_u32).map(|n| (n % 13) as u8).collect(),
    ];
    let layers = [
        (
            "application/vnd.oci.image.layer.v1.tar+zstd",
            compress(Layer::Zstd, &payloads[0]),
        ),
        (
            "application/vnd.docker.image.rootfs.diff.tar.gzip",
            compress(Layer::Gzip, &payloads[1]),
        ),
    ];
    let config = serde_json::to_vec(&serde_json::json!({
        "architecture": "arm64", "os": "linux",
        "rootfs": {"type": "layers", "diff_ids": payloads.iter().map(|p| digest(p)).collect::<Vec<_>>()}
    }))
    .unwrap();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": descriptor("application/vnd.oci.image.config.v1+json", &config),
        "layers": layers.iter().map(|(t, b)| descriptor(t, b)).collect::<Vec<_>>(),
    }))
    .unwrap();
    let decoy = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": descriptor("application/vnd.oci.image.config.v1+json", b"{}"),
        "layers": [descriptor("application/vnd.oci.image.layer.v1.tar+gzip", b"decoy")],
    }))
    .unwrap();
    let entry = |bytes: &[u8], architecture: &str| {
        let mut value = descriptor("application/vnd.oci.image.manifest.v1+json", bytes);
        value["platform"] = serde_json::json!({"os": if architecture == "unknown" {"unknown"} else {"linux"}, "architecture": architecture});
        value
    };
    let index = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [entry(&decoy, "amd64"), entry(&manifest, "arm64"), entry(&decoy, "unknown")],
    }))
    .unwrap();
    let mut content = Content {
        manifests: BTreeMap::new(),
        blobs: BTreeMap::new(),
        tag: "v1".into(),
        index_digest: digest(&index),
        manifest_digest: digest(&manifest),
        config_digest: digest(&config),
        layer_digests: layers.iter().map(|(_, b)| digest(b)).collect(),
    };
    for (media_type, bytes) in [
        ("application/vnd.oci.image.index.v1+json", index),
        ("application/vnd.oci.image.manifest.v1+json", manifest),
        ("application/vnd.oci.image.manifest.v1+json", decoy),
    ] {
        content
            .manifests
            .insert(digest(&bytes), (media_type.into(), bytes));
    }
    content.blobs.insert(digest(&config), config);
    for (_, bytes) in layers {
        content.blobs.insert(digest(&bytes), bytes);
    }
    content
}

struct Registry {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let (mut authorization, mut length) = (None, 0_usize);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        match name.to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value.trim().to_owned()),
            "content-length" => length = value.trim().parse().ok()?,
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        authorization,
        body: String::from_utf8(body).ok()?,
    })
}

/// A fake server's reply to one request, given the server's own port.
type Handler = Box<dyn Fn(&Request, u16) -> Reply + Send>;

impl Registry {
    fn start(content: Content, auth: Auth, tamper: bool) -> Self {
        Self::serve(Box::new(move |request, port| {
            respond(&content, auth, tamper, port, request)
        }))
    }

    fn serve(handler: Handler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_log, thread_stop) = (log.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut stalled = Vec::new();
            for stream in listener.incoming() {
                if thread_stop.load(AtomicOrdering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { continue };
                let Some(request) = read_request(&stream) else {
                    continue;
                };
                thread_log.lock().unwrap().push(request.clone());
                let reply = handler(&request, port);
                if reply.status != 0 {
                    let mut head = format!(
                        "HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n",
                        reply.status,
                        reply.body.len()
                    );
                    for (name, value) in &reply.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    head.push_str("\r\n");
                    let sent = reply.cut.unwrap_or(reply.body.len()).min(reply.body.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&reply.body[..sent]);
                }
                if reply.hold_open {
                    stalled.push(stream);
                }
            }
        });
        Self {
            port,
            log,
            stop,
            thread: Some(thread),
        }
    }

    fn domain(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn origin(&self) -> String {
        format!("http://{}", self.domain())
    }

    fn policy(&self, docker: &DockerFixture) -> ImagePolicy {
        loopback_policy(self.port, docker)
    }

    fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }
}

fn loopback_policy(port: u16, docker: &DockerFixture) -> ImagePolicy {
    ImagePolicy {
        local_registries: vec![LocalRegistry {
            domain: format!("127.0.0.1:{port}"),
            plain_http: true,
        }],
        ..docker.policy()
    }
}

fn loopback_fetch(port: u16, policy: &ImagePolicy) -> Fetch<'_> {
    let named = named(&format!("127.0.0.1:{port}/{REPOSITORY}:latest")).unwrap();
    let registry = super::registry(&named, policy).unwrap();
    Fetch::new(&registry, REPOSITORY, policy).unwrap()
}

impl Drop for Registry {
    fn drop(&mut self) {
        self.stop.store(true, AtomicOrdering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn basic_value() -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))
    )
}

fn respond(content: &Content, auth: Auth, tamper: bool, port: u16, request: &Request) -> Reply {
    let authorization = request.authorization.as_deref();
    if request.path.starts_with("/token") {
        // Anonymous tokens are issued but cannot pull; credentials earn a pull token.
        return match authorization {
            None => Reply::new(200, r#"{"token":"anonymous-token"}"#),
            Some(value) if value == basic_value() => {
                Reply::new(200, r#"{"access_token":"pull-token"}"#)
            }
            Some(_) => Reply::new(401, "{}"),
        };
    }
    let authorized = match auth {
        Auth::None => true,
        Auth::Bearer => authorization == Some("Bearer pull-token"),
        Auth::Basic => authorization == Some(basic_value().as_str()),
    };
    if !authorized && !request.path.starts_with("/storage/") {
        let challenge = match auth {
            Auth::Bearer => format!(
                r#"Bearer realm="http://127.0.0.1:{port}/token",service="fixture-registry",scope="repository:{REPOSITORY}:pull""#
            ),
            _ => r#"Basic realm="fixture""#.to_owned(),
        };
        return Reply::new(401, "{}").header("WWW-Authenticate", challenge);
    }
    let prefix = format!("/v2/{REPOSITORY}/");
    if let Some(reference) = request
        .path
        .strip_prefix(&prefix)
        .and_then(|p| p.strip_prefix("manifests/"))
    {
        let key = if reference == content.tag {
            content.index_digest.as_str()
        } else {
            reference
        };
        return match content.manifests.get(key) {
            Some((media_type, bytes)) => {
                Reply::new(200, bytes.clone()).header("Content-Type", media_type.clone())
            }
            None => Reply::new(404, "{}"),
        };
    }
    if let Some(blob) = request
        .path
        .strip_prefix(&prefix)
        .and_then(|p| p.strip_prefix("blobs/"))
    {
        // Layers are served through a same-origin storage redirect, as many registries do.
        if content.layer_digests.iter().any(|d| d == blob) {
            return Reply::new(307, "").header("Location", format!("/storage/{blob}"));
        }
        return match content.blobs.get(blob) {
            Some(bytes) => Reply::new(200, bytes.clone()),
            None => Reply::new(404, "{}"),
        };
    }
    if let Some(blob) = request.path.strip_prefix("/storage/") {
        return match content.blobs.get(blob) {
            Some(bytes) if tamper => {
                let mut bytes = bytes.clone();
                let last = bytes.len() - 1;
                bytes[last] ^= 1;
                Reply::new(200, bytes)
            }
            Some(bytes) => Reply::new(200, bytes.clone()),
            None => Reply::new(404, "{}"),
        };
    }
    Reply::new(404, "{}")
}

struct Output(PathBuf);
impl Output {
    fn new() -> Self {
        Self(crate::private_test_root(
            &std::env::temp_dir(),
            "hkg-registry-out",
        ))
    }
    fn archive(&self) -> PathBuf {
        self.0.join("image.tar")
    }
    fn entries(&self) -> usize {
        fs::read_dir(&self.0).unwrap().count()
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn empty_docker() -> DockerFixture {
    DockerFixture::new(&serde_json::json!({}))
}

#[test]
fn anonymous_registry_index_streams_zstd_and_gzip_layers_into_a_validated_archive() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, false);
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let tagged = format!("{}/{REPOSITORY}:v1", registry.domain());
    let admitted = admit(&tagged, &policy).unwrap();
    assert_eq!(
        (admitted.reference.as_str(), admitted.kind),
        (tagged.as_str(), "registry")
    );
    let resolved = resolve(&tagged, &policy).unwrap();
    assert_eq!(
        resolved.pinned_reference,
        format!(
            "{}/{REPOSITORY}@{}",
            registry.domain(),
            content.index_digest
        )
    );
    assert_eq!(resolved.manifest_digest, content.manifest_digest);
    assert_eq!(resolved.image_id, content.config_digest);
    let output = Output::new();
    let acquired = acquire(
        &resolved.pinned_reference,
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap();
    assert_eq!(acquired.source_digest, content.index_digest);
    assert_eq!(acquired.manifest_digest, content.manifest_digest);
    assert_eq!(acquired.image_id, content.config_digest);
    let bytes = fs::read(output.archive()).unwrap();
    assert_eq!(bytes.len() as u64, acquired.archive_bytes);
    assert_eq!(
        format!("{:x}", crate::Hex(Sha256::digest(&bytes))),
        acquired.archive_sha256
    );
    assert_eq!(
        image_load::validate_file(
            &output.archive(),
            &acquired.archive_sha256,
            &acquired.image_id,
            &policy
        )
        .unwrap(),
        acquired.archive_bytes
    );
    // Only the final archive remains, the decoy platform was never fetched, and no
    // request carried credentials to a registry that never asked for them.
    assert_eq!(output.entries(), 1);
    let requests = registry.requests();
    assert!(
        requests
            .iter()
            .all(|r| r.authorization.is_none() && r.method == "GET")
    );
    let decoy = content
        .manifests
        .keys()
        .find(|d| **d != content.index_digest && **d != content.manifest_digest)
        .unwrap();
    assert!(!requests.iter().any(|r| r.path.contains(decoy.as_str())));
    // An existing output is never replaced.
    assert!(
        acquire(
            &resolved.pinned_reference,
            &output.archive(),
            &policy,
            policy.archive_limit
        )
        .is_err()
    );
    assert_eq!(fs::read(output.archive()).unwrap(), bytes);
}

#[test]
fn bearer_challenges_try_an_anonymous_token_before_the_users_docker_credentials() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::Bearer, false);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    // Without configured credentials the challenge refuses with a value-free message.
    let docker = empty_docker();
    let output = Output::new();
    let failure = acquire(
        &pinned,
        &output.archive(),
        &registry.policy(&docker),
        u64::MAX,
    )
    .unwrap_err();
    assert_eq!(failure.code, "registry_image");
    assert!(
        failure.message.contains("requires credentials"),
        "{failure:?}"
    );
    // HACK-3008: the registry's 401 is the cause, as it is when configured
    // credentials are refused, so a start can say that access was refused.
    assert_eq!(failure.cause_code.as_deref(), Some("registry_http_401"));
    assert_eq!(output.entries(), 0);
    // With an `auths` entry the second token request carries Basic credentials, and only
    // registry-origin requests carry the resulting bearer token.
    let docker = DockerFixture::new(&serde_json::json!({"auths": {
        registry.domain(): {"auth": base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))}
    }}));
    let acquired = acquire(
        &pinned,
        &output.archive(),
        &registry.policy(&docker),
        u64::MAX,
    )
    .unwrap();
    assert_eq!(acquired.image_id, content.config_digest);
    let tokens: Vec<_> = registry
        .requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/token"))
        .collect();
    assert!(tokens.len() >= 3);
    assert!(tokens.iter().all(|r| {
        r.path
            .contains("scope=repository%3Ateam%2Fsub%2Fapp%3Apull")
            && r.path.contains("service=fixture-registry")
    }));
    let last = tokens.len() - 2..;
    assert_eq!(tokens[last.start].authorization, None);
    assert_eq!(
        tokens[last.start + 1].authorization.as_deref(),
        Some(basic_value().as_str())
    );
    let failure = format!("{failure:?}{acquired:?}");
    assert!(!failure.contains(PASSWORD) && !failure.contains("pull-token"));
}

#[test]
fn identity_tokens_use_the_oauth_refresh_grant_and_basic_challenges_use_helpers() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::Basic, false);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let docker =
        DockerFixture::new(&serde_json::json!({"credHelpers": {registry.domain(): "fixture"}}));
    docker.helper(
        "fixture",
        &format!(r#"read -r server || true; printf '{{"ServerURL":"%s","Username":"{USER}","Secret":"{PASSWORD}"}}' "$server""#),
    );
    let output = Output::new();
    acquire(
        &pinned,
        &output.archive(),
        &registry.policy(&docker),
        u64::MAX,
    )
    .unwrap();
    // Wrong helper credentials refuse after one credentialed attempt.
    let docker = DockerFixture::new(&serde_json::json!({"credsStore": "wrong"}));
    docker.helper("wrong", r#"printf '{"Username":"u","Secret":"not-it"}'"#);
    let output = Output::new();
    let failure = acquire(
        &pinned,
        &output.archive(),
        &registry.policy(&docker),
        u64::MAX,
    )
    .unwrap_err();
    assert!(failure.message.contains("refused access"), "{failure:?}");
    assert!(!failure.message.contains("not-it"));
    assert_eq!(output.entries(), 0);

    // A Bearer realm with an identity token gets a form POST refresh grant.
    let registry = Registry::start(content.clone(), Auth::Bearer, false);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let docker = DockerFixture::new(
        &serde_json::json!({"auths": {registry.domain(): {"identitytoken": "refresh-fixture"}}}),
    );
    let output = Output::new();
    // The fixture realm grants pull tokens only for Basic credentials, so the refresh
    // grant is refused; the request shape is what is checked here.
    assert!(
        acquire(
            &pinned,
            &output.archive(),
            &registry.policy(&docker),
            u64::MAX
        )
        .is_err()
    );
    let grant = registry
        .requests()
        .into_iter()
        .find(|r| r.method == "POST")
        .unwrap();
    assert!(grant.path.starts_with("/token"));
    assert!(grant.body.contains("grant_type=refresh_token"));
    assert!(grant.body.contains("refresh_token=refresh-fixture"));
    assert!(grant.body.contains("service=fixture-registry"));
}

#[test]
fn the_budget_refuses_before_any_layer_transfer_and_tampered_layers_publish_nothing() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, false);
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let output = Output::new();
    let failure = acquire(&pinned, &output.archive(), &policy, 16 * 1024).unwrap_err();
    assert!(failure.message.contains("budget"), "{failure:?}");
    assert_eq!(output.entries(), 0);
    let requests = registry.requests();
    assert!(!requests.iter().any(|r| {
        content
            .layer_digests
            .iter()
            .any(|d| r.path.contains(d.as_str()))
    }));

    let registry = Registry::start(content.clone(), Auth::None, true);
    let policy = registry.policy(&docker);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let failure = acquire(&pinned, &output.archive(), &policy, u64::MAX).unwrap_err();
    assert!(failure.message.contains("digest"), "{failure:?}");
    assert_eq!(output.entries(), 0);
    // A manifest that does not hash to its pin refuses too.
    let wrong = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.manifest_digest.replace('a', "b").replace('1', "2")
    );
    assert!(acquire(&wrong, &output.archive(), &policy, u64::MAX).is_err());
    assert_eq!(output.entries(), 0);
}

#[test]
fn local_registries_refuse_without_an_explicit_opt_in_and_no_request_is_made() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, false);
    let docker = empty_docker();
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let output = Output::new();
    for policy in [
        docker.policy(),
        // An HTTPS opt-in does not permit plain HTTP to the same registry.
        ImagePolicy {
            local_registries: vec![LocalRegistry {
                domain: registry.domain(),
                plain_http: false,
            }],
            ..docker.policy()
        },
    ] {
        let refused = acquire(&pinned, &output.archive(), &policy, u64::MAX);
        assert!(refused.is_err());
    }
    let failure = admit(&pinned, &docker.policy()).unwrap_err();
    assert_eq!(failure.code, "registry_image");
    assert!(!failure.message.contains(&registry.domain()));
    assert!(
        resolve(
            &format!("{}/{REPOSITORY}:v1", registry.domain()),
            &docker.policy()
        )
        .is_err()
    );
    assert!(registry.requests().is_empty());
    assert_eq!(output.entries(), 0);
}

#[test]
fn local_hosts_are_classified_before_any_request() {
    for host in [
        "localhost",
        "app.localhost",
        "printer.local",
        "registry",
        "127.0.0.1",
        "127.1.2.3",
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "224.0.0.1",
        "198.18.0.1",
        "203.0.113.5",
        "2130706433",
    ] {
        assert!(local_host(host), "{host}");
    }
    for host in [
        "ghcr.io",
        "registry.example.com",
        "registry.internal.example",
        "172.32.0.1",
        "100.128.0.1",
        "8.8.8.8",
    ] {
        assert!(!local_host(host), "{host}");
    }
    let policy = ImagePolicy::default();
    let pin = format!("sha256:{}", "a".repeat(64));
    // Numeric host spellings normalize to loopback before classification.
    for reference in [
        format!("0x7f.0.0.1/a@{pin}"),
        format!("127.0.0.1:5000/a@{pin}"),
        format!("localhost/a@{pin}"),
        format!("registry:5000/a@{pin}"),
    ] {
        assert_eq!(
            pinned(&reference, &policy).err().unwrap().code,
            "registry_image",
            "{reference}"
        );
    }
}

#[test]
fn redirects_and_token_realms_cannot_downgrade_or_reach_local_origins() {
    let policy = ImagePolicy::default();
    let pin = format!("sha256:{}", "a".repeat(64));
    let hub = pinned(&format!("alpine@{pin}"), &policy).unwrap().registry;
    let other = pinned(&format!("ghcr.io/org/app@{pin}"), &policy)
        .unwrap()
        .registry;
    let url = |value: &str| Url::parse(value).unwrap();
    for value in [
        "https://registry-1.docker.io/v2/",
        "https://production.cloudflare.docker.com/blob?opaque=private",
        "https://docker-images-prod.abc.r2.cloudflarestorage.com/blob",
    ] {
        assert!(redirect_allowed(&hub, &url(value)), "{value}");
    }
    for value in [
        "http://production.cloudflare.docker.com/blob",
        "https://127.0.0.1/blob",
        "https://registry-1.docker.io:444/blob",
        "https://registry-1.docker.io.evil.test/blob",
        "https://user:secret@registry-1.docker.io/blob",
        "https://storage.example.com/blob",
    ] {
        assert!(!redirect_allowed(&hub, &url(value)), "{value}");
    }
    for value in [
        "https://ghcr.io/v2/org/app/blobs/x",
        "https://pkg-storage.example.com/blob?signature=opaque",
        "https://8.8.8.8/blob",
    ] {
        assert!(redirect_allowed(&other, &url(value)), "{value}");
    }
    for value in [
        "http://pkg-storage.example.com/blob",
        "https://pkg-storage.example.com:8443/blob",
        "https://localhost/blob",
        "https://10.0.0.5/blob",
        "https://169.254.169.254/latest",
        "https://0x7f.0.0.1/blob",
        "https://198.18.0.1/blob",
        "https://203.0.113.5/blob",
        "https://[::1]/blob",
        "https://user:secret@pkg-storage.example.com/blob",
        "https://metadata/blob",
    ] {
        assert!(!redirect_allowed(&other, &url(value)), "{value}");
    }
    assert!(realm_allowed(&hub, &url("https://auth.docker.io/token")));
    assert!(!realm_allowed(&hub, &url("https://auth.example.com/token")));
    assert!(realm_allowed(&other, &url("https://ghcr.io/token")));
    assert!(realm_allowed(
        &other,
        &url("https://auth.example.com/token")
    ));
    for value in [
        "http://auth.example.com/token",
        "https://localhost/token",
        "https://10.0.0.1/token",
        "https://user:pw@auth.example.com/token",
    ] {
        assert!(!realm_allowed(&other, &url(value)), "{value}");
    }
}

/// Treats `origins` as public HTTPS hosts for this test thread, standing in for foreign
/// storage and token hosts that the loopback fixtures cannot serve over TLS.
struct PublicOrigins;
impl PublicOrigins {
    fn new(origins: &[&Registry]) -> Self {
        TEST_PUBLIC_ORIGINS.with(|list| {
            *list.borrow_mut() = origins
                .iter()
                .map(|r| Url::parse(&r.origin()).unwrap())
                .collect();
        });
        Self
    }
}
impl Drop for PublicOrigins {
    fn drop(&mut self) {
        TEST_PUBLIC_ORIGINS.with(|list| list.borrow_mut().clear());
    }
}

fn credentials_for(registry: &Registry) -> DockerFixture {
    DockerFixture::new(&serde_json::json!({"auths": {
        registry.domain(): {"auth": base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))}
    }}))
}

#[test]
fn a_redirected_storage_host_challenge_never_reaches_a_token_realm_or_credentials() {
    let content = content();
    // The foreign storage host refuses every request with a Bearer realm it controls.
    let storage = Registry::serve(Box::new(|request, port| {
        if request.path.starts_with("/token") {
            return Reply::new(200, r#"{"token":"storage-token"}"#);
        }
        Reply::new(401, "{}").header(
            "WWW-Authenticate",
            format!(r#"Bearer realm="http://127.0.0.1:{port}/token",service="storage""#),
        )
    }));
    let storage_origin = storage.origin();
    let served = content.clone();
    let registry = Registry::serve(Box::new(move |request, port| {
        let layer = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/blobs/"))
            .filter(|blob| served.layer_digests.iter().any(|d| d == blob));
        match layer {
            Some(blob) => {
                Reply::new(307, "").header("Location", format!("{storage_origin}/storage/{blob}"))
            }
            None => respond(&served, Auth::None, false, port, request),
        }
    }));
    let _public = PublicOrigins::new(&[&storage]);
    let docker = credentials_for(&registry);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let output = Output::new();
    let failure = acquire(
        &pinned,
        &output.archive(),
        &registry.policy(&docker),
        u64::MAX,
    )
    .unwrap_err();
    assert_eq!(failure.code, "registry_redirect_refused", "{failure:?}");
    assert_eq!(output.entries(), 0);
    // The storage host saw at most one unauthenticated blob request per concurrent layer
    // and no token request; the registry's own realm was never asked either.
    let requests = storage.requests();
    assert!(
        (1..=content.layer_digests.len()).contains(&requests.len()),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|r| r.path.starts_with("/storage/") && r.authorization.is_none())
    );
    assert!(
        registry
            .requests()
            .iter()
            .all(|r| !r.path.starts_with("/token") && r.authorization.is_none())
    );
}

#[test]
fn a_foreign_token_realm_gets_anonymous_requests_but_never_the_users_credentials() {
    let content = content();
    // A foreign realm that would grant a pull token for the user's credentials.
    let realm = Registry::serve(Box::new(|request, _| {
        match request.authorization.as_deref() {
            None => Reply::new(200, r#"{"token":"anonymous-token"}"#),
            Some(_) => Reply::new(200, r#"{"token":"pull-token"}"#),
        }
    }));
    let realm_origin = realm.origin();
    let served = content.clone();
    let registry = Registry::serve(Box::new(move |request, port| {
        if request.authorization.as_deref() == Some("Bearer pull-token") {
            return respond(&served, Auth::None, false, port, request);
        }
        Reply::new(401, "{}").header(
            "WWW-Authenticate",
            format!(r#"Bearer realm="{realm_origin}/token",service="fixture-registry""#),
        )
    }));
    let _public = PublicOrigins::new(&[&realm]);
    let pinned = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    for docker in [
        credentials_for(&registry),
        DockerFixture::new(
            &serde_json::json!({"auths": {registry.domain(): {"identitytoken": "refresh-fixture"}}}),
        ),
    ] {
        let output = Output::new();
        let failure = acquire(
            &pinned,
            &output.archive(),
            &registry.policy(&docker),
            u64::MAX,
        )
        .unwrap_err();
        assert_eq!(failure.code, "registry_realm_refused", "{failure:?}");
        assert_eq!(output.entries(), 0);
    }
    let requests = realm.requests();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|r| r.method == "GET" && r.authorization.is_none() && !r.body.contains("refresh")),
        "{requests:?}"
    );
}

#[test]
fn credentialed_realms_are_limited_to_the_registry_host_and_its_parent_domains() {
    let policy = ImagePolicy::default();
    let pin = format!("sha256:{}", "a".repeat(64));
    let registry = |reference: &str| {
        pinned(&format!("{reference}/org/app@{pin}"), &policy)
            .unwrap()
            .registry
    };
    let url = |value: &str| Url::parse(value).unwrap();
    let hub = pinned(&format!("alpine@{pin}"), &policy).unwrap().registry;
    assert!(credential_realm_allowed(&hub, &url(DOCKER_HUB_REALM)));
    let gitlab = registry("registry.gitlab.com");
    for value in [
        "https://registry.gitlab.com/jwt/auth",
        "https://gitlab.com/jwt/auth",
    ] {
        assert!(credential_realm_allowed(&gitlab, &url(value)), "{value}");
    }
    let ported = registry("registry.example.com:8443");
    assert!(credential_realm_allowed(
        &ported,
        &url("https://registry.example.com:8443/token")
    ));
    assert!(credential_realm_allowed(
        &ported,
        &url("https://example.com/token")
    ));
    for value in [
        // Anonymous requests may go to any public realm; credentials may not.
        "https://auth.gitlab.com/jwt/auth",
        "https://evil.example/token",
        "https://gitlab.com.evil.example/token",
        "https://com/token",
        "https://gitlab.com:8443/jwt/auth",
        "http://gitlab.com/jwt/auth",
        "https://203.0.113.5/token",
    ] {
        assert!(!credential_realm_allowed(&gitlab, &url(value)), "{value}");
    }
    assert!(realm_allowed(&gitlab, &url("https://evil.example/token")));
}

#[test]
fn dns_lookup_failure_is_registry_unavailability() {
    let docker = empty_docker();
    let policy = ImagePolicy {
        host_lookup: Some(HostLookup(Arc::new(|_| {
            Err(std::io::Error::other("fixture lookup failed"))
        }))),
        ..docker.policy()
    };
    let failure = resolve("registry.example.test/fixture/image:v1", &policy).unwrap_err();
    assert!(permits_recorded_fallback(&failure), "{failure:?}");
}

#[test]
fn public_names_resolving_to_local_addresses_refuse_unless_the_registry_is_allowed() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, false);
    let table: BTreeMap<&str, IpAddr> = [
        ("registry.example.test", "127.0.0.1"),
        ("private.example.test", "10.0.0.7"),
        ("mapped.example.test", "::ffff:127.0.0.1"),
        ("ula.example.test", "fd00::1"),
        ("bench.example.test", "198.18.0.1"),
        ("nat64.example.test", "64:ff9b:1::a00:1"),
        ("docs.example.test", "2001:db8::1"),
    ]
    .into_iter()
    .map(|(name, ip)| (name, ip.parse().unwrap()))
    .collect();
    let lookup = HostLookup(Arc::new(move |name| {
        table
            .get(name)
            .map(|ip| vec![*ip])
            .ok_or_else(|| std::io::Error::other("unknown fixture host"))
    }));
    let docker = empty_docker();
    let policy = |opt_in: Option<String>| ImagePolicy {
        host_lookup: Some(lookup.clone()),
        local_registries: opt_in
            .map(|domain| LocalRegistry {
                domain,
                plain_http: true,
            })
            .into_iter()
            .collect(),
        ..docker.policy()
    };
    for host in [
        "registry.example.test",
        "private.example.test",
        "mapped.example.test",
        "ula.example.test",
        "bench.example.test",
        "nat64.example.test",
        "docs.example.test",
    ] {
        let reference = format!("{host}:{}/{REPOSITORY}:v1", registry.port);
        // The name looks public, so admission (which does no resolution) accepts it.
        assert_eq!(admit(&reference, &policy(None)).unwrap().kind, "registry");
        let failure = resolve(&reference, &policy(None)).unwrap_err();
        assert_eq!(
            failure.code, "registry_local_address",
            "{host}: {failure:?}"
        );
        // An opt-in for a different registry does not allow this one.
        let other = policy(Some(format!("other.example.test:{}", registry.port)));
        assert_eq!(
            resolve(&reference, &other).unwrap_err().code,
            "registry_local_address"
        );
        // Platform-policy metadata reads go through the same guarded client.
        let pinned_reference = format!(
            "{host}:{}/{REPOSITORY}@{}",
            registry.port, content.index_digest
        );
        assert_eq!(
            pinned_platform(
                &pinned_reference,
                &policy(None),
                PlatformPolicy::PreferNative
            )
            .unwrap_err()
            .code,
            "registry_local_address"
        );
    }
    assert!(registry.requests().is_empty());
    // An explicit opt-in allows exactly that registry, through the injected lookup.
    let domain = format!("registry.example.test:{}", registry.port);
    let allowed = policy(Some(domain.clone()));
    let resolved = resolve(&format!("{domain}/{REPOSITORY}:v1"), &allowed).unwrap();
    assert_eq!(resolved.image_id, content.config_digest);
    assert_eq!(resolved.platform, "linux/arm64");
    assert_eq!(
        pinned_platform(
            &format!("{domain}/{REPOSITORY}@{}", content.index_digest),
            &allowed,
            PlatformPolicy::PreferNative
        )
        .unwrap(),
        ImagePlatform::LinuxArm64
    );
    assert!(!registry.requests().is_empty());
}

#[test]
fn ip_literals_are_checked_by_address_before_any_request() {
    for ip in [
        "127.0.0.1",
        "10.0.0.1",
        "100.64.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.168.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::127.0.0.1",
        "64:ff9b::a00:1",
        "2002:7f00:1::",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        // Special-purpose blocks that are not private but not globally reachable.
        "0.1.2.3",
        "192.0.0.9",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.5",
        "240.0.0.1",
        "::8.8.8.8",
        "64:ff9b:1::808:808",
        "64:ff9b::c612:1",
        "100::1",
        "2001::1",
        "2001:2::1",
        "2001:1ff::1",
        "2001:db8::1",
        "2002:c612:1::",
        "3fff::1",
        "4000::1",
        "::ffff:198.18.0.1",
    ] {
        assert!(!public_ip(ip.parse().unwrap()), "{ip}");
    }
    for ip in [
        "8.8.8.8",
        "1.1.1.1",
        "198.17.255.255",
        "198.20.0.1",
        "2606:4700::1111",
        "2a00:1450::1",
        "2001:200::1",
        "3ffe::1",
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
        "2002:808:808::",
    ] {
        assert!(public_ip(ip.parse().unwrap()), "{ip}");
    }
    let policy = ImagePolicy::default();
    let pin = format!("sha256:{}", "a".repeat(64));
    let public = pinned(&format!("ghcr.io/org/app@{pin}"), &policy).unwrap();
    let fetch = Fetch::new(&public.registry, &public.path, &policy).unwrap();
    let url = |value: &str| Url::parse(value).unwrap();
    for value in [
        "https://127.0.0.1/blob",
        "https://[::1]/blob",
        "https://[::ffff:127.0.0.1]/blob",
        "https://[fd00::1]/blob",
        "https://10.0.0.1/token",
        "https://198.18.0.1/blob",
        "https://[64:ff9b:1::a00:1]/blob",
        "https://[2001:db8::1]/blob",
    ] {
        assert!(!fetch.destination_allowed(&url(value)), "{value}");
    }
    for value in ["https://ghcr.io/v2/", "https://8.8.8.8/blob"] {
        assert!(fetch.destination_allowed(&url(value)), "{value}");
    }
    // A local opt-in allows its own origin only, not its host on another port.
    let allowed =
        ImagePolicy::from_flags(&["--allow-local-registry", "http://127.0.0.1:5000"]).unwrap();
    let local = pinned(&format!("127.0.0.1:5000/org/app@{pin}"), &allowed).unwrap();
    let fetch = Fetch::new(&local.registry, &local.path, &allowed).unwrap();
    assert!(fetch.destination_allowed(&url("http://127.0.0.1:5000/v2/")));
    assert!(!fetch.destination_allowed(&url("http://127.0.0.1:5001/v2/")));
    let allowed =
        ImagePolicy::from_flags(&["--allow-local-registry", "registry.corp.example:5000"]).unwrap();
    let named = pinned(
        &format!("registry.corp.example:5000/org/app@{pin}"),
        &allowed,
    )
    .unwrap();
    let fetch = Fetch::new(&named.registry, &named.path, &allowed).unwrap();
    assert!(fetch.destination_allowed(&url("https://registry.corp.example:5000/v2/")));
    assert!(!fetch.destination_allowed(&url("https://registry.corp.example/blob")));
}

#[test]
fn authentication_challenges_parse_quoted_parameters() {
    let challenge = parse_challenge(
        r#"Bearer realm="https://auth.example.com/token",service="registry.example.com",scope="repository:a/b:pull,push""#,
    )
    .unwrap();
    assert!(challenge.bearer);
    assert_eq!(
        challenge.realm.as_deref(),
        Some("https://auth.example.com/token")
    );
    assert_eq!(challenge.service.as_deref(), Some("registry.example.com"));
    let challenge = parse_challenge(r#"basic realm="x\"y""#).unwrap();
    assert!(!challenge.bearer);
    assert_eq!(challenge.realm.as_deref(), Some("x\"y"));
    for value in ["Negotiate abc", "Bearer realm=\"unterminated", ""] {
        assert!(parse_challenge(value).is_err(), "{value}");
    }
}

#[test]
fn mutable_resolution_is_explicit_and_rejects_non_repository_inputs() {
    let policy = ImagePolicy::default();
    let resolved = |value: &str| {
        let (registry, path, tag) = tagged(value, &policy).unwrap();
        (registry.domain, path, tag)
    };
    let owned =
        |domain: &str, path: &str, tag: &str| (domain.to_owned(), path.to_owned(), tag.to_owned());
    assert_eq!(
        resolved("bitnami/redis"),
        owned("docker.io", "bitnami/redis", "latest")
    );
    assert_eq!(
        resolved("docker.io/chromedp/headless-shell:stable"),
        owned("docker.io", "chromedp/headless-shell", "stable")
    );
    assert_eq!(
        resolved("alpine:3.21"),
        owned("docker.io", "library/alpine", "3.21")
    );
    assert_eq!(resolved("ghcr.io/a/b:tag"), owned("ghcr.io", "a/b", "tag"));
    assert_eq!(
        resolved("registry.example.com:8443/team/sub/app"),
        owned("registry.example.com:8443", "team/sub/app", "latest")
    );
    for value in [
        "Redis",
        "localhost:5000/a:tag",
        "a/b/c:tag",
        format!("sha256:{}", "e".repeat(64)).as_str(),
        "https://docker.io/a/b:tag",
        "a/b@sha256:bad",
        "a/b:",
        "a/b:-bad",
        "a/b:foo?bar",
        "a/b:foo/bar",
        "a/..:tag",
        "a/b:PRIVATE CANARY",
    ] {
        assert!(tagged(value, &policy).is_err(), "{value}");
    }
    assert!(pinned("bitnami/redis:latest", &policy).is_err());
}

#[test]
fn resolution_requires_unambiguous_linux_arm64_and_actual_config_architecture() {
    let native = PlatformPolicy::Native;
    let arm64 = |m: &Manifest| select_platform(m, native).map(drop);
    let verify_platform = |bytes: &[u8]| config_platform(bytes, native, None).map(drop);
    let bytes = br#"{"schemaVersion":2,"manifests":[{"digest":"sha256:unused","size":10,"mediaType":"application/vnd.oci.image.manifest.v1+json","platform":{"os":"linux","architecture":"amd64"}}]}"#;
    assert!(arm64(&parse_manifest(bytes, &digest(bytes)).unwrap()).is_err());
    for bytes in [
        br#"{"os":"linux","architecture":"arm64"}"#.as_slice(),
        br#"{"os":"linux","architecture":"arm64","variant":"v8"}"#.as_slice(),
    ] {
        assert!(verify_platform(bytes).is_ok());
    }
    for bytes in [
        br#"{"os":"linux","architecture":"amd64"}"#.as_slice(),
        br#"{"os":"linux","architecture":"arm64","variant":"v9"}"#.as_slice(),
        br#"{"os":"darwin","architecture":"arm64"}"#.as_slice(),
    ] {
        assert!(verify_platform(bytes).is_err());
    }
    let descriptor = serde_json::json!({"digest":"sha256:unused","size":10,"mediaType":"application/vnd.oci.image.manifest.v1+json","platform":{"os":"linux","architecture":"arm64"}});
    let bytes = serde_json::to_vec(
        &serde_json::json!({"schemaVersion":2,"manifests":[descriptor.clone(),descriptor]}),
    )
    .unwrap();
    assert!(arm64(&parse_manifest(&bytes, &digest(&bytes)).unwrap()).is_err());
    // A nested index or a non-image artifact is not an ARM64 image manifest.
    let nested = serde_json::json!({"digest":"sha256:unused","size":10,"mediaType":"application/vnd.oci.image.index.v1+json","platform":{"os":"linux","architecture":"arm64"}});
    let bytes =
        serde_json::to_vec(&serde_json::json!({"schemaVersion":2,"manifests":[nested]})).unwrap();
    assert!(arm64(&parse_manifest(&bytes, &digest(&bytes)).unwrap()).is_err());
    let bytes = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","config":{"digest":"sha256:unused","size":1}}"#;
    assert!(parse_manifest(bytes, &digest(bytes)).is_err());
}

#[test]
fn opted_in_policies_keep_published_arm64_and_select_amd64_only_when_allowed() {
    let entry = |architecture: &str, digit: char, variant: Option<&str>| {
        let mut platform = serde_json::json!({"os":"linux","architecture":architecture});
        if let Some(variant) = variant {
            platform["variant"] = serde_json::json!(variant);
        }
        serde_json::json!({"mediaType":"application/vnd.oci.image.manifest.v1+json","size":10,"digest":format!("sha256:{}", digit.to_string().repeat(64)),"platform":platform})
    };
    let index = |entries: Vec<serde_json::Value>| {
        let bytes = serde_json::to_vec(&serde_json::json!({"schemaVersion":2,"manifests":entries}))
            .unwrap();
        parse_manifest(&bytes, &digest(&bytes)).unwrap()
    };
    let multi = index(vec![
        entry("amd64", 'a', None),
        entry("arm64", 'b', Some("v8")),
    ]);
    let amd64_only = index(vec![
        entry("amd64", 'a', None),
        entry("amd64", 'c', Some("v3")),
    ]);
    // A multi-architecture image stays native under every policy except an explicit amd64.
    for policy in [PlatformPolicy::Native, PlatformPolicy::PreferNative] {
        let (selected, platform) = select_platform(&multi, policy).unwrap();
        assert_eq!(
            (selected.digest.as_bytes()[7], platform),
            (b'b', ImagePlatform::LinuxArm64)
        );
    }
    let (selected, platform) = select_platform(&multi, PlatformPolicy::Amd64).unwrap();
    assert_eq!(
        (selected.digest.as_bytes()[7], platform),
        (b'a', ImagePlatform::LinuxAmd64)
    );
    // An amd64-only image needs an opt-in; microarchitecture variants are never chosen.
    assert_eq!(
        select_platform(&amd64_only, PlatformPolicy::Native)
            .map(drop)
            .unwrap_err()
            .message,
        "Pinned index has no Linux ARM64 image."
    );
    for policy in [PlatformPolicy::PreferNative, PlatformPolicy::Amd64] {
        let (selected, platform) = select_platform(&amd64_only, policy).unwrap();
        assert_eq!(
            (selected.digest.as_bytes()[7], platform),
            (b'a', ImagePlatform::LinuxAmd64)
        );
    }
    let duplicate = index(vec![entry("amd64", 'a', None), entry("amd64", 'c', None)]);
    assert!(select_platform(&duplicate, PlatformPolicy::PreferNative).is_err());
    assert!(
        select_platform(
            &index(vec![entry("arm64", 'b', None)]),
            PlatformPolicy::Amd64
        )
        .is_err()
    );
    // A selected amd64 entry must be an image manifest, like an arm64 one.
    let mut nested = entry("amd64", 'a', None);
    nested["mediaType"] = serde_json::json!("application/vnd.oci.image.index.v1+json");
    assert!(select_platform(&index(vec![nested]), PlatformPolicy::Amd64).is_err());
    // The configuration must confirm the index selection, and a single manifest is
    // admitted only for a platform the policy allows.
    let amd = br#"{"os":"linux","architecture":"amd64"}"#.as_slice();
    let arm = br#"{"os":"linux","architecture":"arm64"}"#.as_slice();
    assert_eq!(
        config_platform(amd, PlatformPolicy::PreferNative, None).unwrap(),
        ImagePlatform::LinuxAmd64
    );
    assert_eq!(
        config_platform(arm, PlatformPolicy::PreferNative, None).unwrap(),
        ImagePlatform::LinuxArm64
    );
    assert!(config_platform(amd, PlatformPolicy::Native, None).is_err());
    assert!(config_platform(arm, PlatformPolicy::Amd64, None).is_err());
    assert!(
        config_platform(
            arm,
            PlatformPolicy::PreferNative,
            Some(ImagePlatform::LinuxAmd64)
        )
        .is_err()
    );
}

#[test]
fn layer_media_types_cover_gzip_zstd_and_uncompressed_and_refuse_foreign_layers() {
    for (media_type, extension) in [
        ("application/vnd.oci.image.layer.v1.tar+gzip", "tar.gz"),
        (
            "application/vnd.docker.image.rootfs.diff.tar.gzip",
            "tar.gz",
        ),
        ("application/vnd.oci.image.layer.v1.tar+zstd", "tar.zst"),
        ("application/vnd.oci.image.layer.v1.tar", "tar"),
    ] {
        assert_eq!(layer_extension(media_type).unwrap(), extension);
    }
    for media_type in [
        "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip",
        "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip",
        "application/vnd.oci.image.config.v1+json",
        "",
    ] {
        assert!(layer_extension(media_type).is_err(), "{media_type}");
    }
    let mut descriptor = Descriptor {
        digest: digest(b"x"),
        size: 1,
        media_type: String::new(),
        platform: None,
        urls: vec!["https://example.com/layer".into()],
    };
    assert!(Fetch::checked(&descriptor, 10).is_err());
    descriptor.urls.clear();
    assert!(Fetch::checked(&descriptor, 10).is_ok());
    assert!(Fetch::checked(&descriptor, 0).is_err());
}

#[test]
fn pinned_references_normalize_and_keep_any_registry_path() {
    let policy = ImagePolicy::default();
    let pin = format!("sha256:{}", "a".repeat(64));
    for (input, canonical) in [
        (
            format!("imbios/bun-node:1.3-alpine@{pin}"),
            format!("docker.io/imbios/bun-node@{pin}"),
        ),
        (
            format!("alpine@{pin}"),
            format!("docker.io/library/alpine@{pin}"),
        ),
        (
            format!("docker.io/alpine:3.21@{pin}"),
            format!("docker.io/library/alpine@{pin}"),
        ),
        (
            format!("ghcr.io/org/app:v1@{pin}"),
            format!("ghcr.io/org/app@{pin}"),
        ),
        (
            format!("registry.example.com:8443/team/sub/app@{pin}"),
            format!("registry.example.com:8443/team/sub/app@{pin}"),
        ),
    ] {
        let value = pinned(&input, &policy).unwrap();
        assert_eq!(value.canonical(), canonical);
        assert_eq!(value.digest, pin);
        assert_eq!(pinned_syntax(&input).unwrap(), (canonical, pin.clone()));
    }
    // Recorded local entries stay readable by syntax under any policy.
    assert!(pinned_syntax(&format!("localhost:5000/a@{pin}")).is_ok());
    for value in [
        format!("Imbios/bun-node@{pin}"),
        "imbios/bun-node:latest".to_owned(),
        "https://docker.io/a/b".to_owned(),
        "user:secret@docker.io/a/b".to_owned(),
        "example.com/a/b@sha256:bad".to_owned(),
        "../bad@sha256:bad".to_owned(),
        format!("docker.io/a/b/c@{pin}"),
    ] {
        assert!(pinned(&value, &policy).is_err(), "{value}");
    }
}

#[test]
fn admission_normalizes_references_and_refuses_unacquirable_ones_without_echoing_them() {
    let policy = ImagePolicy::default();
    let pin = format!("sha256:{}", "a".repeat(64));
    let id = format!("sha256:{}", "e".repeat(64));
    for (input, reference, kind) in [
        (
            "alpine",
            "docker.io/library/alpine:latest".to_owned(),
            "docker_hub",
        ),
        (
            "alpine:3.21",
            "docker.io/library/alpine:3.21".to_owned(),
            "docker_hub",
        ),
        (
            "user/img",
            "docker.io/user/img:latest".to_owned(),
            "docker_hub",
        ),
        (
            &*format!("alpine@{pin}"),
            format!("docker.io/library/alpine@{pin}"),
            "docker_hub",
        ),
        (
            "ghcr.io/org/app:v1",
            "ghcr.io/org/app:v1".to_owned(),
            "registry",
        ),
        (
            "quay.io/org/app",
            "quay.io/org/app:latest".to_owned(),
            "registry",
        ),
        (
            "registry.example.com/a/b/c:1",
            "registry.example.com/a/b/c:1".to_owned(),
            "registry",
        ),
        (id.as_str(), id.clone(), "image_id"),
    ] {
        let admitted = admit(input, &policy).unwrap();
        assert_eq!(
            (admitted.reference.as_str(), admitted.kind),
            (reference.as_str(), kind),
            "{input}"
        );
    }
    let allowed =
        ImagePolicy::from_flags(&["--allow-local-registry", "http://localhost:5000"]).unwrap();
    assert_eq!(
        admit("localhost:5000/private-canary", &allowed)
            .unwrap()
            .kind,
        "registry"
    );
    for input in [
        "",
        "PRIVATE_CANARY",
        "localhost:5000/private-canary",
        "private-canary/nested/app",
        "private-canary@sha256:bad",
        "10.0.0.5:5000/private-canary",
    ] {
        let failure = admit(input, &policy).unwrap_err();
        assert_eq!(failure.code, "registry_image");
        assert!(!failure.message.to_ascii_lowercase().contains("canary"));
    }
}

#[test]
fn publication_preserves_existing_output_and_failed_writes_leave_no_final_file() {
    let root = Output::new();
    let output = root.archive();
    fs::write(&output, b"existing").unwrap();
    let write = |bytes: &'static [u8]| {
        move |file: &mut File| file.write_all(bytes).map_err(|_| error("write"))
    };
    let open_ok = |path: &Path, _: (u64, u64), _: &()| File::open(path).map_err(|_| error("open"));
    assert!(publish(&output, write(b"replacement"), open_ok).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"existing");
    fs::remove_file(&output).unwrap();
    assert!(
        publish(
            &output,
            |file| {
                file.write_all(b"partial").unwrap();
                Err::<(), _>(error("injected write failure"))
            },
            open_ok,
        )
        .is_err()
    );
    assert!(!output.exists());
    // A verification failure after the write also publishes nothing.
    assert!(
        publish(&output, write(b"complete"), |_, _, _| Err(error(
            "injected"
        )))
        .is_err()
    );
    assert_eq!(root.entries(), 0);
    publish(&output, write(b"complete"), |path, _, _| {
        assert_eq!(fs::read(path).unwrap(), b"complete");
        File::open(path).map_err(|_| error("open"))
    })
    .unwrap();
    assert_eq!(fs::read(&output).unwrap(), b"complete");
    assert_eq!(root.entries(), 1);
}

#[test]
fn compressed_objects_require_both_exact_size_and_digest() {
    let mut descriptor = Descriptor {
        digest: digest(b"compressed fixture"),
        size: 18,
        media_type: String::new(),
        platform: None,
        urls: Vec::new(),
    };
    assert!(verify_object(&descriptor, b"compressed fixture").is_ok());
    assert!(verify_object(&descriptor, b"compressed fixturE").is_err());
    let read = |bytes: &[u8], descriptor: &Descriptor| {
        let mut out = Vec::new();
        Verified {
            inner: bytes,
            digest: Sha256::new(),
            total: 0,
            size: descriptor.size,
            expected: descriptor.digest.clone(),
            verified: false,
        }
        .read_to_end(&mut out)
        .map(|_| out)
    };
    assert_eq!(
        read(b"compressed fixture", &descriptor).unwrap(),
        b"compressed fixture"
    );
    assert!(read(b"compressed fixturE", &descriptor).is_err());
    assert!(read(b"compressed fixture!", &descriptor).is_err());
    descriptor.size = 17;
    assert!(verify_object(&descriptor, b"compressed fixture").is_err());
    assert!(read(b"compressed fixture", &descriptor).is_err());
    let mut bytes = b"compressed fixture".to_vec();
    bytes.pop();
    descriptor.size = 18;
    assert!(read(&bytes, &descriptor).is_err());
    assert!(bounded(&b"12345"[..], 4).is_err());
    assert_eq!(bounded(&b"1234"[..], 4).unwrap(), b"1234");
}

#[test]
fn invalid_reference_refuses_without_creating_archive() {
    let root = Output::new();
    let output = root.archive();
    let failure =
        acquire("PRIVATE_CANARY", &output, &ImagePolicy::default(), u64::MAX).unwrap_err();
    assert!(!output.exists());
    assert!(!failure.message.contains("PRIVATE_CANARY"));
}

#[test]
#[ignore = "Explicit public Docker Hub acquisition; no runtime import"]
fn pinned_bun_node_image_downloads_without_docker() {
    let path = std::env::var("HACK_REGISTRY_TEST_ARCHIVE").expect("explicit new archive path");
    let policy = ImagePolicy::default();
    let receipt = acquire("imbios/bun-node:1.3.14-24-alpine@sha256:744fb75f37bbe5cca4ba5e9645c7e4454adb58e17752caf53dd61924123297dc", Path::new(&path), &policy, policy.archive_limit).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, receipt.archive_bytes);
    assert_eq!(
        format!("{:x}", crate::Hex(Sha256::digest(&bytes))),
        receipt.archive_sha256
    );
    image_load::validate_file(
        Path::new(&path),
        &receipt.archive_sha256,
        &receipt.image_id,
        &policy,
    )
    .unwrap();
    println!("{}", serde_json::to_string(&receipt).unwrap());
}

#[test]
fn stored_onbuild_triggers_are_detected_and_malformed_configs_refuse() {
    assert!(!declares_onbuild(br#"{"config":{}}"#).unwrap());
    assert!(!declares_onbuild(br#"{"config":{"OnBuild":null}}"#).unwrap());
    assert!(!declares_onbuild(br#"{"config":{"OnBuild":[]}}"#).unwrap());
    assert!(declares_onbuild(br#"{"config":{"OnBuild":["COPY --from=x / /"]}}"#).unwrap());
    assert!(declares_onbuild(br#"{"config":{"OnBuild":"RUN x"}}"#).is_err());
    assert!(declares_onbuild(b"not json").is_err());
}

#[test]
fn onbuild_triggers_are_found_under_any_key_case_the_engine_accepts() {
    // The engine's Go decoder matches field names case-insensitively.
    for config in [
        r#"{"config":{"onbuild":["ADD . /src"]}}"#,
        r#"{"config":{"ONBUILD":["ADD . /src"]}}"#,
        r#"{"config":{"oNbUiLd":["ADD . /src"]}}"#,
        r#"{"CONFIG":{"OnBuild":["ADD . /src"]}}"#,
        r#"{"Config":{"onBuild":["ADD . /src"]}}"#,
        r#"{"container_config":{"OnBuild":["ADD . /src"]}}"#,
        r#"{"Container_Config":{"onbuild":["ADD . /src"]}}"#,
        r#"{"OnBuild":["ADD . /src"],"config":{}}"#,
    ] {
        assert!(declares_onbuild(config.as_bytes()).unwrap(), "{config}");
    }
    for config in [
        r#"{"config":{"onbuild":[]}}"#,
        r#"{"config":{"ONBUILD":null},"container_config":{"OnBuild":[]}}"#,
        r#"{"config":{"Env":["OnBuild=x"],"onbuilds":["x"]}}"#,
    ] {
        assert!(!declares_onbuild(config.as_bytes()).unwrap(), "{config}");
    }
}

#[test]
fn onbuild_fields_named_more_than_once_or_malformed_refuse() {
    // The engine keeps the last of several matching keys; a check here could see
    // another, so any repetition, exact or by case, fails closed.
    for config in [
        r#"{"config":{"OnBuild":[],"onbuild":["ADD . /src"]}}"#,
        r#"{"config":{"OnBuild":["ADD . /src"],"OnBuild":[]}}"#,
        r#"{"config":{"OnBuild":[]},"Config":{"OnBuild":["ADD . /src"]}}"#,
        r#"{"config":{},"config":{"OnBuild":["ADD . /src"]}}"#,
        r#"{"container_config":{},"CONTAINER_CONFIG":{}}"#,
        r#"{"config":{"onbuild":"ADD . /src"}}"#,
        r#"{"config":"ADD . /src"}"#,
        r#"["not an object"]"#,
    ] {
        let error = declares_onbuild(config.as_bytes()).unwrap_err();
        assert_eq!(error.code, "registry_image", "{config}");
    }
}

/// Non-ASCII spellings Go's folding can match to an ASCII field: dotless i (U+0131),
/// long s (U+017F) and the Kelvin sign (U+212A).
const NON_ASCII_KEYS: [(&str, &str); 4] = [
    ("OnBuild", "OnBu\u{131}ld"),
    ("architecture", "arch\u{131}tecture"),
    ("os", "o\u{17f}"),
    ("kind", "\u{212a}ind"),
];

#[test]
fn image_configs_with_non_ascii_member_names_refuse() {
    let onbuild = NON_ASCII_KEYS[0].1;
    for config in [
        format!(r#"{{"config":{{"{onbuild}":["ADD . /src"]}}}}"#),
        format!(r#"{{"container_config":{{"{onbuild}":["ADD . /src"]}}}}"#),
        format!(r#"{{"{onbuild}":["ADD . /src"],"config":{{}}}}"#),
        r#"{"conf\u0131g":{"OnBuild":["ADD . /src"]}}"#.to_owned(),
        r#"{"config":{"Env":[],"\u017fhell":["/bin/sh"]}}"#.to_owned(),
    ] {
        let error = declares_onbuild(config.as_bytes()).unwrap_err();
        assert!(error.message.contains("ASCII"), "{config}: {error:?}");
    }
    let native = |config: &str| config_platform(config.as_bytes(), PlatformPolicy::Native, None);
    for (_, key) in NON_ASCII_KEYS {
        let config = format!(r#"{{"os":"linux","architecture":"arm64","{key}":"amd64"}}"#);
        assert!(
            native(&config).unwrap_err().message.contains("ASCII"),
            "{config}"
        );
    }
    // Real-looking OCI and Docker configurations still pass.
    let oci = r#"{"created":"2024-01-01T00:00:00Z","architecture":"arm64","variant":"v8","os":"linux","config":{"Env":["PATH=/usr/local/bin:/usr/bin"],"Cmd":["/bin/sh"],"WorkingDir":"/","Labels":{"org.opencontainers.image.title":"base"},"OnBuild":null},"rootfs":{"type":"layers","diff_ids":["sha256:0000000000000000000000000000000000000000000000000000000000000000"]},"history":[{"created_by":"ADD file:x in /"}]}"#;
    assert!(!declares_onbuild(oci.as_bytes()).unwrap());
    assert_eq!(native(oci).unwrap(), ImagePlatform::LinuxArm64);
    let docker = r##"{"architecture":"arm64","os":"linux","config":{"Hostname":"","User":"","ExposedPorts":{"80/tcp":{}},"Env":["A=b"],"Cmd":["nginx"],"Image":"sha256:x","Volumes":null,"Entrypoint":null,"OnBuild":[],"Labels":null},"container_config":{"Cmd":["/bin/sh","-c","#(nop) CMD [\"nginx\"]"],"OnBuild":null},"docker_version":"20.10.7","rootfs":{"type":"layers","diff_ids":[]}}"##;
    assert!(!declares_onbuild(docker.as_bytes()).unwrap());
    assert_eq!(native(docker).unwrap(), ImagePlatform::LinuxArm64);
}

#[test]
fn manifests_with_non_ascii_member_names_refuse() {
    let parse = |text: &str| parse_manifest(text.as_bytes(), &digest(text.as_bytes())).map(drop);
    let digest_a = format!("sha256:{}", "a".repeat(64));
    // A real-looking OCI index, and a Docker v2 manifest, pass.
    let index = format!(
        r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[{{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"{digest_a}","size":1234,"platform":{{"architecture":"arm64","os":"linux","variant":"v8"}},"annotations":{{"org.opencontainers.image.ref.name":"1"}}}}]}}"#
    );
    assert!(parse(&index).is_ok());
    let manifest = format!(
        r#"{{"schemaVersion":2,"mediaType":"application/vnd.docker.distribution.manifest.v2+json","config":{{"mediaType":"application/vnd.docker.container.image.v1+json","size":1469,"digest":"{digest_a}"}},"layers":[{{"mediaType":"application/vnd.docker.image.rootfs.diff.tar.gzip","size":3623807,"digest":"{digest_a}"}}]}}"#
    );
    assert!(parse(&manifest).is_ok());
    for (from, to) in [
        // top-level index and manifest objects
        ("\"manifests\"", "\"man\u{131}fests\""),
        ("\"schemaVersion\"", "\"\u{17f}chemaVersion\""),
        // descriptor
        ("\"digest\"", "\"d\u{131}gest\""),
        // platform
        ("\"architecture\"", "\"arch\u{131}tecture\""),
        ("\"os\"", "\"o\u{17f}\""),
    ] {
        let variant = index.replace(from, to);
        assert_ne!(variant, index);
        let error = parse(&variant).unwrap_err();
        assert!(error.message.contains("ASCII"), "{variant}: {error:?}");
    }
    for (from, to) in [
        ("\"layers\"", "\"\u{212a}layers\""),
        ("\"size\":1469", "\"\u{17f}ize\":1469"),
    ] {
        let variant = manifest.replace(from, to);
        assert_ne!(variant, manifest);
        assert!(
            parse(&variant).unwrap_err().message.contains("ASCII"),
            "{variant}"
        );
    }
}

/// A single-image manifest whose config and layers declare these sizes.
fn sized_manifest(config: &str, layers: &[&str]) -> String {
    let digest_a = format!("sha256:{}", "a".repeat(64));
    let layers: Vec<String> = layers
        .iter()
        .map(|size| {
            format!(
                r#"{{"mediaType":"application/vnd.oci.image.layer.v1.tar+gzip","digest":"{digest_a}","size":{size}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"{digest_a}","size":{config}}},"layers":[{}]}}"#,
        layers.join(",")
    )
}

#[test]
fn build_bases_are_bounded_by_the_image_budget_before_the_build() {
    let reference = format!("docker.io/library/alpine@sha256:{}", "b".repeat(64));
    let manifest = |text: &str| parse_manifest(text.as_bytes(), &digest(text.as_bytes()));
    let limit = ImagePolicy::default().archive_limit;
    // A normal base passes, also exactly at the budget.
    let normal = manifest(&sized_manifest("1469", &["3623807", "1024"])).unwrap();
    assert!(bounded_build_base(&normal, &reference, limit).is_ok());
    let exact = limit - 100;
    let at_budget = manifest(&sized_manifest("100", &[&exact.to_string()])).unwrap();
    assert!(bounded_build_base(&at_budget, &reference, limit).is_ok());
    // Over the budget, including by overflow: refused naming the base and the total.
    let over = manifest(&sized_manifest("101", &[&exact.to_string()])).unwrap();
    let error = bounded_build_base(&over, &reference, limit).unwrap_err();
    assert_eq!(error.code, "native_build_base_image");
    assert!(error.message.contains(&reference), "{error:?}");
    assert!(
        error.message.contains(&(limit + 1).to_string()),
        "{error:?}"
    );
    assert!(error.message.contains(&limit.to_string()), "{error:?}");
    let huge = u64::MAX.to_string();
    let overflow = manifest(&sized_manifest("1", &[&huge])).unwrap();
    // A layer beyond the acquisition ceiling refuses as a descriptor before any sum.
    let error = bounded_build_base(&overflow, &reference, limit).unwrap_err();
    assert_eq!(error.code, "native_build_base_image");
    assert!(error.message.contains("size limits"), "{error:?}");
    // Too many layers, or none.
    let many: Vec<&str> = vec!["1"; MAX_LAYERS + 1];
    let error = bounded_build_base(
        &manifest(&sized_manifest("1", &many)).unwrap(),
        &reference,
        limit,
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains(&format!("{} layers", MAX_LAYERS + 1)),
        "{error:?}"
    );
    assert!(
        bounded_build_base(
            &manifest(&sized_manifest("1", &[])).unwrap(),
            &reference,
            limit
        )
        .is_err()
    );
}

#[test]
fn build_base_descriptors_are_validated_like_direct_acquisition() {
    let reference = format!("docker.io/library/alpine@sha256:{}", "b".repeat(64));
    let digest_a = format!("sha256:{}", "a".repeat(64));
    let limit = ImagePolicy::default().archive_limit;
    let check = |config_type: &str, layer: &str| {
        let text = format!(
            r#"{{"schemaVersion":2,"config":{{"mediaType":"{config_type}","digest":"{digest_a}","size":1469}},"layers":[{layer}]}}"#
        );
        let manifest = parse_manifest(text.as_bytes(), &digest(text.as_bytes())).unwrap();
        bounded_build_base(&manifest, &reference, limit)
    };
    let layer = |media_type: &str, extra: &str| {
        format!(r#"{{"mediaType":"{media_type}","digest":"{digest_a}","size":1024{extra}}}"#)
    };
    let docker_config = "application/vnd.docker.container.image.v1+json";
    let oci_config = "application/vnd.oci.image.config.v1+json";
    // Normal Docker v2 and OCI layers pass.
    for (config_type, media_type) in [
        (
            docker_config,
            "application/vnd.docker.image.rootfs.diff.tar.gzip",
        ),
        (oci_config, "application/vnd.oci.image.layer.v1.tar+gzip"),
        (oci_config, "application/vnd.oci.image.layer.v1.tar+zstd"),
        (oci_config, "application/vnd.oci.image.layer.v1.tar"),
    ] {
        assert!(
            check(config_type, &layer(media_type, "")).is_ok(),
            "{media_type}"
        );
    }
    // An empty `urls` is treated as absent, as direct acquisition does.
    assert!(
        check(
            oci_config,
            &layer(
                "application/vnd.oci.image.layer.v1.tar+gzip",
                r#","urls":[]"#
            )
        )
        .is_ok()
    );
    for (config_type, bad_layer) in [
        // Foreign-layer URLs.
        (
            oci_config,
            layer(
                "application/vnd.oci.image.layer.v1.tar+gzip",
                r#","urls":["http://100.96.0.1:8080/layer"]"#,
            ),
        ),
        // Foreign and non-distributable layer types.
        (
            docker_config,
            layer(
                "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip",
                "",
            ),
        ),
        (
            oci_config,
            layer(
                "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip",
                "",
            ),
        ),
        // Unknown layer type, and an invalid layer digest.
        (oci_config, layer("application/vnd.example.layer", "")),
        (
            oci_config,
            r#"{"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"md5:x","size":1}"#
                .to_owned(),
        ),
        // A config descriptor that is not an image configuration.
        (
            "application/vnd.example.config+json",
            layer("application/vnd.oci.image.layer.v1.tar", ""),
        ),
    ] {
        let error = check(config_type, &bad_layer).unwrap_err();
        assert_eq!(error.code, "native_build_base_image", "{bad_layer}");
        assert!(error.message.contains(&reference), "{error:?}");
        assert!(!error.message.contains("100.96.0.1"), "{error:?}");
    }
}

#[test]
fn descriptor_sizes_must_be_present_unsigned_integers() {
    let manifest = |text: &str| parse_manifest(text.as_bytes(), &digest(text.as_bytes())).map(drop);
    assert!(manifest(&sized_manifest("1469", &["1024"])).is_ok());
    for size in ["-1", "1.5", "\"1024\"", "null", "1e3"] {
        assert!(
            manifest(&sized_manifest("1469", &[size])).is_err(),
            "layer {size}"
        );
        assert!(
            manifest(&sized_manifest(size, &["1024"])).is_err(),
            "config {size}"
        );
    }
    let missing = sized_manifest("1469", &["1024"]).replace(r#","size":1024"#, "");
    assert!(manifest(&missing).is_err());
}

#[test]
fn manifest_members_must_be_spelled_exactly_once() {
    let parse = |text: &str| parse_manifest(text.as_bytes(), &digest(text.as_bytes())).map(drop);
    let descriptor = format!(
        r#"{{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"sha256:{}","size":2,"platform":{{"os":"linux","architecture":"arm64"}}}}"#,
        "a".repeat(64)
    );
    let index = format!(r#"{{"schemaVersion":2,"manifests":[{descriptor}]}}"#);
    assert!(parse(&index).is_ok());
    for variant in [
        index.replace("\"manifests\"", "\"Manifests\""),
        index.replace("\"schemaVersion\"", "\"SchemaVersion\""),
        index.replace("\"digest\"", "\"Digest\""),
        index.replace("\"architecture\"", "\"ARCHITECTURE\""),
        index.replace(r#""os":"linux""#, r#""os":"linux","OS":"windows""#),
        format!(r#"{{"schemaVersion":2,"manifests":[{descriptor}],"MANIFESTS":[]}}"#),
        format!(
            r#"{{"schemaVersion":2,"manifests":[{descriptor}],"config":{descriptor},"Config":{descriptor}}}"#
        ),
    ] {
        let error = parse(&variant).unwrap_err();
        assert!(error.message.contains("exact case"), "{variant}: {error:?}");
    }
}

#[test]
fn image_platform_fields_are_read_like_the_engine_and_refuse_repetition() {
    let native = |config: &str| config_platform(config.as_bytes(), PlatformPolicy::Native, None);
    // A case variant the engine accepts is read, not missed.
    assert_eq!(
        native(r#"{"OS":"linux","Architecture":"arm64"}"#).unwrap(),
        ImagePlatform::LinuxArm64
    );
    assert!(native(r#"{"OS":"linux","Architecture":"amd64"}"#).is_err());
    // A repeated field could mean another platform to the engine: refused.
    for config in [
        r#"{"os":"linux","architecture":"arm64","Architecture":"amd64"}"#,
        r#"{"os":"linux","architecture":"arm64","architecture":"amd64"}"#,
        r#"{"os":"linux","OS":"windows","architecture":"arm64"}"#,
        r#"{"os":"linux","architecture":"arm64","variant":"v8","VARIANT":"v7"}"#,
    ] {
        let error = native(config).unwrap_err();
        assert!(
            error.message.contains("more than once"),
            "{config}: {error:?}"
        );
    }
}

#[test]
fn retry_token_and_manifest_stalled_headers_within_deadline() {
    retry_registry_preheader_failure(false);
}

#[test]
fn retry_token_and_manifest_closed_connection_within_deadline() {
    retry_registry_preheader_failure(true);
}

fn retry_registry_preheader_failure(close: bool) {
    for token in [true, false] {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let fixture = Registry::serve(Box::new(move |_, _| {
            if counted.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                if close {
                    return Reply::before_headers();
                }
                // Let the client's own deadline end this attempt. The server
                // can accept the retry even while the first socket stays open.
                return Reply::before_headers().stall();
            }
            Reply::new(
                200,
                if token {
                    r#"{"token":"fixture"}"#
                } else {
                    "manifest"
                },
            )
        }));
        let docker = empty_docker();
        let policy = fixture.policy(&docker);
        let mut fetch = loopback_fetch(fixture.port, &policy);
        fetch.request_timeout = Duration::from_secs(1);
        fetch.deadline = Instant::now() + Duration::from_secs(10);
        if token {
            assert_eq!(
                fetch
                    .token(&fetch.registry.origin.join("/token").unwrap(), None, None)
                    .unwrap()
                    .as_str(),
                "fixture"
            );
        } else {
            assert_eq!(fetch.manifest("latest").unwrap(), b"manifest");
        }
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    }
}

#[test]
fn retry_blob_closed_connection_and_name_the_host_when_it_keeps_failing() {
    // A config blob whose first request loses its connection is fetched on retry.
    let body = br#"{"architecture":"arm64","os":"linux"}"#;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let fixture = Registry::serve(Box::new(move |_, _| {
        if counted.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
            return Reply::before_headers();
        }
        Reply::new(200, std::str::from_utf8(body).unwrap())
    }));
    let docker = empty_docker();
    let policy = fixture.policy(&docker);
    let fetch = loopback_fetch(fixture.port, &policy);
    let descriptor = Descriptor {
        digest: digest(body),
        size: body.len() as u64,
        media_type: String::new(),
        platform: None,
        urls: Vec::new(),
    };
    assert_eq!(fetch.object("blobs", &descriptor).unwrap(), body);
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    // A blob host that never answers is named, with its attempt count.
    let (_reservation, address) = closing_loopback_tcp();
    let policy = loopback_policy(address.port(), &docker);
    let fetch = loopback_fetch(address.port(), &policy);
    let failure = fetch.object("blobs", &descriptor).unwrap_err();
    assert_eq!(failure.code, "registry_image");
    assert!(failure.message.contains("127.0.0.1"), "{}", failure.message);
    assert!(
        failure.message.contains("3 attempt(s)"),
        "{}",
        failure.message
    );
}

#[test]
fn retry_registry_permanent_failure_names_host_and_attempts() {
    let (_reservation, address) = closing_loopback_tcp();
    let docker = empty_docker();
    let policy = loopback_policy(address.port(), &docker);
    let fetch = loopback_fetch(address.port(), &policy);
    let start = Instant::now();
    let failure = fetch
        .token(&fetch.registry.origin.join("/token").unwrap(), None, None)
        .unwrap_err();
    assert!(failure.message.contains("127.0.0.1"));
    assert!(failure.message.contains("3 attempt(s)"));
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn explicit_refresh_reports_a_typed_rate_limit_once_without_the_response_body() {
    let registry = Registry::serve(Box::new(|_, _| {
        Reply::new(429, "private registry response")
    }));
    let docker = empty_docker();
    let mut policy = registry.policy(&docker);
    policy.tag_mode = crate::provider::image_policy::ImageTagMode::Refresh;
    let tagged = format!("{}/{REPOSITORY}:latest", registry.domain());
    let failure = resolve(&tagged, &policy).unwrap_err();
    let json = serde_json::to_value(failure).unwrap();
    assert_eq!(json["code"], "registry_image");
    assert_eq!(json["cause_code"], "registry_http_429");
    assert!(!json.to_string().contains("private registry response"));
    assert_eq!(registry.requests().len(), 1);
}

#[test]
fn retry_does_not_replay_http_refusals_or_invalid_token_bodies() {
    for (status, body) in [
        (403, "refused"),
        (429, "slow down"),
        (500, "failed"),
        (200, "invalid json"),
    ] {
        let fixture = Registry::serve(Box::new(move |_, _| Reply::new(status, body)));
        let docker = empty_docker();
        let policy = fixture.policy(&docker);
        let named = named(&format!("{}/{REPOSITORY}:latest", fixture.domain())).unwrap();
        let registry = super::registry(&named, &policy).unwrap();
        let fetch = Fetch::new(&registry, REPOSITORY, &policy).unwrap();
        assert!(
            fetch
                .token(&registry.origin.join("/token").unwrap(), None, None)
                .is_err()
        );
        assert_eq!(fixture.requests().len(), 1);
    }
}

#[test]
fn retry_does_not_replay_oauth_refresh_posts() {
    let (_reservation, address) = closing_loopback_tcp();
    let docker = empty_docker();
    let policy = loopback_policy(address.port(), &docker);
    let fetch = loopback_fetch(address.port(), &policy);
    let credential = Credential::IdentityToken(Zeroizing::new("fixture-refresh".into()));
    let failure = fetch
        .token(
            &fetch.registry.origin.join("/token").unwrap(),
            None,
            Some(&credential),
        )
        .unwrap_err();
    assert!(failure.message.contains("1 attempt(s)"));
    let json = serde_json::to_value(failure).unwrap();
    assert_eq!(json["network_request"]["attempts"], 1);
    assert!(!json.to_string().contains("fixture-refresh"));
}

#[test]
fn retry_expired_registry_deadline_still_names_host_and_attempt_count() {
    let fixture = Registry::serve(Box::new(|_, _| Reply::new(200, "unused")));
    let docker = empty_docker();
    let policy = fixture.policy(&docker);
    let named = named(&format!("{}/{REPOSITORY}:latest", fixture.domain())).unwrap();
    let registry = super::registry(&named, &policy).unwrap();
    let mut fetch = Fetch::new(&registry, REPOSITORY, &policy).unwrap();
    fetch.deadline = Instant::now();
    for failure in [
        fetch
            .token(&registry.origin.join("/token").unwrap(), None, None)
            .unwrap_err(),
        fetch.manifest("latest").unwrap_err(),
    ] {
        let json = serde_json::to_value(failure).unwrap();
        assert_eq!(json["network_request"]["host"], "127.0.0.1");
        assert_eq!(json["network_request"]["attempts"], 0);
    }
    assert!(fixture.requests().is_empty());
}

/// Temporary layer files left in `directory` (there must never be any).
fn layer_temporaries(directory: &Path) -> Vec<String> {
    fs::read_dir(directory)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(".hack-layer-"))
        .collect()
}

/// The fixture image, with every `/storage/` (layer body) request for `layer` answered
/// by `body` from its request number (from 0) and the layer's true bytes.
fn layer_registry(
    content: &Content,
    layer: usize,
    body: impl Fn(usize, &[u8]) -> Reply + Send + 'static,
) -> (Registry, Arc<std::sync::atomic::AtomicUsize>) {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let content = content.clone();
    let path = format!("/storage/{}", content.layer_digests[layer]);
    let registry = Registry::serve(Box::new(move |request, port| {
        if request.path == path {
            let n = counted.fetch_add(1, AtomicOrdering::SeqCst);
            let bytes = &content.blobs[&content.layer_digests[layer]];
            return body(n, bytes);
        }
        respond(&content, Auth::None, false, port, request)
    }));
    (registry, calls)
}

fn pinned_reference(registry: &Registry, content: &Content) -> String {
    format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    )
}

#[test]
fn a_layer_body_that_drops_mid_transfer_once_is_downloaded_again_and_published() {
    let content = content();
    let (registry, calls) = layer_registry(&content, 0, |n, bytes| {
        let reply = Reply::new(200, bytes.to_vec());
        if n == 0 {
            reply.cut(bytes.len() / 2)
        } else {
            reply
        }
    });
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let output = Output::new();
    let acquired = acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap();
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    assert_eq!(
        image_load::validate_file(
            &output.archive(),
            &acquired.archive_sha256,
            &acquired.image_id,
            &policy
        )
        .unwrap(),
        acquired.archive_bytes
    );
    // Only the archive remains: no temporary layer or archive file.
    assert_eq!(output.entries(), 1);
}

#[test]
fn a_layer_body_that_always_drops_fails_after_bounded_attempts_naming_host_and_reason() {
    let content = content();
    let (registry, calls) = layer_registry(&content, 1, |_, bytes| {
        Reply::new(200, bytes.to_vec()).cut(bytes.len() - 7)
    });
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let output = Output::new();
    let failure = acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap_err();
    assert_eq!(failure.code, "registry_image");
    assert_eq!(calls.load(AtomicOrdering::SeqCst), ATTEMPTS);
    assert!(
        failure
            .message
            .contains("connection ended before the whole layer arrived")
            && failure
                .message
                .contains("Host 127.0.0.1 after 3 attempt(s)"),
        "{}",
        failure.message
    );
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(
        json["network_request"],
        serde_json::json!({"version": 2, "host": "127.0.0.1", "attempts": 3, "reason": "short_read"})
    );
    // Nothing is published and no temporary file is left.
    assert_eq!(output.entries(), 0);
}

#[test]
fn a_layer_that_never_matches_its_digest_stops_after_bounded_attempts() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, true);
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let output = Output::new();
    let failure = acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap_err();
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(json["network_request"]["reason"], "digest_mismatch");
    assert_eq!(json["network_request"]["attempts"], 3);
    // Each concurrent layer stops within `ATTEMPTS`, and at least one reaches `ATTEMPTS`
    // before aborting its sibling.
    let requests = registry.requests();
    let storage = |digest: &str| {
        requests
            .iter()
            .filter(|r| r.path == format!("/storage/{digest}"))
            .count()
    };
    let first = storage(&content.layer_digests[0]);
    let second = storage(&content.layer_digests[1]);
    assert!(first <= ATTEMPTS && second <= ATTEMPTS, "{first}, {second}");
    assert!(first == ATTEMPTS || second == ATTEMPTS, "{first}, {second}");
    assert_eq!(output.entries(), 0);
}

#[test]
fn a_size_that_disagrees_with_the_descriptor_is_named_as_a_size_mismatch() {
    let content = content();
    let (registry, _) = layer_registry(&content, 0, |_, bytes| {
        let mut longer = bytes.to_vec();
        longer.push(0);
        Reply::new(200, longer)
    });
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let output = Output::new();
    let failure = acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap_err();
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(json["network_request"]["reason"], "size_mismatch");
    assert_eq!(output.entries(), 0);
}

#[test]
fn a_transient_status_is_retried_and_a_persistent_one_is_named_with_its_code() {
    let content = content();
    let (registry, calls) = layer_registry(&content, 0, |n, bytes| {
        if n == 0 {
            Reply::new(503, "busy")
        } else {
            Reply::new(200, bytes.to_vec())
        }
    });
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let output = Output::new();
    acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap();
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);

    let (registry, calls) = layer_registry(&content, 0, |_, _| Reply::new(502, "bad gateway"));
    let policy = registry.policy(&docker);
    let output = Output::new();
    let failure = acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap_err();
    assert_eq!(calls.load(AtomicOrdering::SeqCst), ATTEMPTS);
    assert!(
        failure
            .message
            .contains("answered HTTP 502. Host 127.0.0.1 after 3 attempt(s)"),
        "{}",
        failure.message
    );
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(
        json["network_request"],
        serde_json::json!({"version": 2, "host": "127.0.0.1", "attempts": 3, "reason": "http_status", "status": 502})
    );
    assert_eq!(output.entries(), 0);

    // A status another attempt cannot change is not replayed.
    let (registry, calls) = layer_registry(&content, 0, |_, _| Reply::new(410, "gone"));
    let policy = registry.policy(&docker);
    let failure = acquire(
        &pinned_reference(&registry, &content),
        &output.archive(),
        &policy,
        policy.archive_limit,
    )
    .unwrap_err();
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
        failure.message,
        "A registry layer transfer failed: the registry answered HTTP 410. Host 127.0.0.1 after 1 attempt(s)."
    );
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(json["network_request"]["status"], 410);
    assert_eq!(json["network_request"]["attempts"], 1);
    assert_eq!(output.entries(), 0);
}

/// A `Fetch` for `fixture` and a layer descriptor for `bytes`.
fn layer_fetch<'a>(
    fixture: &Registry,
    policy: &'a ImagePolicy,
    bytes: &[u8],
) -> (Fetch<'a>, Descriptor) {
    let named = named(&format!("{}/{REPOSITORY}:latest", fixture.domain())).unwrap();
    let registry = super::registry(&named, policy).unwrap();
    let fetch = Fetch::new(&registry, REPOSITORY, policy).unwrap();
    let descriptor = Descriptor {
        digest: digest(bytes),
        size: bytes.len() as u64,
        media_type: String::new(),
        platform: None,
        urls: Vec::new(),
    };
    (fetch, descriptor)
}

#[test]
fn a_stalled_layer_body_times_out_within_its_attempt_limit() {
    let bytes: Vec<u8> = (0..20_000_u32).map(|n| (n % 7) as u8).collect();
    let body = bytes.clone();
    let fixture = Registry::serve(Box::new(move |_, _| {
        Reply::new(200, body.clone()).cut(100).stall()
    }));
    let docker = empty_docker();
    let policy = fixture.policy(&docker);
    let (mut fetch, descriptor) = layer_fetch(&fixture, &policy, &bytes);
    fetch.request_timeout = Duration::from_millis(200);
    fetch.deadline = Instant::now() + Duration::from_secs(10);
    let directory = Output::new();
    let start = Instant::now();
    let failure = fetch.layer(&descriptor, &directory.0).err().unwrap();
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(json["network_request"]["reason"], "timeout");
    assert_eq!(json["network_request"]["attempts"], 3);
    // Three 200 ms attempts and their backoff, far below the 10 s deadline.
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert!(layer_temporaries(&directory.0).is_empty());
}

#[test]
fn the_deadline_reached_mid_retry_ends_the_layer_without_extending_it() {
    let bytes: Vec<u8> = (0..20_000_u32).map(|n| (n % 11) as u8).collect();
    let body = bytes.clone();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let fixture = Registry::serve(Box::new(move |_, _| {
        let reply = Reply::new(200, body.clone()).cut(100);
        if counted.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
            // The first attempt ends at once; the second outlives the deadline.
            reply
        } else {
            reply.stall()
        }
    }));
    let docker = empty_docker();
    let policy = fixture.policy(&docker);
    let (mut fetch, descriptor) = layer_fetch(&fixture, &policy, &bytes);
    let deadline = Instant::now() + Duration::from_millis(1200);
    fetch.deadline = deadline;
    let directory = Output::new();
    let failure = fetch.layer(&descriptor, &directory.0).err().unwrap();
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(
        json["network_request"],
        serde_json::json!({"version": 2, "host": "127.0.0.1", "attempts": 2, "reason": "deadline"})
    );
    assert!(
        failure.message.contains("image acquisition deadline"),
        "{}",
        failure.message
    );
    // The second attempt's limit was what remained of the deadline, and no backoff
    // runs past it: the layer ends with the deadline, not a 500 ms backoff later.
    let overrun = Instant::now().saturating_duration_since(deadline);
    assert!(overrun < Duration::from_millis(450), "{overrun:?}");
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    assert!(layer_temporaries(&directory.0).is_empty());

    // An expired deadline makes no request at all.
    let before = calls.load(AtomicOrdering::SeqCst);
    fetch.deadline = Instant::now();
    let failure = fetch.layer(&descriptor, &directory.0).err().unwrap();
    let json = serde_json::to_value(&failure).unwrap();
    assert_eq!(json["network_request"]["attempts"], 0);
    assert_eq!(json["network_request"]["reason"], "deadline");
    assert_eq!(calls.load(AtomicOrdering::SeqCst), before);
}

#[test]
fn a_verified_layer_file_is_removed_when_it_is_dropped() {
    let bytes = b"layer bytes".to_vec();
    let body = bytes.clone();
    let fixture = Registry::serve(Box::new(move |_, _| Reply::new(200, body.clone())));
    let docker = empty_docker();
    let policy = fixture.policy(&docker);
    let (fetch, descriptor) = layer_fetch(&fixture, &policy, &bytes);
    let directory = Output::new();
    let mut downloaded = fetch.layer(&descriptor, &directory.0).unwrap();
    let mut read = Vec::new();
    downloaded.file.read_to_end(&mut read).unwrap();
    assert_eq!(read, bytes);
    assert_eq!(layer_temporaries(&directory.0).len(), 1);
    drop(downloaded);
    assert!(layer_temporaries(&directory.0).is_empty());
}

#[test]
fn stored_index_proof_binds_raw_metadata_and_the_selected_platform() {
    let fixture = content();
    let reference = format!("docker.io/fixture/image@{}", fixture.index_digest);
    let intact = || {
        ManifestProof::new(
            fixture.manifests[&fixture.index_digest].1.clone(),
            Some(fixture.manifests[&fixture.manifest_digest].1.clone()),
            fixture.blobs[&fixture.config_digest].clone(),
        )
        .unwrap()
    };
    let verify =
        |proof: &ManifestProof| proof.verified_config(&reference, PlatformPolicy::PreferNative);
    assert_eq!(
        verify(&intact()).unwrap(),
        (ImagePlatform::LinuxArm64, fixture.config_digest.clone())
    );
    assert!(
        intact()
            .verified_config(&reference, PlatformPolicy::Amd64)
            .is_err(),
        "another platform must select a different descriptor"
    );
    for field in [0, 1, 2] {
        let mut changed = intact();
        // Legal JSON whitespace changes the original bytes without changing their parsed value.
        match field {
            0 => changed.initial.push(' '),
            1 => changed.child.as_mut().unwrap().push(' '),
            _ => changed.config.push(' '),
        }
        assert!(verify(&changed).is_err(), "changed component {field}");
    }
}

#[test]
fn admit_batch_normalizes_in_order_and_refuses_invalid_references() {
    let references = vec!["alpine:3.21".to_owned(), "ghcr.io/example/app:1".to_owned()];
    let admitted = admit_batch(&references, &ImagePolicy::default()).unwrap();
    assert_eq!(admitted.len(), 2);
    assert_eq!(admitted[0].reference, "docker.io/library/alpine:3.21");
    assert_eq!(admitted[1].reference, "ghcr.io/example/app:1");

    let empty = admit_batch(&[], &ImagePolicy::default()).unwrap();
    assert!(empty.is_empty());

    let bad = vec![
        "alpine:3.21".to_owned(),
        "localhost:5000/private-canary:1".to_owned(),
    ];
    let error = admit_batch(&bad, &ImagePolicy::default()).unwrap_err();
    assert_eq!(error.code, "registry_image");
    assert!(!error.message.contains("canary"));
}

#[test]
fn cold_acquire_and_prevalidated_load_decompresses_each_layer_once_with_zero_extra_archive_passes()
{
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, false);
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let output = Output::new();
    let pin = pinned_reference(&registry, &content);

    // Cold acquire verifies the owned temporary archive's on-disk SHA-256 once before
    // publication (1 linear hash pass) and decompresses each compressed layer (1 zstd +
    // 1 gzip) exactly once.
    let (acquired, acquire_passes, acquire_decodes) =
        image_load::tests::archive_passes_and_decodes(|| {
            acquire(&pin, &output.archive(), &policy, policy.archive_limit)
        });
    let acquired = acquired.unwrap();
    assert_eq!(acquire_passes, 1);
    assert_eq!(acquire_decodes, content.layer_digests.len() as u32);
    let streamed = acquired
        .validated
        .clone()
        .expect("acquire must produce prevalidated metadata");

    // Streamed Validated block digests and length match an independent full-file validation.
    let independent = image_load::validate_file_for(
        &output.archive(),
        &acquired.archive_sha256,
        &acquired.image_id,
        &policy,
        acquired.platform,
    )
    .unwrap();
    assert_eq!(streamed.length, independent.length);
    assert_eq!(streamed.blocks_for_test(), independent.blocks_for_test());

    // Prevalidated import skips Pass 4 (0 archive passes, 0 host layer decompressions)
    // while HeldTail still streams and verifies every byte.
    let root = crate::unique_test_root(&std::env::temp_dir(), "cold-prevalidated-load");
    let candidate = crate::Candidate::discover(&root).unwrap();
    let archive_path = output.archive();
    let cached = image_load::CachedArchive {
        path: &archive_path,
        sha: &acquired.archive_sha256,
        image: &acquired.image_id,
        bytes: acquired.archive_bytes,
        pin: &pin,
        platform: acquired.platform,
        recorded_config: None,
        require_present: false,
        prevalidated: Some(streamed.clone()),
    };
    let (loaded, load_passes, load_decodes, uploads) =
        image_load::tests::import_prevalidated_for_test(&candidate, &cached, &policy, false);
    assert_eq!(loaded.unwrap().phase, "content-id-verified");
    assert_eq!(load_passes, 0);
    assert_eq!(load_decodes, 0);
    assert_eq!(uploads, 1);
    std::fs::remove_dir_all(&root).unwrap();

    // Tampering on disk between acquire and import is still caught by HeldTail.
    let mut tampered_bytes = fs::read(&archive_path).unwrap();
    *tampered_bytes.last_mut().unwrap() ^= 1;
    fs::write(&archive_path, tampered_bytes).unwrap();
    let tamper_root = crate::unique_test_root(&std::env::temp_dir(), "cold-prevalidated-tamper");
    let tamper_candidate = crate::Candidate::discover(&tamper_root).unwrap();
    let (refused, tamper_passes, tamper_decodes, tamper_uploads) =
        image_load::tests::import_prevalidated_for_test(&tamper_candidate, &cached, &policy, false);
    assert_eq!(refused.err().unwrap().code, "image_archive");
    assert_eq!(tamper_passes, 0);
    assert_eq!(tamper_decodes, 0);
    assert_eq!(tamper_uploads, 1);
    std::fs::remove_dir_all(&tamper_root).unwrap();
}

/// Multi-threaded loopback server so parallel layer downloads genuinely overlap in flight.
struct ConcurrentRegistry {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

type ConcurrentHandler = Arc<dyn Fn(&Request, u16) -> Reply + Send + Sync>;

impl ConcurrentRegistry {
    fn serve(handler: ConcurrentHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_log, thread_stop) = (log.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut workers = Vec::new();
            for stream in listener.incoming() {
                if thread_stop.load(AtomicOrdering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                let handler = handler.clone();
                let log = thread_log.clone();
                workers.push(std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let Some(request) = read_request(&stream) else {
                        return;
                    };
                    log.lock().unwrap().push(request.clone());
                    let reply = handler(&request, port);
                    if reply.status == 0 {
                        return;
                    }
                    let mut out = format!(
                        "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n",
                        reply.status,
                        reply.body.len()
                    );
                    for (name, value) in &reply.headers {
                        out.push_str(&format!("{name}: {value}\r\n"));
                    }
                    out.push_str("\r\n");
                    let mut stream = stream;
                    let _ = stream.write_all(out.as_bytes());
                    let end = reply.cut.unwrap_or(reply.body.len());
                    let _ = stream.write_all(&reply.body[..end]);
                    let _ = stream.flush();
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Self {
            port,
            log,
            stop,
            thread: Some(thread),
        }
    }

    fn domain(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn policy(&self, docker: &DockerFixture) -> ImagePolicy {
        let mut policy = docker.policy();
        policy.local_registries = vec![LocalRegistry {
            domain: self.domain(),
            plain_http: true,
        }];
        policy
    }

    fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for ConcurrentRegistry {
    fn drop(&mut self) {
        self.stop.store(true, AtomicOrdering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Build a 6-layer OCI single-image manifest (alternating gzip and zstd) for testing
/// bounded parallel downloads, deterministic ordering, cancellation, and budget enforcement.
fn six_layer_content(wrong_diff_index: Option<usize>) -> Content {
    let payloads: Vec<Vec<u8>> = (0..6_u32)
        .map(|layer| {
            (0..16_000_u32)
                .map(|n| ((n + layer * 37) % 251) as u8)
                .collect()
        })
        .collect();
    let layers: Vec<(&str, Vec<u8>)> = payloads
        .iter()
        .enumerate()
        .map(|(i, payload)| {
            if i % 2 == 0 {
                (
                    "application/vnd.oci.image.layer.v1.tar+gzip",
                    compress(Layer::Gzip, payload),
                )
            } else {
                (
                    "application/vnd.oci.image.layer.v1.tar+zstd",
                    compress(Layer::Zstd, payload),
                )
            }
        })
        .collect();
    let diff_ids: Vec<String> = payloads
        .iter()
        .enumerate()
        .map(|(i, payload)| {
            if wrong_diff_index == Some(i) {
                format!("sha256:{}", "0".repeat(64))
            } else {
                digest(payload)
            }
        })
        .collect();
    let config = serde_json::to_vec(&serde_json::json!({
        "architecture": "arm64",
        "os": "linux",
        "rootfs": {"type": "layers", "diff_ids": diff_ids},
    }))
    .unwrap();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": descriptor("application/vnd.oci.image.config.v1+json", &config),
        "layers": layers.iter().map(|(t, b)| descriptor(t, b)).collect::<Vec<_>>(),
    }))
    .unwrap();
    let mut manifests = BTreeMap::new();
    let manifest_digest = digest(&manifest);
    manifests.insert(
        manifest_digest.clone(),
        (
            "application/vnd.oci.image.manifest.v1+json".into(),
            manifest,
        ),
    );
    let mut blobs = BTreeMap::new();
    let config_digest = digest(&config);
    blobs.insert(config_digest.clone(), config);
    let mut layer_digests = Vec::new();
    for (_, bytes) in layers {
        let d = digest(&bytes);
        layer_digests.push(d.clone());
        blobs.insert(d, bytes);
    }
    Content {
        manifests,
        blobs,
        tag: "v6".into(),
        index_digest: manifest_digest.clone(),
        manifest_digest,
        config_digest,
        layer_digests,
    }
}

#[test]
fn parallel_layer_downloads_run_concurrently_preserve_deterministic_tar_order_and_respect_limits() {
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Overlap {
        active: usize,
        overlapped: bool,
        later_finished: bool,
    }

    let content = six_layer_content(None);
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let overlap_lock = Arc::new((Mutex::new(Overlap::default()), std::sync::Condvar::new()));

    let serve_content = content.clone();
    let serve_max = max_in_flight.clone();
    let serve_overlap = overlap_lock.clone();
    let registry = ConcurrentRegistry::serve(Arc::new(move |request, _port| {
        if let Some(reference) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/manifests/"))
        {
            return match serve_content.manifests.get(reference) {
                Some((media_type, bytes)) => {
                    Reply::new(200, bytes.clone()).header("Content-Type", media_type.clone())
                }
                None => Reply::new(404, "{}"),
            };
        }
        if let Some(blob) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/blobs/"))
        {
            if blob == serve_content.config_digest {
                return Reply::new(200, serve_content.blobs[blob].clone());
            }
            if let Some(index) = serve_content.layer_digests.iter().position(|d| d == blob) {
                let (lock, cv) = &*serve_overlap;
                {
                    let mut state = lock.lock().unwrap();
                    state.active += 1;
                    serve_max.fetch_max(state.active, AtomicOrdering::SeqCst);
                    if state.active >= 2 {
                        state.overlapped = true;
                        cv.notify_all();
                    }
                    // Hold the first arriving layer until a sibling overlaps in flight,
                    // and hold layer 0 until a later layer finishes so out-of-order
                    // completion is always exercised.
                    if !state.overlapped {
                        state = cv
                            .wait_timeout_while(state, Duration::from_secs(2), |s| !s.overlapped)
                            .unwrap()
                            .0;
                    }
                    if index == 0 && !state.later_finished {
                        let _ = cv.wait_timeout_while(state, Duration::from_secs(2), |s| {
                            !s.later_finished
                        });
                    }
                }
                let body = serve_content.blobs[blob].clone();
                {
                    let mut state = lock.lock().unwrap();
                    state.active -= 1;
                    if index > 0 {
                        state.later_finished = true;
                        cv.notify_all();
                    }
                }
                return Reply::new(200, body);
            }
        }
        Reply::new(404, "{}")
    }));

    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let pin = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let out1 = Output::new();
    let ((acquired1, requests1), passes1, decodes1) =
        image_load::tests::archive_passes_and_decodes(|| {
            count_requests(|| acquire(&pin, &out1.archive(), &policy, policy.archive_limit))
        });
    let acquired1 = acquired1.unwrap();
    let peak = max_in_flight.load(AtomicOrdering::SeqCst);
    assert!(
        (2..=MAX_LAYER_CONCURRENCY).contains(&peak),
        "expected bounded concurrency in 2..={MAX_LAYER_CONCURRENCY}, got {peak}"
    );
    assert_eq!(passes1, 1);
    assert_eq!(decodes1, 6);
    // 1 manifest + 1 config + 6 layer blobs = 8 requests (including worker threads).
    assert_eq!(requests1, 8);

    // Deterministic tar member order and byte-for-byte reproducibility across runs.
    let out2 = Output::new();
    let acquired2 = acquire(&pin, &out2.archive(), &policy, policy.archive_limit).unwrap();
    assert_eq!(acquired1.archive_sha256, acquired2.archive_sha256);
    assert_eq!(
        fs::read(out1.archive()).unwrap(),
        fs::read(out2.archive()).unwrap()
    );
    let mut tar = tar::Archive::new(fs::File::open(out1.archive()).unwrap());
    let members: Vec<String> = tar
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let config_name = format!(
        "{}.json",
        content.config_digest.trim_start_matches("sha256:")
    );
    assert_eq!(
        members,
        vec![
            config_name,
            "layer-0.tar.gz".into(),
            "layer-1.tar.zst".into(),
            "layer-2.tar.gz".into(),
            "layer-3.tar.zst".into(),
            "layer-4.tar.gz".into(),
            "layer-5.tar.zst".into(),
            "manifest.json".into(),
        ]
    );

    // Sliding-window cancellation: when layer 0 fails immediately with 404, layers beyond
    // the initial `MAX_LAYER_CONCURRENCY` window (indices 4 and 5) are never requested.
    let cancel_content = content.clone();
    let cancel_registry = ConcurrentRegistry::serve(Arc::new(move |request, _port| {
        if let Some(reference) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/manifests/"))
        {
            return match cancel_content.manifests.get(reference) {
                Some((media_type, bytes)) => {
                    Reply::new(200, bytes.clone()).header("Content-Type", media_type.clone())
                }
                None => Reply::new(404, "{}"),
            };
        }
        if let Some(blob) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/blobs/"))
        {
            if blob == cancel_content.config_digest {
                return Reply::new(200, cancel_content.blobs[blob].clone());
            }
            if blob == cancel_content.layer_digests[0] {
                return Reply::new(404, "{}");
            }
            if let Some(bytes) = cancel_content.blobs.get(blob) {
                std::thread::sleep(Duration::from_millis(50));
                return Reply::new(200, bytes.clone());
            }
        }
        Reply::new(404, "{}")
    }));
    let cancel_policy = cancel_registry.policy(&docker);
    let cancel_pin = format!(
        "{}/{REPOSITORY}@{}",
        cancel_registry.domain(),
        content.index_digest
    );
    let cancel_out = Output::new();
    let err = acquire(
        &cancel_pin,
        &cancel_out.archive(),
        &cancel_policy,
        cancel_policy.archive_limit,
    )
    .unwrap_err();
    assert_eq!(err.code, "registry_image_not_found");
    assert_eq!(cancel_out.entries(), 0);
    let cancel_requests = cancel_registry.requests();
    for skipped in &content.layer_digests[MAX_LAYER_CONCURRENCY..] {
        assert!(
            !cancel_requests.iter().any(|r| r.path.ends_with(skipped)),
            "layer beyond concurrency window should not be requested after failure: {skipped}"
        );
    }

    // Wrong diff_id on layer 3 refuses with `image_archive` and leaves no output.
    let bad_diff = six_layer_content(Some(3));
    let bad_diff_registry = Registry::start(bad_diff.clone(), Auth::None, false);
    let bad_diff_policy = bad_diff_registry.policy(&docker);
    let bad_diff_out = Output::new();
    let err = acquire(
        &pinned_reference(&bad_diff_registry, &bad_diff),
        &bad_diff_out.archive(),
        &bad_diff_policy,
        bad_diff_policy.archive_limit,
    )
    .unwrap_err();
    assert_eq!(err.code, "image_archive");
    assert_eq!(bad_diff_out.entries(), 0);

    // Cumulative expanded_limit across concurrent layers refuses cleanly.
    let mut tight_policy = policy;
    tight_policy.expanded_limit = 50_000; // 6 * 16_000 = 96_000 > 50_000
    let tight_out = Output::new();
    let err = acquire(
        &pin,
        &tight_out.archive(),
        &tight_policy,
        tight_policy.archive_limit,
    )
    .unwrap_err();
    assert_eq!(err.code, "image_archive");
    assert_eq!(tight_out.entries(), 0);
}

fn flip_one_byte_in_place(path: &Path) {
    use std::io::{Seek, SeekFrom};
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let mut byte = [0_u8; 1];
    file.read_exact(&mut byte).unwrap();
    byte[0] ^= 1;
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(&byte).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn tagged_cache_pull_publishes_only_verified_archives_for_offline_use() {
    use crate::provider::{image_ensure, image_policy::ImageTagMode, image_tag_store::TagSource};

    let root = Output::new();
    let candidate = crate::Candidate::discover(&root.0).unwrap();
    let original = content();
    let original_id = original.config_digest.clone();
    let mut replacement = six_layer_content(None);
    replacement.tag.clone_from(&original.tag);
    let new_id = replacement.config_digest.clone();
    let changed = Arc::new(AtomicBool::new(false));
    let switch = changed.clone();
    let registry = Registry::serve(Box::new(move |request, port| {
        let current = if switch.load(AtomicOrdering::SeqCst) {
            &replacement
        } else {
            &original
        };
        respond(current, Auth::None, false, port, request)
    }));
    let docker = empty_docker();
    let mut refresh = registry.policy(&docker);
    refresh.tag_mode = ImageTagMode::Refresh;
    let mut offline = refresh.clone();
    offline.tag_mode = ImageTagMode::Offline;
    let reference = format!("{}/{REPOSITORY}:v1", registry.domain());
    let pull = || image_ensure::cache(&candidate, &reference, &refresh, PlatformPolicy::Native);
    let replay = || {
        let reopened = crate::Candidate::discover(&root.0).unwrap();
        let before = registry.requests().len();
        let result = image_ensure::cache(&reopened, &reference, &offline, PlatformPolicy::Native);
        assert_eq!(registry.requests().len(), before);
        result
    };

    // Interrupt publication after writing the new record, before rename. A
    // complete pending file is never a selection, even with a verified archive.
    let pending = candidate
        .state_root
        .join("artifacts/image-tags")
        .join(format!(
            "{:x}",
            crate::Hex(Sha256::digest(reference.as_bytes()))
        ))
        .join("resolution.pending");
    let interrupted = |id: &str| {
        let error = crate::provider::state::with_pending_write_failure(
            pending.clone(),
            id,
            CandidateError::new("fixture_interrupted", "Interrupted tag publication."),
            pull,
        )
        .unwrap_err();
        assert_eq!(error.code, "fixture_interrupted");
        assert!(pending.is_file());
    };

    assert_eq!(replay().unwrap_err().code, "image_tag_offline_missing");
    interrupted(&original_id);
    assert_eq!(replay().unwrap_err().code, "image_tag_offline_missing");
    let first = pull().unwrap();
    assert!(!pending.try_exists().unwrap());
    assert_eq!(first.phase, "archive-verified");
    assert_eq!(first.image_id, original_id);
    let cached = replay().unwrap();
    assert_eq!(cached.tag_resolution.unwrap().source, TagSource::Offline);
    assert!(cached.archive_reused);
    assert_eq!(cached.pinned_reference, first.pinned_reference);
    assert_eq!(cached.archive_sha256, first.archive_sha256);

    // The registry now serves a different manifest for the same tag. Even
    // after resolution, a damaged download must leave the old pin usable.
    changed.store(true, AtomicOrdering::SeqCst);
    let error = with_after_assembly_fault(flip_one_byte_in_place, pull).unwrap_err();
    assert_eq!(error.code, "image_archive");
    assert_eq!(replay().unwrap().image_id, original_id);

    interrupted(&new_id);
    assert_eq!(replay().unwrap().image_id, original_id);
    let second = pull().unwrap();
    assert!(!pending.try_exists().unwrap());
    assert_eq!(second.image_id, new_id);
    assert_ne!(first.pinned_reference, second.pinned_reference);
    assert_eq!(replay().unwrap().image_id, new_id);
}

#[test]
fn explicit_acquire_and_cold_cache_pull_refuse_single_byte_tamper_after_assembly() {
    let content = content();
    let registry = Registry::start(content.clone(), Auth::None, false);
    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let pin = pinned_reference(&registry, &content);

    // 1. Explicit acquire must refuse a same-length 1-byte tamper after assembly and
    // leave no published archive behind.
    let output = Output::new();
    let err = with_after_assembly_fault(flip_one_byte_in_place, || {
        acquire(&pin, &output.archive(), &policy, policy.archive_limit)
    })
    .unwrap_err();
    assert_eq!(err.code, "image_archive");
    assert!(!output.archive().exists());
    assert_eq!(output.entries(), 0);

    // 2. Cold cache-only pull (`hack pull`) must refuse the same post-assembly tamper.
    let root1 = crate::unique_test_root(&std::env::temp_dir(), "cold-pull-after-assembly-tamper");
    let candidate1 = crate::Candidate::discover(&root1).unwrap();
    let err = with_after_assembly_fault(flip_one_byte_in_place, || {
        crate::provider::image_ensure::cache(&candidate1, &pin, &policy, PlatformPolicy::Native)
    })
    .unwrap_err();
    assert_eq!(err.code, "image_archive");
    std::fs::remove_dir_all(&root1).unwrap();

    // 3. Cold cache-only pull must also refuse a same-length 1-byte tamper on the
    // cached file between publication and cache-only confirmation, even when an
    // in-memory `Validated` proof matches the file length.
    let root2 = crate::unique_test_root(&std::env::temp_dir(), "cold-pull-before-confirm-tamper");
    let candidate2 = crate::Candidate::discover(&root2).unwrap();
    let err = crate::provider::image_ensure::with_before_cache_confirm_fault(
        flip_one_byte_in_place,
        || crate::provider::image_ensure::cache(&candidate2, &pin, &policy, PlatformPolicy::Native),
    )
    .unwrap_err();
    assert_eq!(err.code, "image_archive");
    std::fs::remove_dir_all(&root2).unwrap();

    // 4. Without tampering, cold cache-only pull succeeds and still decodes each
    // compressed layer exactly once.
    let root3 = crate::unique_test_root(&std::env::temp_dir(), "cold-pull-clean");
    let candidate3 = crate::Candidate::discover(&root3).unwrap();
    let (ensured, _passes, decodes) = image_load::tests::archive_passes_and_decodes(|| {
        crate::provider::image_ensure::cache(&candidate3, &pin, &policy, PlatformPolicy::Native)
    });
    assert_eq!(ensured.unwrap().phase, "archive-verified");
    assert_eq!(decodes, content.layer_digests.len() as u32);
    std::fs::remove_dir_all(&root3).unwrap();
}

#[test]
fn concurrent_layer_401_waits_for_settled_credentialed_token_refresh() {
    #[derive(Default)]
    struct Gate {
        cred_token_in_flight: bool,
        challenged_during_refresh: usize,
    }

    let content = six_layer_content(None);
    let gate = Arc::new((Mutex::new(Gate::default()), std::sync::Condvar::new()));
    let expected_basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))
    );

    let serve_content = content.clone();
    let serve_gate = gate.clone();
    let serve_basic = expected_basic.clone();
    let registry = ConcurrentRegistry::serve(Arc::new(move |request, port| {
        if request.path.starts_with("/token") {
            if request.authorization.as_deref() != Some(serve_basic.as_str()) {
                return Reply::new(401, "{}");
            }
            // Hold the credentialed token response on a barrier until a sibling layer
            // request snapshots shared auth and receives a 401 during this refresh.
            let (lock, cv) = &*serve_gate;
            let mut state = lock.lock().unwrap();
            state.cred_token_in_flight = true;
            cv.notify_all();
            let _ = cv.wait_timeout_while(state, Duration::from_secs(5), |s| {
                s.challenged_during_refresh < 1
            });
            return Reply::new(200, r#"{"token":"secret-token"}"#)
                .header("Content-Type", "application/json");
        }
        // Serve manifest and config anonymously so auth is still `Stage::Anonymous`
        // when parallel layer workers start.
        if let Some(reference) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/manifests/"))
        {
            return match serve_content.manifests.get(reference) {
                Some((media_type, bytes)) => {
                    Reply::new(200, bytes.clone()).header("Content-Type", media_type.clone())
                }
                None => Reply::new(404, "{}"),
            };
        }
        if let Some(blob) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/blobs/"))
        {
            if blob == serve_content.config_digest {
                return Reply::new(200, serve_content.blobs[blob].clone());
            }
            if let Some(index) = serve_content.layer_digests.iter().position(|d| d == blob) {
                // Layer 0 waits until the credentialed token refresh is in flight, then
                // succeeds so the main thread appends layer 0 and opens slot 4 (layer 4)
                // during the in-flight refresh, forcing a fresh auth snapshot inside the
                // refresh window.
                if index == 0 {
                    let (lock, cv) = &*serve_gate;
                    let state = lock.lock().unwrap();
                    let _ = cv.wait_timeout_while(state, Duration::from_secs(5), |s| {
                        !s.cred_token_in_flight
                    });
                    return Reply::new(200, serve_content.blobs[blob].clone());
                }
                if request.authorization.as_deref() == Some("Bearer secret-token") {
                    return Reply::new(200, serve_content.blobs[blob].clone());
                }
                {
                    let (lock, cv) = &*serve_gate;
                    let mut state = lock.lock().unwrap();
                    if state.cred_token_in_flight {
                        state.challenged_during_refresh += 1;
                        cv.notify_all();
                    }
                }
                return Reply::new(401, "{}").header(
                    "WWW-Authenticate",
                    format!(
                        r#"Bearer realm="http://127.0.0.1:{port}/token",service="test",scope="repository:{REPOSITORY}:pull""#
                    ),
                );
            }
        }
        Reply::new(404, "{}")
    }));

    let docker = DockerFixture::new(&serde_json::json!({"auths": {
        registry.domain(): {"auth": base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))}
    }}));
    let policy = registry.policy(&docker);
    let pin = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let out = Output::new();
    let acquired = acquire(&pin, &out.archive(), &policy, policy.archive_limit).unwrap();
    assert_eq!(acquired.image_id, content.config_digest);
    assert!(
        gate.0.lock().unwrap().challenged_during_refresh >= 1,
        "at least one sibling layer must challenge during the in-flight token refresh"
    );
    image_load::validate_file_for(
        &out.archive(),
        &acquired.archive_sha256,
        &acquired.image_id,
        &policy,
        acquired.platform,
    )
    .unwrap();
}

#[test]
fn parallel_layer_late_failure_after_earlier_append_with_siblings_in_flight() {
    #[derive(Default)]
    struct Gate {
        l4_requested: bool,
        l1_failed: bool,
    }

    let content = six_layer_content(None);
    let gate = Arc::new((Mutex::new(Gate::default()), std::sync::Condvar::new()));

    let serve_content = content.clone();
    let serve_gate = gate.clone();
    let registry = ConcurrentRegistry::serve(Arc::new(move |request, _port| {
        if let Some(reference) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/manifests/"))
        {
            return match serve_content.manifests.get(reference) {
                Some((media_type, bytes)) => {
                    Reply::new(200, bytes.clone()).header("Content-Type", media_type.clone())
                }
                None => Reply::new(404, "{}"),
            };
        }
        if let Some(blob) = request
            .path
            .strip_prefix(&format!("/v2/{REPOSITORY}/blobs/"))
        {
            if blob == serve_content.config_digest {
                return Reply::new(200, serve_content.blobs[blob].clone());
            }
            if let Some(index) = serve_content.layer_digests.iter().position(|d| d == blob) {
                if index == 0 {
                    // Layer 0 succeeds immediately so it is appended to the tar and
                    // opens slot 4 (layer 4) while layers 1, 2, and 3 remain in flight.
                    return Reply::new(200, serve_content.blobs[blob].clone());
                }
                let (lock, cv) = &*serve_gate;
                if index == 4 {
                    let mut state = lock.lock().unwrap();
                    state.l4_requested = true;
                    cv.notify_all();
                    let _ = cv.wait_timeout_while(state, Duration::from_secs(5), |s| !s.l1_failed);
                    return Reply::new(200, serve_content.blobs[blob].clone());
                }
                if index == 1 {
                    let state = lock.lock().unwrap();
                    let mut state = cv
                        .wait_timeout_while(state, Duration::from_secs(5), |s| !s.l4_requested)
                        .unwrap()
                        .0;
                    state.l1_failed = true;
                    cv.notify_all();
                    return Reply::new(404, "{}");
                }
                if index == 2 || index == 3 {
                    let state = lock.lock().unwrap();
                    let _ = cv.wait_timeout_while(state, Duration::from_secs(5), |s| !s.l1_failed);
                    return Reply::new(200, serve_content.blobs[blob].clone());
                }
                return Reply::new(200, serve_content.blobs[blob].clone());
            }
        }
        Reply::new(404, "{}")
    }));

    let docker = empty_docker();
    let policy = registry.policy(&docker);
    let pin = format!(
        "{}/{REPOSITORY}@{}",
        registry.domain(),
        content.index_digest
    );
    let out = Output::new();
    let err = acquire(&pin, &out.archive(), &policy, policy.archive_limit).unwrap_err();
    assert_eq!(err.code, "registry_image_not_found");
    assert_eq!(out.entries(), 0);
    let state = gate.0.lock().unwrap();
    assert!(
        state.l4_requested && state.l1_failed,
        "layer 0 must append and trigger layer 4 before layer 1 fails while siblings are in flight"
    );
    let requests = registry.requests();
    assert!(
        requests
            .iter()
            .any(|r| r.path.ends_with(&content.layer_digests[4])),
        "layer 4 should have been requested once layer 0 was appended"
    );
    assert!(
        !requests
            .iter()
            .any(|r| r.path.ends_with(&content.layer_digests[5])),
        "layer 5 must not be requested after layer 1 fails"
    );
}
