//! Bounded HTTP readiness for Direct VM startup and in-place restart.
//! Match the Native guest probe's response rules without waiting for a body.
use serde::{Deserialize, Serialize};

/// Native plans distinguish route availability from an explicit health check.
/// Keep the original bare path representation for standalone stack manifests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StackHttpProbe {
    /// GET / for a routed service with no authored HTTP health check.
    Route(String),
    /// The project's explicit HTTP health endpoint.
    Health(String),
    /// A pre-policy or standalone stack probe with its original semantics.
    #[serde(untagged)]
    Legacy(String),
}

impl StackHttpProbe {
    pub(super) fn path(&self) -> &str {
        match self {
            Self::Route(p) | Self::Health(p) | Self::Legacy(p) => p,
        }
    }

    pub(super) fn accepts(&self, status: u16) -> bool {
        let upper = match self {
            Self::Route(_) => 500,
            Self::Health(_) => 300,
            Self::Legacy(_) => 400,
        };
        (200..upper).contains(&status)
    }
}

#[derive(Default)]
pub(super) struct Response {
    bytes: Vec<u8>,
    total: usize,
    interim: u8,
}

pub(super) enum Progress {
    More,
    Invalid,
    Status(u16),
}

impl Response {
    /// Informational replies share a single time and byte budget with the
    /// final header. Ignore any body bytes received with that header.
    pub(super) fn feed(&mut self, probe: &StackHttpProbe, chunk: &[u8]) -> Progress {
        let legacy = matches!(probe, StackHttpProbe::Legacy(_));
        let limit = if legacy { 4096 } else { 8192 };
        for &byte in chunk {
            self.bytes.push(byte);
            self.total += 1;
            if legacy {
                if byte == b'\n' {
                    return super::parse_http_status_code(&self.bytes)
                        .map_or(Progress::Invalid, Progress::Status);
                }
            } else if byte == 0 {
                return Progress::Invalid;
            } else if self.bytes.ends_with(b"\r\n\r\n") {
                let Some(status) = native_status(&self.bytes) else {
                    return Progress::Invalid;
                };
                if status >= 200 {
                    return Progress::Status(status);
                }
                if status == 101 || self.interim >= 4 || !matches!(probe, StackHttpProbe::Route(_))
                {
                    return Progress::Invalid;
                }
                self.interim += 1;
                self.bytes.clear();
            }
            if self.total >= limit {
                return Progress::Invalid;
            }
        }
        Progress::More
    }
}

fn native_status(header: &[u8]) -> Option<u16> {
    let mut fields = header.split(|&b| b == b' ');
    if !matches!(fields.next()?, b"HTTP/1.1" | b"HTTP/1.0") {
        return None;
    }
    let code = fields.next()?;
    if code.len() != 3 || !code.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let status = std::str::from_utf8(code).ok()?.parse().ok()?;
    (100..600).contains(&status).then_some(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(probe: &StackHttpProbe, bytes: &[u8]) -> bool {
        matches!(Response::default().feed(probe, bytes), Progress::Status(status) if probe.accepts(status))
    }

    #[test]
    fn same_path_different_readiness_contracts() {
        let route = StackHttpProbe::Route("/".into());
        let health = StackHttpProbe::Health("/".into());
        let legacy: StackHttpProbe = serde_json::from_str(r#""/""#).unwrap();
        assert_eq!(serde_json::to_string(&legacy).unwrap(), r#""/""#);
        for (code, expected) in [
            (200, [true, true, true]),
            (302, [true, false, true]),
            (401, [true, false, false]),
            (404, [true, false, false]),
            (499, [true, false, false]),
            (500, [false, false, false]),
        ] {
            let response = format!("HTTP/1.1 {code} Test\r\n\r\n");
            assert_eq!(
                [&route, &health, &legacy].map(|p| accepts(p, response.as_bytes())),
                expected
            );
        }
    }

    #[test]
    fn route_needs_a_complete_final_header_and_never_waits_for_the_body() {
        let route = StackHttpProbe::Route("/".into());
        let mut response = Response::default();
        assert!(matches!(
            response.feed(
                &route,
                b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.0 404 Not Found\r\n"
            ),
            Progress::More
        ));
        assert!(matches!(
            response.feed(&route, b"Content-Length: 99\r\n\r\n\0"),
            Progress::Status(404)
        ));
        for malformed in [
            &b"HTTP/1.1 200 OK\r\n"[..],
            b"HTTP/1.1 404 Invalid\0\r\n\r\n",
            b"HTTP/1.1 101 Switching Protocols\r\n\r\nHTTP/1.1 200 OK\r\n\r\n",
            b"HTTP/1.1 0404 Wrong\r\n\r\n",
            b"HTTP/x 401 Wrong\r\n\r\n",
        ] {
            assert!(!accepts(&route, malformed));
        }
        let many = "HTTP/1.1 103 Early Hints\r\n\r\n".repeat(5) + "HTTP/1.1 200 OK\r\n\r\n";
        assert!(!accepts(&route, many.as_bytes()));
        let big = format!("HTTP/1.1 200 OK\r\nX-Large: {}\r\n\r\n", "x".repeat(8192));
        assert!(!accepts(&route, big.as_bytes()));
    }
}
