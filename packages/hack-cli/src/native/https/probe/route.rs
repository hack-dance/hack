//! A Compose route must complete authenticated TLS and return an HTTP
//! status. Unlike the Native owner probe this asks only about routing.
use super::*;
use std::net::IpAddr;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RouteStatus {
    Answered,
    Untrusted,
    Rejected,
    Unreachable,
    Timeout,
    Invalid,
}

fn failed(error: &io::Error) -> RouteStatus {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        return RouteStatus::Timeout;
    }
    match error
        .get_ref()
        .and_then(|e| e.downcast_ref::<rustls::Error>())
    {
        Some(rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented) => {
            RouteStatus::Untrusted
        }
        Some(rustls::Error::AlertReceived(_)) => RouteStatus::Rejected,
        _ => RouteStatus::Invalid,
    }
}

fn request(
    io: TcpStream,
    mut session: ClientConnection,
    host: &str,
    until: Instant,
    active: &dyn Fn() -> bool,
) -> io::Result<RouteStatus> {
    let mut socket = Socket { io, until, active };
    while session.is_handshaking() {
        session.complete_io(&mut socket)?;
    }
    let mut stream = Stream::new(&mut session, &mut socket);
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {host}\r\nUser-Agent: hack-global-up\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let mut start = [0; 13];
    stream.read_exact(&mut start)?;
    Ok(
        if matches!(&start[..9], b"HTTP/1.0 " | b"HTTP/1.1 ")
            && matches!(start[9], b'1'..=b'5')
            && start[9..12].iter().all(u8::is_ascii_digit)
            && start[12].is_ascii_whitespace()
        {
            RouteStatus::Answered
        } else {
            RouteStatus::Invalid
        },
    )
}

impl Trust {
    /// For upgrade inventory, verify the published endpoint without sending
    /// an HTTP request. Global startup still requires an HTTP response.
    pub(crate) fn handshake(
        &self,
        io: TcpStream,
        host: &str,
        until: Instant,
        active: impl Fn() -> bool,
    ) -> RouteStatus {
        let Ok(name @ ServerName::DnsName(_)) = ServerName::try_from(host.to_owned()) else {
            return RouteStatus::Invalid;
        };
        let Ok(mut session) = ClientConnection::new(self.config.clone(), name) else {
            return RouteStatus::Invalid;
        };
        let mut socket = Socket {
            io,
            until,
            active: &active,
        };
        while session.is_handshaking() {
            if let Err(error) = session.complete_io(&mut socket) {
                return failed(&error);
            }
        }
        RouteStatus::Answered
    }

    pub(crate) fn route(
        &self,
        host: &str,
        ip: IpAddr,
        port: u16,
        until: Instant,
        active: impl Fn() -> bool,
    ) -> RouteStatus {
        if !hostname(host) || port == 0 || !active() {
            return RouteStatus::Invalid;
        }
        let Ok(name @ ServerName::DnsName(_)) = ServerName::try_from(host.to_owned()) else {
            return RouteStatus::Invalid;
        };
        let Ok(session) = ClientConnection::new(self.config.clone(), name) else {
            return RouteStatus::Invalid;
        };
        let Some(budget) = until.checked_duration_since(Instant::now()) else {
            return RouteStatus::Timeout;
        };
        let stream = match TcpStream::connect_timeout(&SocketAddr::new(ip, port), budget) {
            Ok(stream) => stream,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return RouteStatus::Timeout,
            Err(_) => return RouteStatus::Unreachable,
        };
        request(stream, session, host, until, &active).unwrap_or_else(|e| failed(&e))
    }
}
