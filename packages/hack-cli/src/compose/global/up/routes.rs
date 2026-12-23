//! CoreDNS must point only to the selected proxy. TLS uses its running
//! root and an HTTP response. Never substitute the system roots or a file
//! from an earlier installation when the Docker witness is unavailable.
mod https;
use super::*;
use std::net::IpAddr;

#[derive(Debug, PartialEq)]
enum Look {
    Answer,
    Unknown(String),
    Retry(String),
    Refused(String),
}

impl Look {
    fn settled(&self) -> bool {
        matches!(self, Self::Answer | Self::Unknown(_))
    }
    fn result(&self) -> Value {
        match self {
            Self::Answer => json!({"state":"ready"}),
            Self::Refused(detail) => json!({"state":"not-ready","detail":detail}),
            Self::Unknown(detail) | Self::Retry(detail) => {
                json!({"state":"unknown","detail":detail})
            }
        }
    }
}

fn hostname(compose: &str) -> String {
    for line in compose.lines() {
        let Some(value) = line.trim_start().strip_prefix("caddy:") else {
            continue;
        };
        let s = value
            .trim_start()
            .trim_start_matches(['\'', '"'])
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '\'' | '"'))
            .next()
            .unwrap_or_default();
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("schemas.") && crate::config::domain(&lower) {
            return lower;
        }
    }
    "schemas.hack.local".to_owned()
}

fn join(ips: &[IpAddr]) -> String {
    ips.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn lookup(code: Option<i32>, out: &str, expected: &[IpAddr]) -> Look {
    if code == Some(0) {
        if expected.is_empty() {
            return Look::Unknown("the proxy container's address could not be read, so the DNS answer was not compared".into());
        }
        let mut answers = Vec::new();
        for line in out
            .lines()
            .skip_while(|line| !line.trim_start().starts_with("Name:"))
        {
            let Some((key, value)) = line.trim_start().split_once(':') else {
                continue;
            };
            if let Some(suffix) = key.strip_prefix("Address")
                && (suffix.is_empty() || suffix.trim().parse::<u16>().is_ok())
                && let Ok(ip) = value.trim().parse::<IpAddr>()
            {
                answers.push(ip)
            }
        }
        if !answers.is_empty() && answers.iter().all(|ip| expected.contains(ip)) {
            return Look::Answer;
        }
        let actual = if answers.is_empty() {
            "with no address".to_owned()
        } else {
            join(&answers)
        };
        return Look::Refused(format!(
            "CoreDNS answered {actual}, not only the proxy's address ({})",
            join(expected)
        ));
    }
    if matches!(code, Some(126 | 127)) {
        return Look::Unknown(
            "the proxy image has no nslookup, so DNS through CoreDNS was not checked".into(),
        );
    }
    let lower = out.to_ascii_lowercase();
    if ["nxdomain", "can't find", "servfail", "refused"]
        .iter()
        .any(|s| lower.contains(s))
    {
        return Look::Refused("CoreDNS did not resolve the name".into());
    }
    Look::Retry("the DNS query through CoreDNS did not complete".into())
}

impl Runner<'_> {
    fn dns(&self, name: &str, runtime: &https::Runtime) -> Look {
        // A verified Caddy ID allows one bounded Docker call without a
        // second Compose lookup that could change the selected container.
        let mut cmd = if let Some(id) = runtime.container() {
            let mut c = self.stack.command();
            c.args(["exec", id]);
            c
        } else {
            let mut c = self.stack.compose("caddy");
            c.args(["exec", "-T", "caddy"]);
            c
        };
        cmd.args(["nslookup", name, "coredns"]);
        let ips = &runtime.ips;
        let Ok(response) = Task::capture_bounded(
            &mut cmd,
            &[],
            self.signal,
            Duration::from_secs(3),
            65536,
            65536,
        ) else {
            return lookup(None, "", ips);
        };
        let out = format!(
            "{}\n{}",
            String::from_utf8_lossy(&response.stdout),
            String::from_utf8_lossy(&response.stderr)
        );
        lookup(response.status.code(), &out, ips)
    }

    pub(super) fn routes(&self, source: &str) -> Result<Value, Problem> {
        let name = hostname(source);
        let start = Instant::now();
        let mut next = 3;
        let mut dns = None;
        let mut tls = None;
        let mut runtime = https::Runtime::read(self);
        loop {
            self.check()?;
            if dns.as_ref().is_none_or(|v: &Look| !v.settled()) {
                if dns.is_some() && runtime.ips.is_empty() {
                    runtime = https::Runtime::read(self)
                }
                dns = Some(self.dns(&name, &runtime));
            }
            if tls.as_ref().is_none_or(|v: &Look| !v.settled()) {
                tls = Some(runtime.probe(self, &name));
            }
            if !runtime.current(self) {
                return Err(Problem::changed());
            }
            let (Some(d), Some(t)) = (&dns, &tls) else {
                unreachable!()
            };
            let elapsed = start.elapsed();
            if d.settled() && t.settled() || elapsed >= Duration::from_secs(15) {
                for look in [d, t] {
                    if let Look::Unknown(why) | Look::Retry(why) = look {
                        self.log("INFO", &format!("Not checked: {why}."));
                    }
                }
                return Ok(json!({"dns":d.result(),"https":t.result()}));
            }
            if elapsed.as_secs() >= next {
                let pending = match (d.settled(), t.settled()) {
                    (true, _) => "https",
                    (_, true) => "dns",
                    _ => "dns and https",
                };
                self.log(
                    "STEP",
                    &format!(
                        "Waiting for {pending} through the proxy ({} s)…",
                        elapsed.as_secs_f64().round()
                    ),
                );
                next = elapsed.as_secs() + 3;
            }
            self.pause(Duration::from_millis(250))?;
        }
    }
}

pub(super) fn failure(routes: &Value) -> Option<Problem> {
    let details = ["dns", "https"]
        .into_iter()
        .filter(|k| routes[*k]["state"] == "not-ready")
        .filter_map(|k| routes[k]["detail"].as_str())
        .collect::<Vec<_>>();
    (!details.is_empty()).then(||Problem::new("E_GLOBAL_NOT_READY",format!("The global proxy's containers are running, but within 15 s {}.\nSee why: docker logs --tail 50 hack-dev-proxy-caddy-1; docker logs --tail 50 hack-dev-proxy-coredns-1; hack doctor",details.join(", and "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_answers_after_the_name_belong_to_the_route() {
        let ips = ["192.0.2.2".parse().unwrap(), "2001:db8::2".parse().unwrap()];
        let full = "Server: core\nAddress: 192.0.2.53\nName: schemas.example\nAddress 1: 192.0.2.2\nAddress: 2001:db8::2";
        assert_eq!(lookup(Some(0), full, &ips), Look::Answer);
        for mismatch in ["Address: 192.0.2.2", &format!("{full}\nAddress: 192.0.2.3")] {
            assert!(matches!(lookup(Some(0), mismatch, &ips), Look::Refused(_)));
        }
        assert!(matches!(
            lookup(Some(1), "NXDOMAIN", &ips),
            Look::Refused(_)
        ));
        assert!(matches!(lookup(Some(126), "", &ips), Look::Unknown(_)));
        assert!(matches!(lookup(Some(0), full, &[]), Look::Unknown(_)));
        assert!(matches!(lookup(None, "", &ips), Look::Retry(_)));
        assert_eq!(
            hostname("  caddy: 'schemas.example,service.example'"),
            "schemas.example"
        );
        assert_eq!(
            hostname("caddy: schemas.invalid/path"),
            "schemas.hack.local"
        );
    }
}
