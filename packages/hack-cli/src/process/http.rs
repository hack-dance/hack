//! One bounded HTTP/1 response from an already connected local peer. No
//! proxy lookup, redirect, retry or keep-alive on ambiguous framing.
use super::interrupted_exit;
use std::{
    io::{self, Read},
    sync::atomic::AtomicUsize,
    time::Instant,
};
const HEAD: usize = 16 * 1024;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn unchunk(bytes: &[u8], limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = bytes;
    let mut body = vec![];
    loop {
        let httparse::Status::Complete((length, size)) =
            httparse::parse_chunk_size(bytes).map_err(|_| invalid())?
        else {
            return Ok(None);
        };
        let size = usize::try_from(size).map_err(|_| invalid())?;
        if size > limit - body.len() {
            return Err(invalid());
        }
        bytes = &bytes[length..];
        let Some(chunk) = bytes.get(..size + 2) else {
            return Ok(None);
        };
        if !chunk.ends_with(b"\r\n") {
            return Err(invalid());
        }
        if size == 0 {
            if bytes.len() != 2 {
                return Err(invalid());
            }
            return Ok(Some(body));
        }
        body.extend_from_slice(&chunk[..size]);
        bytes = &bytes[size + 2..];
    }
}

pub(crate) fn decode(bytes: &[u8], end: bool, limit: usize) -> io::Result<Option<(u16, Vec<u8>)>> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(offset) = response.parse(bytes).map_err(|_| invalid())? else {
        return if end || bytes.len() >= HEAD {
            Err(invalid())
        } else {
            Ok(None)
        };
    };
    let code = response.code.ok_or_else(invalid)?;
    if offset > HEAD {
        return Err(invalid());
    }
    let mut length = None;
    let mut chunked = false;
    for h in response.headers.iter() {
        if h.name.eq_ignore_ascii_case("content-length") {
            let n = std::str::from_utf8(h.value)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(invalid)?;
            if n > limit || length.replace(n).is_some() || chunked {
                return Err(invalid());
            }
        } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
            if length.is_some() || chunked || !h.value.eq_ignore_ascii_case(b"chunked") {
                return Err(invalid());
            }
            chunked = true;
        }
    }
    let body = &bytes[offset..];
    if chunked {
        return Ok(unchunk(body, limit)?.map(|payload| (code, payload)));
    }
    if body.len() > limit || length.is_some_and(|n| body.len() > n) {
        return Err(invalid());
    }
    if length == Some(body.len()) || (end && length.is_none()) {
        return Ok(Some((code, body.to_owned())));
    }
    if end {
        return Err(invalid());
    }
    Ok(None)
}
pub(crate) fn receive(
    socket: &mut impl Read,
    until: Instant,
    signal: &AtomicUsize,
    limit: usize,
) -> io::Result<(u16, Vec<u8>)> {
    let mut bytes = Vec::new();
    let mut block = [0u8; 4096];
    while bytes.len() <= HEAD * 2 + limit {
        if interrupted_exit(signal).is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match socket.read(&mut block) {
            Ok(n) => {
                bytes.extend_from_slice(&block[..n]);
                if let Some(body) = decode(&bytes, n == 0, limit)? {
                    return Ok(body);
                }
                if n == 0 {
                    return Err(invalid());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Err(invalid())
}
