//! An explicit URL outside the project has no project service status. Keep
//! DNS advice separate so the opener never treats it as a stopped service.
use super::{AtomicUsize, ExitCode, Serialize, Url, dns, interrupted_exit, launch, opener, output};
use std::{io, net::IpAddr};

#[cfg(target_os = "linux")]
mod linux;

#[derive(Serialize)]
struct Address<'a> {
    url: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dns: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

#[cfg(not(target_os = "linux"))]
const FIX: &str = "hack doctor shows the DNS checks, and hack global install sets up Hack's domains (it asks for sudo once). A machine set up by an earlier Hack version may only resolve the older suffix: either run hack global install, or give the project a host under a suffix that already resolves here with hack config set dev_host <name>.<suffix>.";

#[cfg(target_os = "macos")]
fn unconfigured(host: &str) -> Option<(&'static str, String)> {
    let suffix = ["hack.local", "hack", "hack.gy"]
        .into_iter()
        .find(|suffix| host.ends_with(&format!(".{suffix}")))?;
    let file = format!("/etc/resolver/{suffix}");
    let error = std::fs::metadata(&file).err()?;
    matches!(error.kind(),io::ErrorKind::NotFound|io::ErrorKind::NotADirectory).then(||(
        "unconfigured",format!("Hack's DNS for the {suffix} suffix is not set up on this Mac (no {file}), and the lookup for {host} did not answer in time, so the URL may not open. {FIX}")
    ))
}

fn advice(_parsed: &Url, host: &str, answer: dns::Lookup) -> Option<(&'static str, String)> {
    if host == "localhost" || host.ends_with(".localhost") || host.parse::<IpAddr>().is_ok() {
        return None;
    }
    match answer {
        dns::Lookup::Missing => {
            #[cfg(target_os = "linux")]
            let fix = linux::fix(_parsed);
            #[cfg(not(target_os = "linux"))]
            let fix = FIX;
            Some((
                "unresolved",
                format!("{host} has no address on this machine, so the URL will not open. {fix}"),
            ))
        }
        #[cfg(target_os = "macos")]
        dns::Lookup::Unknown => unconfigured(host),
        _ => None,
    }
}

pub(crate) fn show(
    url: &str,
    parsed: &Url,
    json: bool,
    notice: Option<&str>,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let host = parsed.host_str()?.trim_matches(['[', ']']);
    let answer = dns::lookup(host, signal);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    if let Some(reply) = super::proxy_refusal(parsed, &answer, json, notice, signal) {
        return Some(reply);
    }
    let (dns, hint) = advice(parsed, host, answer).unzip();
    if let Some(note) = notice {
        output::diagnostic(note);
    }
    if json {
        return Some(super::address_json(url, Address { url, dns, hint }));
    }
    let Some(program) = opener(url) else {
        if let Some(hint) = hint {
            output::diagnostic(&hint);
        }
        output::diagnostic(super::NO_OPENER);
        return Some(output::text(url).map(|()| ExitCode::SUCCESS));
    };
    if let Some(hint) = hint {
        output::diagnostic(&format!("WARN: {hint}"));
    }
    Some(launch(program, url, signal))
}
