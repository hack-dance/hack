//! Probe only the local resolver, with no system resolver fallback.
use crate::process::interrupted_exit;
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const NAME: &[u8] = b"\x04logs\x04hack\0";
const AAAA: [u8; 4] = [0, 28, 0, 1];
const A: [u8; 4] = [0, 1, 0, 1];

/// Ignore unrelated packets. A matching empty answer lets us ask for
/// the other family immediately, without waiting out the first deadline.
enum Reply {
    Empty,
    Address(IpAddr),
}

fn answer(buf: &[u8], id: [u8; 2], kind: [u8; 4]) -> Option<Reply> {
    let header = buf.get(..12)?;
    if header[..2] != id || header[2] & 0xfa != 0x80 || header[4..6] != [0, 1] {
        return None;
    }
    let record = buf[12..].strip_prefix(NAME)?.strip_prefix(&kind)?;
    if header[3] & 0xf != 0 || header[6..8] == [0, 0] {
        return Some(Reply::Empty);
    }
    let data = record
        .strip_prefix(&[0xc0, 12])
        .or_else(|| record.strip_prefix(NAME))?;
    if data.get(..4)? != kind {
        return None;
    }
    let size = u16::from_be_bytes(data.get(8..10)?.try_into().ok()?) as usize;
    let bytes = data.get(10..10 + size)?;
    let ip = match kind {
        A => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?)),
        AAAA => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?)),
        _ => return None,
    };
    Some(Reply::Address(ip))
}

pub(super) fn logs(port: u16, signal: &AtomicUsize) -> Option<IpAddr> {
    [AAAA, A].into_iter().find_map(|kind| {
        if interrupted_exit(signal).is_some() {
            return None;
        }
        query(port, signal, kind)
    })
}

fn query(port: u16, signal: &AtomicUsize, kind: [u8; 4]) -> Option<IpAddr> {
    let mut id = [0u8; 2];
    getrandom::fill(&mut id).ok()?;
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    socket.connect((Ipv4Addr::LOCALHOST, port)).ok()?;
    let mut packet = vec![id[0], id[1], 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    packet.extend_from_slice(NAME);
    packet.extend_from_slice(&kind);
    if interrupted_exit(signal).is_some() {
        return None;
    }
    socket.send(&packet).ok()?;
    let mut buf = [0u8; 512];
    let until = Instant::now() + Duration::from_millis(900);
    while interrupted_exit(signal).is_none() {
        let left = until.checked_duration_since(Instant::now())?;
        socket
            .set_read_timeout(Some(left.min(Duration::from_millis(100))))
            .ok()?;
        match socket.recv(&mut buf) {
            Ok(n) => match answer(&buf[..n], id, kind) {
                Some(Reply::Address(ip)) => return Some(ip),
                Some(Reply::Empty) => return None,
                None => {}
            },
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_matching_question_name_type_class_and_complete_address() {
        for (kind, ip) in [
            (A, IpAddr::V4(Ipv4Addr::LOCALHOST)),
            (AAAA, IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ] {
            let mut reply = vec![17, 21, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
            reply.extend_from_slice(NAME);
            reply.extend_from_slice(&kind);
            let offset = reply.len();
            reply.extend_from_slice(&[0xc0, 12]);
            reply.extend_from_slice(&kind);
            reply.extend_from_slice(&[0, 0, 0, 10, 0]);
            let bytes = match ip {
                IpAddr::V4(v) => v.octets().to_vec(),
                IpAddr::V6(v) => v.octets().to_vec(),
            };
            reply.push(bytes.len() as u8);
            reply.extend_from_slice(&bytes);
            let parse = |packet: &[u8]| answer(packet, [17, 21], kind);
            assert!(matches!(parse(&reply), Some(Reply::Address(got)) if got==ip));
            assert!(answer(&reply, [17, 20], kind).is_none());
            for n in 0..reply.len() {
                assert!(parse(&reply[..n]).is_none());
            }
            for byte in [
                2,
                13,
                offset - 3,
                offset - 1,
                offset + 1,
                offset + 3,
                offset + 5,
                offset + 11,
            ] {
                let mut invalid = reply.clone();
                invalid[byte] ^= 2;
                assert!(parse(&invalid).is_none(), "{byte}");
            }
        }
    }

    #[test]
    fn cancellation_sends_no_question() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            logs(server.local_addr().unwrap().port(), &AtomicUsize::new(2)),
            None
        );
        assert_eq!(
            server.recv_from(&mut [0; 512]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn cancellation_during_ipv6_prevents_a_second_question() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let port = server.local_addr().unwrap().port();
        let signal = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let request = scope.spawn(|| logs(port, &signal));
            let mut packet = [0; 512];
            let (n, _) = server.recv_from(&mut packet).unwrap();
            signal.store(2, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(&packet[n - 4..n], AAAA);
            assert_eq!(request.join().unwrap(), None);
        });
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.recv_from(&mut [0; 512]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    enum Ipv6Reply {
        Address,
        Empty,
        Silent,
    }

    fn exchange(ipv6: Ipv6Reply) -> (Option<String>, Vec<u8>) {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut questions = Vec::new();
            for _ in 0..2 {
                let mut buf = [0u8; 512];
                let (n, peer) = socket.recv_from(&mut buf).unwrap();
                let qtype = buf[n - 3];
                questions.push(qtype);
                let mut response = buf[..n].to_vec();
                response[2] = 0x81;
                let data = match (qtype, &ipv6) {
                    (28, Ipv6Reply::Silent) => continue,
                    (28, Ipv6Reply::Address) => Ipv6Addr::LOCALHOST.octets().to_vec(),
                    (1, _) => Ipv4Addr::LOCALHOST.octets().to_vec(),
                    _ => Vec::new(),
                };
                if !data.is_empty() {
                    response[7] = 1;
                    response.extend_from_slice(&[0xc0, 12, 0, qtype, 0, 1]);
                    response.extend_from_slice(&[0, 0, 0, 10, 0, data.len() as u8]);
                    response.extend_from_slice(&data);
                }
                socket.send_to(&response, peer).unwrap();
                if !data.is_empty() {
                    break;
                }
            }
            questions
        });
        let address = logs(port, &AtomicUsize::new(0));
        (address.map(|a| a.to_string()), server.join().unwrap())
    }

    #[test]
    fn prefer_ipv6_for_the_local_resolver() {
        assert_eq!(exchange(Ipv6Reply::Address), (Some("::1".into()), vec![28]));
    }

    #[test]
    fn fall_back_after_an_empty_ipv6_answer() {
        assert_eq!(
            exchange(Ipv6Reply::Empty),
            (Some("127.0.0.1".into()), vec![28, 1])
        );
    }

    #[test]
    fn fall_back_when_the_ipv6_question_times_out() {
        assert_eq!(
            exchange(Ipv6Reply::Silent),
            (Some("127.0.0.1".into()), vec![28, 1])
        );
    }
}
