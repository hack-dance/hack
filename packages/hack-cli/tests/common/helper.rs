//! Serve the same loopback identity in the Compose and installed Direct tests.
use serde_json::json;
use std::{
    io::{Read, Write},
    time::Duration,
};
pub fn respond(stream: &mut std::net::TcpStream, helper: &str, upstream: &str, pid: u32) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut bytes = vec![];
    while bytes.len() < 4096 && !bytes.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if stream.read(&mut byte).unwrap_or_default() == 0 {
            return;
        }
        bytes.push(byte[0]);
    }
    assert!(bytes.starts_with(b"GET /ready HTTP/1.1"));
    assert!(!String::from_utf8_lossy(&bytes).contains(upstream));
    let data = json!({"helper":helper,"upstream":upstream,"pid":pid}).to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    );
}
