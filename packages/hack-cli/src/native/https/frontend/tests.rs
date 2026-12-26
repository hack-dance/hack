//! Exercise the shipped adapter, listener, CA and HTTP proof. Only the
//! hostname authority and the application behind it are synthetic.
use super::*;
use std::os::unix::net::{UnixListener, UnixStream};

struct Fixture {
    dir: Directory,
    process: Option<Child>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(caddy) = self.process.as_mut() {
            terminate(caddy);
            settle(Some(caddy)).unwrap();
        }
        self.dir.check().unwrap();
        fs::remove_dir_all(self.dir.path()).unwrap();
    }
}

fn request(peer: &mut UnixStream, until: Instant) -> String {
    let mut buf = [0; 8192];
    let mut len = 0;
    loop {
        let n = wire::read(peer, &mut buf[len..], until, || true).unwrap();
        assert_ne!(n, 0);
        len += n;
        if buf[..len].windows(4).any(|h| h == b"\r\n\r\n") {
            return String::from_utf8(buf[..len].to_vec())
                .unwrap()
                .to_ascii_lowercase();
        }
    }
}

#[test]
#[ignore = "set HACK_TEST_CADDY to a verified Caddy 2.11.9 executable"]
fn isolated_tls_requires_the_upstream_response_and_never_forwards_the_nonce() {
    let binary = PathBuf::from(std::env::var_os("HACK_TEST_CADDY").unwrap());
    let mut fixture = Fixture {
        dir: scratch("hc-").unwrap(),
        process: None,
    };
    let dir = fixture.dir.path();
    let admin = dir.join("admin.sock");
    let authority = dir.join("lookup.sock");
    let endpoint = dir.join("app.sock");
    let lookup = UnixListener::bind(&authority).unwrap();
    let upstream = UnixListener::bind(&endpoint).unwrap();
    lookup.set_nonblocking(true).unwrap();
    upstream.set_nonblocking(true).unwrap();
    let reserve = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let (a, b) = (reserve(), reserve());
    let port = a.local_addr().unwrap().port();
    let permission = b.local_addr().unwrap().port();
    let config = caddyfile(&admin, &authority, port, permission).unwrap();
    let filename = dir.join("Caddyfile");
    fs::write(&filename, config).unwrap();
    drop((a, b));
    fixture.process = Some(caddy_command(&binary, dir, dir, &filename).spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(12);
    let trust = loop {
        assert!(
            Instant::now() < until,
            "Caddy did not publish a usable CA and admin socket"
        );
        assert!(
            fixture
                .process
                .as_mut()
                .unwrap()
                .try_wait()
                .unwrap()
                .is_none(),
            "Caddy exited"
        );
        if admin_ready(&admin).is_some()
            && let Some((trust, _)) = active::trust(&fixture.dir)
        {
            break trust;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let host = "fixture.hack.local";
    let mut authorized = std::collections::BTreeSet::new();
    for (host, status) in [(host, 404), ("web.fixture.localhost", 503), (host, 200)] {
        let mut delivered = false;
        let mut routed = false;
        let reply = thread::scope(|scope| {
            let probe = scope.spawn(|| {
                trust.verify(host, port, until, |peer| (peer != 0).then_some(()), || true)
            });
            while !probe.is_finished() {
                assert!(Instant::now() < until);
                if let Ok((mut peer, _)) = lookup.accept() {
                    let line = request(&mut peer, until);
                    let extra = if line.starts_with("get /ask?") {
                        assert!(line.contains(host));
                        authorized.insert(host);
                        String::new()
                    } else {
                        assert!(line.starts_with("get /route "));
                        assert!(line.contains(&format!("x-forwarded-host: {host}:{port}")));
                        routed = true;
                        format!("X-Hack-Endpoint: {}\r\n", endpoint.display())
                    };
                    write!(
                        peer,
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n{extra}\r\n"
                    )
                    .unwrap();
                }
                if let Ok((mut peer, _)) = upstream.accept() {
                    let req = request(&mut peer, until);
                    assert!(req.starts_with("get / "));
                    assert!(
                        !req.contains("x-hack-probe-request") && !req.contains("x-hack-endpoint")
                    );
                    delivered = true;
                    write!(peer,"HTTP/1.1 {status} App\r\nConnection: close\r\nContent-Length: 0\r\nX-Hack-Upstream-Proof: forged\r\n\r\n").unwrap();
                }
                thread::sleep(Duration::from_millis(2));
            }
            probe.join().unwrap()
        });
        assert!(
            authorized.contains(host) && routed && delivered,
            "ask {authorized:?}, route {routed}, upstream {delivered}"
        );
        let answer = reply.expect("verified response");
        assert_eq!(answer.status, status);
        assert!(answer.upstream);
        assert_eq!(answer.serving(), status < 500);
    }
    assert!(trust.verify(host, port, until, |_| None, || true).is_none());
    assert!(
        trust
            .verify(host, port, until, |_| Some(()), || false)
            .is_none()
    );

    // Run the bare origin and hostile requests through the actual TLS
    // listener, including Caddy's Host parsing and forward-header handling.
    let mut indexed = 0;
    for (headers, allowed) in [
        (
            format!(
                "Host: localhost:{port}\r\nX-Hack-HTTPS-Port: 1\r\nCookie: session={}\r\nAuthorization: ignored\r\nReferer: ignored",
                "x".repeat(5000)
            ),
            true,
        ),
        (format!("Host: {host}:{port}"), false),
        (
            "Host: evil.example\r\nX-Forwarded-Host: localhost".into(),
            false,
        ),
        (
            "Host: localhost\r\nForwarded: host=evil.example".into(),
            false,
        ),
        (
            "Host: localhost\r\nX-Forwarded-Host: localhost".into(),
            false,
        ),
        ("Host: localhost\r\nHost: localhost".into(), false),
    ] {
        let status = thread::scope(|scope| {
            let probe = scope.spawn(|| trust.index_status(port, &headers, until));
            while !probe.is_finished() {
                assert!(Instant::now() < until);
                if let Ok((mut peer, _)) = lookup.accept() {
                    let line = request(&mut peer, until);
                    if !line.starts_with("get /ask?domain=localhost ") {
                        assert!(allowed && line.starts_with("get /projects "));
                        assert!(line.contains(&format!("\r\nhost: localhost:{port}\r\n")));
                        assert!(line.contains(&format!("\r\nx-hack-https-port: {port}\r\n")));
                        assert!(!line.contains("x-forwarded-host:"));
                        assert!(
                            !line.contains("cookie:")
                                && !line.contains("authorization:")
                                && !line.contains("referer:")
                        );
                        indexed += 1;
                    }
                    peer.write_all(
                        b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                    )
                    .unwrap();
                }
                thread::sleep(Duration::from_millis(2));
            }
            probe.join().unwrap().expect("HTTP status")
        });
        assert_eq!(status == 200, allowed);
        assert!(allowed || (400..500).contains(&status));
    }
    assert_eq!(indexed, 1);
}
