//! Two processes can get different public answers for `logs.hack.gy`, and
//! only the first lookup can be slow. Settle just those two differences.
//! Any other answer stays as printed, so a real mismatch still fails.
use serde_json::{Value, json};
use std::net::IpAddr;

const ID: &str = "dns:hack.gy";
const ANSWER: &str = "logs.hack.gy → ";
const LOOKUPS: [&str; 3] = ["dns:hack.local", "dns:hack", ID];

/// The family of a canonical, globally routable unicast address. Local,
/// reserved and documentation ranges are never rotating public answers.
fn public(token: &str) -> Option<&'static str> {
    let address: IpAddr = token.parse().ok()?;
    if address.to_string() != token {
        return None;
    }
    match address {
        IpAddr::V4(ip) => {
            let reserved = ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || matches!(
                    ip.octets(),
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18 | 19, ..]
                );
            (!reserved).then_some("<public IPv4>")
        }
        IpAddr::V6(ip) => {
            let part = ip.segments();
            let reserved = part[0] & 0xe000 != 0x2000
                || part[0] == 0x2001 && (part[1] < 0x200 || part[1] == 0xdb8)
                || part[0] == 0x2002
                || part[0] == 0x3fff && part[1] < 0x1000;
            (!reserved).then_some("<public IPv6>")
        }
    }
}

/// The row must be the one public warning. The summary may repeat only
/// that same answer.
pub fn report(body: &mut Value) {
    let Some(rows) = body["data"]["checks"].as_array_mut() else {
        return;
    };
    let mut rows = rows.iter_mut().filter(|row| row["id"] == ID);
    let (Some(row), None) = (rows.next(), rows.next()) else {
        return;
    };
    let printed = row["detail"].as_str().unwrap_or_default().to_owned();
    let Some(family) = printed.strip_prefix(ANSWER).and_then(public) else {
        return;
    };
    if row["status"] != "warn" {
        return;
    }
    row["detail"] = json!(format!("{ANSWER}{family}"));
    for line in body["data"]["summary"].as_array_mut().into_iter().flatten() {
        if let Some(text) = line.as_str() {
            *line = json!(answer(text, Some(&printed)));
        }
    }
}

/// Replace a whole address after the row name. It can end the line, a
/// summary item or a colored span.
fn answer(text: &str, only: Option<&str>) -> String {
    let marker = format!("{ID}: {ANSWER}");
    let mut parts = text.split(&marker);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str(&marker);
        let end = part
            .find(|c: char| !c.is_ascii_hexdigit() && !matches!(c, '.' | ':'))
            .unwrap_or(part.len());
        let (token, rest) = part.split_at(end);
        let whole = rest.is_empty() || rest.starts_with(['\n', ';', '\x1b']);
        let same = only.is_none_or(|printed| printed.strip_prefix(ANSWER) == Some(token));
        match public(token) {
            Some(family) if whole && same => out.push_str(family),
            _ => out.push_str(token),
        }
        out.push_str(rest);
    }
    out
}

fn uncolored(line: &str) -> String {
    let mut out = String::new();
    let mut parts = line.split("\x1b[");
    out.push_str(parts.next().unwrap_or_default());
    for part in parts {
        out.push_str(part.split_once('m').map_or(part, |(_, text)| text));
    }
    out
}

fn slow_lookup(line: &str) -> bool {
    let row = line
        .strip_prefix("│  ")
        .and_then(|row| row.strip_suffix('│'))
        .and_then(|row| row.trim_end().strip_suffix("ms)"))
        .and_then(|row| row.split_once(" ("));
    row.is_some_and(|(id, ms)| LOOKUPS.contains(&id) && ms.parse::<u64>().is_ok_and(|ms| ms >= 500))
}

/// Drop the timing note only if every row in it is a host name lookup.
fn without_slow_lookups(text: &str) -> String {
    let lines = text.split_inclusive('\n').collect::<Vec<_>>();
    let plain = lines
        .iter()
        .map(|line| uncolored(line.trim_end_matches('\n')))
        .collect::<Vec<_>>();
    let Some(title) = plain
        .iter()
        .position(|line| line.starts_with("◇  Slow checks ─"))
    else {
        return text.to_owned();
    };
    let blank = |line: &String| {
        line.strip_prefix('│')
            .and_then(|line| line.strip_suffix('│'))
            .is_some_and(|line| line.trim().is_empty())
    };
    let rows = plain[title + 1..]
        .iter()
        .take_while(|line| !line.starts_with('├'))
        .collect::<Vec<_>>();
    let end = title + 1 + rows.len();
    let lookups = title > 0
        && plain[title - 1] == "│"
        && plain.get(end).is_some_and(|line| line.ends_with('╯'))
        && rows.len() > 2
        && blank(rows[0])
        && blank(rows[rows.len() - 1])
        && rows[1..rows.len() - 1].iter().all(|line| slow_lookup(line));
    if lookups {
        lines[..title - 1].concat() + &lines[end + 1..].concat()
    } else {
        text.to_owned()
    }
}

pub fn text(text: &str) -> String {
    answer(&without_slow_lookups(text), None)
}

mod tests {
    use super::*;

    const FIRST: &str = "logs.hack.gy → 104.21.7.9";
    const SECOND: &str = "logs.hack.gy → 172.67.130.4";
    const V6: &str = "logs.hack.gy → 2606:4700:3031::6815:709";

    fn json(status: &str, detail: &str) -> Value {
        let mut body = json!({"ok":true,"data":{
            "checks":[{"id":"dns:hack","status":"warn","detail":"Unable to resolve logs.hack"},
                {"id":ID,"status":status,"detail":detail}],
            "summary":["Sessions: ok",format!("Resolver & DNS: warn - {ID}: {detail}; coredns forwarding: down")]}});
        report(&mut body);
        body
    }
    fn plain(detail: &str) -> String {
        text(&format!(
            "!  Resolver & DNS  2 warnings\n   {ID}: {detail}; coredns forwarding: down\n   {ID}: {detail}\n"
        ))
    }
    fn colored(detail: &str) -> String {
        text(&format!(
            "\x1b[33m!\x1b[0m  Resolver & DNS\n\x1b[2m   {ID}: {detail}\x1b[0m\n"
        ))
    }

    #[test]
    fn rotating_public_answers_of_one_family_are_equal() {
        let other = "logs.hack.gy → 2606:4700:3036::ac43:8204";
        for (a, b) in [(FIRST, SECOND), (V6, other)] {
            assert_eq!(json("warn", a), json("warn", b));
            assert_eq!(plain(a), plain(b));
            assert_eq!(colored(a), colored(b));
        }
        assert!(plain(FIRST).contains("logs.hack.gy → <public IPv4>; coredns"));
        assert!(json("warn", V6).to_string().contains("<public IPv6>"));
    }

    #[test]
    fn every_other_difference_still_fails() {
        for detail in [
            V6,
            "logs.hack.gy → 127.0.0.1",
            "logs.hack.gy → ::1",
            "logs.hack.gy → 172.30.0.2",
            "logs.hack.gy → 10.0.0.1",
            "logs.hack.gy → 100.64.0.1",
            "logs.hack.gy → 169.254.1.1",
            "logs.hack.gy → 192.0.2.1",
            "logs.hack.gy → 198.18.0.1",
            "logs.hack.gy → 0.0.0.0",
            "logs.hack.gy → 224.0.0.1",
            "logs.hack.gy → fd00::1",
            "logs.hack.gy → fe80::1",
            "logs.hack.gy → 2001:db8::1",
            "logs.hack.gy → ::ffff:104.21.7.9",
            "logs.hack.gy → 104.21.7",
            "logs.hack.gy → 104.21.007.9",
            "logs.hack.gy → 104.21.7.9.",
            "logs.hack.gy → 104.21.7.9 (cached)",
            "logs.hack.gy → 104.21.7.9x",
            "logs.hack.gy -> 104.21.7.9",
            "logs.hack.gy →  104.21.7.9",
            "logs.hack.gy → ",
            "doctor.hack.local → 104.21.7.9",
            "Unable to resolve logs.hack.gy (run: hack global install)",
            "Timed out",
            "",
        ] {
            assert_ne!(json("warn", FIRST), json("warn", detail), "{detail}");
            assert_ne!(plain(FIRST), plain(detail), "{detail}");
            assert_ne!(colored(FIRST), colored(detail), "{detail}");
        }
        // A public answer never makes the check healthy.
        for status in ["ok", "error"] {
            assert_ne!(json("warn", FIRST), json(status, SECOND), "{status}");
        }
        // The other names have no public zone to rotate.
        let row = |ip: &str| {
            let mut body = json!({"data":{"checks":[{"id":"dns:hack","status":"warn",
                "detail":format!("logs.hack → {ip}")}],"summary":[]}});
            report(&mut body);
            (body, text(&format!("   dns:hack: logs.hack → {ip}\n")))
        };
        assert_ne!(row("104.21.7.9").0, row("172.67.130.4").0);
        assert_ne!(row("104.21.7.9").1, row("172.67.130.4").1);
        // The summary cannot name an answer the row does not have.
        let mut body = json!({"data":{"checks":[{"id":ID,"status":"warn","detail":FIRST}],
            "summary":[format!("{ID}: {SECOND}")]}});
        report(&mut body);
        assert!(body["data"]["summary"][0].as_str().unwrap().ends_with("4"));
        // Only text is compared as text.
        let mut body = json!({"data":{"checks":[{"id":ID,"status":"warn","detail":FIRST}],
            "summary":[null, 7]}});
        report(&mut body);
        assert_eq!(body["data"]["summary"], json!([null, 7]));
    }

    #[test]
    fn only_lookup_timings_leave_the_report() {
        let note = |rows: &[&str], color: bool| {
            let paint = |text: &str, open: u8, close: u8| {
                if color {
                    format!("\x1b[{open}m{text}\x1b[{close}m")
                } else {
                    text.to_owned()
                }
            };
            let bar = paint("│", 90, 39);
            let blank = format!("{bar}{:26}{bar}\n", "");
            let rows = rows
                .iter()
                .map(|row| format!("{bar}  {}{:4}{bar}\n", paint(row, 2, 22), ""))
                .collect::<String>();
            format!(
                "before\n{bar}\n{}  Slow checks {}\n{blank}{rows}{blank}{}\nafter\n",
                paint("◇", 32, 39),
                paint("─────╮", 90, 39),
                paint("├─────╯", 90, 39)
            )
        };
        for color in [false, true] {
            let slow = ["dns:hack.local (3001ms)", "dns:hack.gy (612ms)"];
            assert_eq!(text(&note(&slow, color)), "before\nafter\n");
            for rows in [
                &["docker daemon (700ms)"][..],
                &["dns:hack (612ms)", "docker daemon (700ms)"],
                &["dns:hack (499ms)"],
                &["dns:hack 612ms"],
                &["dns:hack.example (612ms)"],
                &[],
            ] {
                let printed = note(rows, color);
                assert_eq!(text(&printed), printed, "{rows:?}");
            }
        }
    }
}
