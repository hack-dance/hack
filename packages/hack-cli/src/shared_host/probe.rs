//! An identity response is a bounded loopback read. Do not follow redirects,
//! consult proxy variables, or put the expected upstream in the request.
use super::{Failure, Spec};
use crate::process::interrupted_exit;
use std::{
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const BODY: usize = 4096;

#[derive(Debug, PartialEq)]
pub(super) enum Identity {
    Match(Option<i64>),
    NoAnswer,
    Unknown,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn identity_body((status, body): (u16, Vec<u8>)) -> io::Result<Vec<u8>> {
    if status != 200 {
        return Err(invalid());
    }
    Ok(body)
}

fn request(port: u16, path: &str, until: Instant, signal: &AtomicUsize) -> io::Result<Vec<u8>> {
    if !path.starts_with('/') || path.bytes().any(|b| !(33..=126).contains(&b)) || path.len() > 4096
    {
        return Err(invalid());
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let remaining = || {
        until
            .checked_duration_since(Instant::now())
            .filter(|n| !n.is_zero())
            .ok_or(io::ErrorKind::TimedOut)
    };
    let mut socket = TcpStream::connect_timeout(&address, remaining()?)?;
    socket.set_read_timeout(Some(remaining()?.min(Duration::from_millis(50))))?;
    socket.set_write_timeout(Some(remaining()?))?;
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAccept-Encoding: identity\r\n\r\n"
    )?;
    identity_body(crate::process::http::receive(
        &mut socket,
        until,
        signal,
        BODY,
    )?)
}

pub(super) fn observe(
    spec: &Spec,
    deadline: Instant,
    signal: &AtomicUsize,
) -> Result<Identity, Failure> {
    if interrupted_exit(signal).is_some() {
        return Err(Failure::Cancelled);
    }
    let until = deadline.min(Instant::now() + Duration::from_secs(2));
    let response = request(spec.id.port, &spec.identity, until, signal);
    if interrupted_exit(signal).is_some() {
        return Err(Failure::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(Failure::Deadline);
    }
    let bytes = match response {
        Ok(value) => value,
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Ok(Identity::NoAnswer),
        Err(_) => return Ok(Identity::Unknown),
    };
    let Ok(json) = hack_config_compiler::read_document(&bytes) else {
        return Ok(Identity::Unknown);
    };
    let (Some(helper), Some(upstream)) = (json["helper"].as_str(), json["upstream"].as_str())
    else {
        return Ok(Identity::Unknown);
    };
    if helper != spec.id.name {
        return Err(Failure::Foreign);
    }
    if upstream != spec.expected {
        return Err(Failure::Upstream);
    }
    Ok(Identity::Match(json["pid"].as_i64()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_redirect_or_ambiguous_or_oversize_identity() {
        let decode = |bytes: &[u8], end| {
            crate::process::http::decode(bytes, end, BODY)?
                .map(identity_body)
                .transpose()
        };
        for response in [
            "HTTP/1.1 307 Redirect\r\nLocation: /other\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4097\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{",
        ] {
            assert!(decode(response.as_bytes(), true).is_err());
        }
        let response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n1\r\n}\r\n0\r\n\r\n";
        for n in 0..response.len() {
            assert_eq!(decode(&response[..n], false).unwrap(), None);
        }
        assert_eq!(decode(response, true).unwrap().unwrap(), b"{}");
    }
}
