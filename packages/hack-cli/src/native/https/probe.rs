//! A local CA and a connected TLS socket do not prove which process
//! accepted the request, or whether a reverse proxy reached its upstream.
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, Stream,
    pki_types::{CertificateDer, ServerName},
};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use x509_cert::{Certificate, der::Decode, ext::pkix::BasicConstraints};

mod route;
pub(crate) use route::RouteStatus;
pub(crate) struct Trust {
    pub sha256: String,
    config: Arc<ClientConfig>,
}

impl Trust {
    /// Test the actual adapter with a fixed SNI and independently chosen
    /// HTTP headers. Production probes always construct their own Host.
    #[cfg(test)]
    pub(super) fn index_status(&self, port: u16, headers: &str, until: Instant) -> Option<u16> {
        let name = ServerName::try_from("localhost").ok()?;
        let mut session = ClientConnection::new(self.config.clone(), name).ok()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let io = TcpStream::connect_timeout(&addr, until.checked_duration_since(Instant::now())?)
            .ok()?;
        let mut socket = Socket {
            io,
            until,
            active: &|| true,
        };
        let mut tls = Stream::new(&mut session, &mut socket);
        write!(
            tls,
            "GET / HTTP/1.1\r\n{headers}\r\nConnection: close\r\n\r\n"
        )
        .ok()?;
        tls.flush().ok()?;
        let mut status = [0; 12];
        tls.read_exact(&mut status).ok()?;
        std::str::from_utf8(&status[9..]).ok()?.parse().ok()
    }

    pub fn parse(pem: &[u8]) -> Option<Self> {
        let b64 = std::str::from_utf8(pem)
            .ok()?
            .trim()
            .strip_prefix("-----BEGIN CERTIFICATE-----")?
            .strip_suffix("-----END CERTIFICATE-----")?;
        let body: String = b64.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        let der = STANDARD.decode(body.as_bytes()).ok()?;
        let certificate = Certificate::from_der(&der).ok()?;
        let (_, constraints) = certificate
            .tbs_certificate
            .get::<BasicConstraints>()
            .ok()??;
        let v = certificate.tbs_certificate.validity;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        if !constraints.ca
            || now < v.not_before.to_unix_duration()
            || now > v.not_after.to_unix_duration()
        {
            return None;
        }
        let sha256 = format!("{:x}", hack_runtime_core::Hex(Sha256::digest(&der)));
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(der)).ok()?;
        let mut config =
            ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
                .with_safe_default_protocol_versions()
                .ok()?
                .with_root_certificates(roots)
                .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Some(Self {
            sha256,
            config: Arc::new(config),
        })
    }

    /// Scope the entire handshake, ownership inspection and response to
    /// one deadline, including servers that make one byte of progress at a time.
    pub(super) fn verify(
        &self,
        host: &str,
        port: u16,
        until: Instant,
        peer: impl FnOnce(u16) -> Option<()>,
        active: impl Fn() -> bool,
    ) -> Option<Answer> {
        if !hostname(host) || port == 0 || !active() {
            return None;
        }
        let name = ServerName::try_from(host.to_owned()).ok()?;
        if !matches!(name, ServerName::DnsName(_)) {
            return None;
        }
        let mut session = ClientConnection::new(self.config.clone(), name).ok()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let io = TcpStream::connect_timeout(&addr, until.checked_duration_since(Instant::now())?)
            .ok()?;
        let local = io.local_addr().ok()?.port();
        let mut socket = Socket {
            io,
            until,
            active: &active,
        };
        while session.is_handshaking() {
            session.complete_io(&mut socket).ok()?;
        }
        peer(local)?;
        // Reject application data sent before our request.
        if session.reader().read(&mut [0u8; 1]).err()?.kind() != io::ErrorKind::WouldBlock {
            return None;
        }
        let mut tls = Stream::new(&mut session, &mut socket);
        let nonce = super::random_id()?;
        let authority = if port == 443 {
            host.to_owned()
        } else {
            format!("{host}:{port}")
        };
        let request = format!(
            "GET / HTTP/1.1\r\nHost: {authority}\r\nX-Hack-Probe-Request: {nonce}\r\nConnection: close\r\n\r\n"
        );
        tls.write_all(request.as_bytes()).ok()?;
        tls.flush().ok()?;
        read(&mut tls, &nonce)
    }
}
struct Socket<'a> {
    io: TcpStream,
    until: Instant,
    active: &'a dyn Fn() -> bool,
}
impl Socket<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero() && (self.active)())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}
impl Read for Socket<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        super::wire::read(&self.io, b, self.until, self.active)
    }
}
impl Write for Socket<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.io.set_write_timeout(Some(self.remaining()?))?;
        self.io.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.io.flush()
    }
}

fn hostname(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
#[derive(Debug, PartialEq)]
pub(super) struct Answer {
    pub status: u16,
    pub upstream: bool,
}
impl Answer {
    pub fn serving(&self) -> bool {
        self.upstream && (200..500).contains(&self.status)
    }
}
fn parse(header: &[u8], nonce: &str) -> Option<Answer> {
    let mut lines = std::str::from_utf8(header).ok()?.split("\r\n");
    let status = lines.next()?;
    if status.len() >= 1024 || status.contains(['\r', '\n']) {
        return None;
    }
    let mut fields = status.splitn(3, ' ');
    if !matches!(fields.next()?, "HTTP/1.0" | "HTTP/1.1") {
        return None;
    }
    let code = fields.next()?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let status = code.parse::<u16>().ok()?;
    if !(100..600).contains(&status) {
        return None;
    }
    let mut seen_location = false;
    let mut proof = None;
    for (i, line) in lines.enumerate() {
        let (name, value) = line.split_once(':')?;
        if i >= 64
            || name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~".contains(&c) || c == 96)
            || !value.bytes().all(|b| b == b'\t' || (32..127).contains(&b))
        {
            return None;
        }
        let value = value.trim();
        if name.eq_ignore_ascii_case("location") {
            if seen_location || value.is_empty() || value.len() > 2048 {
                return None;
            }
            seen_location = true;
        }
        if name.eq_ignore_ascii_case("x-hack-upstream-proof") && proof.replace(value).is_some() {
            return None;
        }
    }
    Some(Answer {
        status,
        upstream: proof == Some(nonce),
    })
}

fn read(reader: &mut impl Read, nonce: &str) -> Option<Answer> {
    let mut buf = [0; 8192];
    let (mut start, mut end, mut interim) = (0, 0, 0);
    loop {
        if let Some(index) = buf[start..end].windows(4).position(|p| p == b"\r\n\r\n") {
            let answer = parse(&buf[start..start + index], nonce)?;
            if answer.status >= 200 {
                return Some(answer);
            }
            interim += 1;
            if answer.status == 101 || interim > 4 {
                return None;
            }
            start += index + 4;
            continue;
        }
        if end == buf.len() {
            return None;
        }
        let n = reader.read(&mut buf[end..]).ok()?;
        if n == 0 {
            return None;
        }
        end += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn response(mut value: &[u8]) -> Option<bool> {
        read(&mut value, "fresh").map(|v| v.serving())
    }
    #[test]
    fn only_the_final_response_can_prove_a_serving_route() {
        assert_eq!(response(b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 404 site\r\nX-Hack-Upstream-Proof: fresh\r\n\r\nbody"),Some(true));
        for input in [
            "HTTP/1.1 200 OK\r\n\r\n",
            "HTTP/1.1 200 OK\r\nX-Hack-Upstream-Proof: previous\r\n\r\n",
            "HTTP/1.1 500 Bad\r\nX-Hack-Upstream-Proof: fresh\r\n\r\n",
            "HTTP/1.1 100 Continue\r\nX-Hack-Upstream-Proof: fresh\r\n\r\nHTTP/1.0 200\r\n\r\n",
        ] {
            assert_eq!(response(input.as_bytes()), Some(false));
        }
        for input in [
            "HTTP/1.1 101\r\n\r\n",
            "HTTP/1.1 200 OK\r\nX-Hack-Upstream-Proof: fresh\r\nX-HACK-UPSTREAM-PROOF: fresh\r\n\r\n",
            "HTTP/1.1 200\r\nX: invalid\0\r\n\r\n",
            "HTTP/1.1 200\r\nLocation: /a\r\nLocation: /b\r\n\r\n",
            "HTTP/1.1 200\r\nX-Hack-Upstream-Proof: fresh\r\n",
        ] {
            assert_eq!(response(input.as_bytes()), None);
        }
        assert!(
            response(format!("HTTP/1.1 200\r\nX: {}\r\n\r\n", "a".repeat(8192)).as_bytes())
                .is_none()
        );
        assert!(
            response(
                format!("{}HTTP/1.1 200\r\n\r\n", "HTTP/1.1 103\r\n\r\n".repeat(5)).as_bytes()
            )
            .is_none()
        );
    }
    #[test]
    fn never_interpolate_a_path_or_header_into_sni_or_host() {
        assert!(hostname("api-2.example.test"));
        for s in [
            "localhost",
            "bad.test:443",
            "bad.test\r\n",
            "a..b",
            "a.-b",
            "EXAMPLE.test",
            "a.b/",
            "a.b.",
        ] {
            assert!(!hostname(s));
        }
    }
}
