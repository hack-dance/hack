//! Private Caddy upstream for the bare localhost index. The listener port
//! comes from the generated Caddyfile. Never interpolate request headers,
//! registry paths, project metadata or arbitrary URLs into HTML.
use super::{RequestMode, head, publication};
use std::collections::BTreeSet;

pub(super) fn port(bytes: &[u8]) -> Option<u16> {
    let request = head(bytes, &RequestMode::Read).ok()?;
    let headers = request.headers;
    let host = headers.get("host")?;
    let configured = headers.get("x-hack-https-port")?;
    let port = configured.parse::<u16>().ok()?;
    (request.path == "/projects"
        && port != 0
        && port.to_string() == *configured
        && !headers.contains_key("forwarded")
        && !headers.contains_key("x-forwarded-host")
        && (host.eq_ignore_ascii_case("localhost")
            || host.eq_ignore_ascii_case(&format!("localhost:{port}"))))
    .then_some(port)
}

pub(super) fn page(
    port: u16,
    names: Vec<String>,
    mut live: impl FnMut(&str) -> Option<bool>,
) -> Option<Vec<u8>> {
    let suffix = if port == 443 {
        String::new()
    } else {
        format!(":{port}")
    };
    let mut body = String::from(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Local projects</title><h1>Local projects</h1><ul>",
    );
    for name in names.into_iter().collect::<BTreeSet<_>>() {
        // A canonical DNS name contains only lowercase ASCII letters,
        // digits, hyphens and dots. Reject URL and HTML syntax outright.
        if name
            .strip_suffix(".localhost")
            .is_some_and(|stem| stem.contains('.'))
            && publication::normalize_hostname(&name).ok().as_ref() == Some(&name)
            && live(&name)?
        {
            body.push_str(&format!(
                "<li><a href=\"https://{name}{suffix}/\">{name}</a></li>"
            ));
        }
    }
    body.push_str("</ul></html>");
    let headers = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; base-uri 'none'; frame-ancestors 'none'\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        body.len()
    );
    Some((headers + &body).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_original_bare_host_and_listener_port_admit_the_index() {
        let request = |headers: &str| {
            port(
                format!("GET /projects HTTP/1.1\r\nX-Hack-HTTPS-Port: 18443\r\n{headers}\r\n\r\n")
                    .as_bytes(),
            )
        };
        for good in ["Host: localhost", "hOsT: LOCALHOST:18443"] {
            assert_eq!(request(good), Some(18443));
        }
        for bad in [
            "Host: localhost:443",
            "Host: localhost:0",
            "Host: localhost:+18443",
            "Host: localhost:018443",
            "Host: localhost:65536",
            "Host: localhost:",
            "Host: localhost:18443:80",
            "Host: localhost.",
            "Host: localhost,evil",
            "Host: localhost@evil",
            "Host: localhost/other",
            "Host: evil.localhost",
            "Host: localhost.evil",
            "Host: 127.0.0.1",
            "Host: [::1]",
            "Host: ",
            "X-Forwarded-Host: localhost",
            "Host: elsewhere\r\nX-Forwarded-Host: localhost",
            "Host: localhost\r\nForwarded: host=localhost",
            "Host: localhost\r\nX-Forwarded-Host: elsewhere",
            "Host: localhost\r\nhOST: localhost",
            "Host: localhost\r\nHost: elsewhere",
            "Host: localhost\r\nX-Hack-HTTPS-Port: 443",
            "Host : localhost",
            "Host: local\thost",
            "Host: localhost\r\n Content-Length: 1",
        ] {
            assert_eq!(request(bad), None, "{bad:?}");
        }
        assert_eq!(
            port(b"GET /projects HTTP/1.1\r\nHost: localhost\r\n\r\n"),
            None
        );
    }

    #[test]
    fn links_are_live_canonical_dns_names_on_the_real_listener_only() {
        let names = [
            "web.shop.localhost",
            "api.work.shop.localhost",
            "web.shop.localhost",
            "gone.shop.localhost",
            "shop.hack.local",
            "shop.hack.gy",
            "localhost",
            "evil.example",
            "a.b.localhost.evil",
            "a.b/?.localhost",
            "a.b%40.localhost",
            "a.b@evil.localhost",
            "a.b:443.localhost",
            "a.b\"/><script>.localhost",
            "a.b&.localhost",
            "a..localhost",
        ];
        for (port, suffix) in [(18443, ":18443"), (9443, ":9443"), (443, "")] {
            let reply = page(port, names.map(str::to_owned).to_vec(), |name| {
                Some(!name.starts_with("gone."))
            })
            .unwrap();
            let text = String::from_utf8(reply).unwrap();
            let (headers, body) = text.split_once("\r\n\r\n").unwrap();
            assert!(headers.contains(&format!("Content-Length: {}", body.len())));
            assert_eq!(body.matches("<li>").count(), 2);
            for name in ["api.work.shop.localhost", "web.shop.localhost"] {
                assert!(body.contains(&format!("href=\"https://{name}{suffix}/\">{name}</a>")));
            }
            assert!(!body.contains("<script>"));
        }
        assert!(page(443, vec!["web.shop.localhost".into()], |_| None).is_none());
    }
}
