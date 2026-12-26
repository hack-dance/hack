//! Shared browser output. JSON reports the observed route and never opens
//! a browser. A positive stop observation also suppresses launch.
mod dns;
mod external;
pub(crate) use external::show as external;
pub(crate) const SAVED_INVALID: &str = "Saved native routing selection is invalid; values omitted.";
pub(crate) const SAVED_UNSUPPORTED: &str = "Native open requires a saved routed generation and supports only its default or named route. Run hack up to save current routing intent. Values omitted.";
const NO_OPENER: &str = "No program to open URLs on this machine (xdg-open is not installed), so open this URL yourself.";
use crate::{
    host::Program,
    output,
    process::{self, Inherited, interrupted_exit},
};
pub(crate) use dns::{addresses, loopback, resolver};
use serde::Serialize;
use std::{
    io,
    process::{ExitCode, Stdio},
    sync::atomic::AtomicUsize,
};
use url::Url;

#[derive(Serialize)]
struct Report<'a> {
    url: &'a str,
    serving: serde_json::Value,
    dns: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_addresses: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dns_fix_command: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loopback_url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

/// Machine route evidence used by status and detached startup. An
/// unavailable engine is different from a stopped service.
#[derive(Serialize)]
pub(crate) struct Ready {
    pub url: String,
    host: String,
    pub service: Option<String>,
    #[serde(serialize_with = "serving")]
    pub serving: Option<bool>,
    pub dns: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_addresses: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns_fix_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loopback_url: Option<String>,
}

fn serving<S: serde::Serializer>(value: &Option<bool>, out: S) -> Result<S::Ok, S::Error> {
    match *value {
        Some(up) => out.serialize_bool(up),
        None => out.serialize_str("unknown"),
    }
}

#[derive(Default)]
pub(crate) struct Lookups(std::collections::HashMap<String, dns::Lookup>);

impl Lookups {
    pub fn inspect(&mut self, route: Route<'_>, signal: &AtomicUsize) -> Option<Ready> {
        let parsed = Url::parse(route.url).ok()?;
        let host = parsed.host_str()?.trim_matches(['[', ']']);
        let resolution = self
            .0
            .entry(host.into())
            .or_insert_with(|| dns::lookup(host, signal));
        let (dns, addresses) = resolution.classify(host, route.backend);
        let fix = matches!(dns, "wrong_address" | "unconfigured");
        Some(Ready {
            url: route.url.to_owned(),
            host: host.to_owned(),
            service: route.service.map(str::to_owned),
            serving: route.serving,
            dns,
            resolved_addresses: addresses.map(<[String]>::to_vec),
            dns_fix_command: fix.then(|| route.backend.fix(host)),
            loopback_url: route.direct.filter(|_| fix && route.serving == Some(true)),
        })
    }
}

impl Ready {
    pub fn native(url: &str, serving: bool, signal: &AtomicUsize) -> Option<Self> {
        let parsed = Url::parse(url).ok()?;
        Lookups::default().inspect(
            Route {
                url,
                service: None,
                serving: Some(serving),
                direct: None,
                backend: Backend::Native(parsed.host_str()?, None),
            },
            signal,
        )
    }

    pub fn lines(&self) -> String {
        Self::format_lines(std::slice::from_ref(self))
    }

    pub fn format_lines(routes: &[Self]) -> String {
        let mut text = String::new();
        let mut fixes = Vec::new();
        for route in routes {
            let state = match route.serving {
                Some(true) => "serving",
                Some(false) => "not serving",
                None => "serving unknown",
            };
            let service = route
                .service
                .as_deref()
                .map_or_else(String::new, |name| format!(" [{name}]"));
            text.push_str(&format!(
                "\n  {}{service}  {state} · dns: {}",
                route.url,
                route.dns.replace('_', " ")
            ));
            if let Some(url) = &route.loopback_url {
                text.push_str(&format!(" -> loopback: {url}"));
            }
            if let Some(command) = &route.dns_fix_command
                && !fixes.contains(&command)
            {
                fixes.push(command);
            }
        }
        for command in fixes {
            text.push_str(&format!("\n  Fix DNS: {command}"));
        }
        text
    }
}

pub(crate) fn opener(url: &str) -> Option<Program> {
    let name = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = process::tool(name);
    command.current_dir(std::env::current_dir().ok()?).arg(url);
    Program::prepare(&command)
}

/// Saved addresses already carry their routing decision. No DNS, engine
/// status or proxy observation can replace that address.
pub(crate) fn saved(
    url: &str,
    json: bool,
    signal: &AtomicUsize,
    current: impl FnOnce() -> bool,
) -> io::Result<ExitCode> {
    let program = if json { None } else { opener(url) };
    let valid = current();
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    if !valid {
        return output::failure(json, "E_CONFIG_INVALID", SAVED_INVALID);
    }
    if json {
        return address_json(url, serde_json::json!({"url":url}));
    }
    if let Some(program) = program {
        return launch(program, url, signal);
    }
    output::diagnostic(NO_OPENER);
    output::text(url).map(|()| ExitCode::SUCCESS)
}

fn proxy_refusal(
    parsed: &Url,
    answer: &dns::Lookup,
    json: bool,
    notice: Option<&str>,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    if parsed.port().is_some() || !answer.needs_proxy() {
        return None;
    }
    let dns::Lookup::Found(addresses) = answer else {
        return None;
    };
    let port = match parsed.scheme() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let issue = crate::proxy::warning(port, addresses, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let issue = issue?;
    if let Some(note) = notice {
        output::diagnostic(note);
    }
    Some(output::failure(json, "E_GLOBAL_INFRA_DOWN", &issue))
}

fn local_network_hint(url: &str) {
    if cfg!(target_os = "macos")
        && Url::parse(url).is_ok_and(|parsed| {
            parsed
                .host_str()
                .is_some_and(|s| s.trim_end_matches('.').ends_with(".local"))
        })
    {
        output::diagnostic(
            "Hint: on macOS, browsers other than Safari need a one-time Local Network permission to open .local names (System Settings > Privacy & Security > Local Network). See docs/guides/macos-browser-network.md.",
        );
    }
}

fn address_json(url: &str, data: impl Serialize) -> io::Result<ExitCode> {
    output::json(data)?;
    local_network_hint(url);
    Ok(ExitCode::SUCCESS)
}

fn launch(program: Program, url: &str, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let events = Inherited::listen()?;
    output::text(&format!("Opening {url}"))?;
    local_network_hint(url);
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    let child = program
        .into_command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    events.wait(child).map(ExitCode::from)
}

#[derive(Clone, Copy)]
pub(crate) enum Backend<'a> {
    Compose(Option<&'a str>),
    Native(&'a str, Option<(&'a str, &'a str)>),
}

impl Backend<'_> {
    fn fix(&self, host: &str) -> String {
        let Self::Native(dev, _) = self else {
            return "hack global install".into();
        };
        let normalized = host.trim_end_matches('.');
        let dev = dev.trim_end_matches('.');
        let name = if normalized == dev
            || normalized
                .strip_suffix(dev)
                .is_some_and(|left| left.ends_with('.'))
        {
            dev
        } else {
            normalized
        };
        let built_in = |host: &str| {
            host == "hack"
                || host == "hack.local"
                || host == "hack.gy"
                || host.ends_with(".hack")
                || host.ends_with(".hack.local")
        };
        if !built_in(normalized)
            && !built_in(name)
            && let Some((_, suffix)) = name.split_once('.')
            && !matches!(suffix, "" | "hack" | "hack.local" | "hack.gy")
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            return format!("hack global dns activate --domain {suffix}");
        }
        "hack doctor --fix".into()
    }
}

pub(crate) struct Route<'a> {
    pub url: &'a str,
    pub service: Option<&'a str>,
    pub serving: Option<bool>,
    pub direct: Option<String>,
    pub backend: Backend<'a>,
}

impl Route<'_> {
    pub fn show(
        &self,
        json: bool,
        notice: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<io::Result<ExitCode>> {
        let url = self.url;
        let parsed = Url::parse(url).ok()?;
        let host = parsed.host_str()?.trim_matches(['[', ']']);
        let resolution = dns::lookup(host, signal);
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        if matches!(self.backend, Backend::Compose(_))
            && let Some(reply) = proxy_refusal(&parsed, &resolution, json, notice, signal)
        {
            return Some(reply);
        }
        let fallback = resolution.fallback(
            self.backend,
            self.serving,
            parsed.port(),
            |alias, run, port| {
                self.service.is_some_and(|service| {
                    crate::native::https::serves_alias(alias, run, service, port, signal).is_some()
                })
            },
        );
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        let url = fallback.as_deref().unwrap_or(url);
        let mut tips = Vec::new();
        let (dns, resolved_addresses) = if fallback.is_some() {
            let local = Url::parse(url).ok()?;
            tips.push(format!("DNS for {host} is unconfigured. Using {url}."));
            resolution.classify(local.host_str()?, self.backend)
        } else {
            resolution.classify(host, self.backend)
        };
        if self.serving == Some(false) {
            tips.push(format!(
                "{url} is not serving right now. Check `hack ps` for the service state."
            ));
        }
        let command =
            matches!(dns, "unconfigured" | "wrong_address").then(|| self.backend.fix(host));
        let fix = command.as_deref();
        if let Some(command) = fix {
            let issue = match resolved_addresses {
                Some(list) => format!("resolves to the wrong address ({})", list.join(", ")),
                None => "is unconfigured".to_owned(),
            };
            tips.push(format!("DNS for {host} {issue}. Fix it with: {command}."));
        }
        let direct = fix.and(self.direct.as_deref());
        if let Some(direct) = direct {
            tips.push(format!("Working loopback URL: {direct}"));
        }
        let hint = (!tips.is_empty()).then(|| tips.join(" "));
        if let Some(msg) = notice {
            output::diagnostic(msg);
        }
        if json {
            return Some(address_json(
                url,
                Report {
                    url,
                    serving: self.serving.map_or_else(|| "unknown".into(), Into::into),
                    dns,
                    resolved_addresses,
                    dns_fix_command: fix,
                    loopback_url: direct,
                    hint,
                },
            ));
        }
        let state = match self.serving {
            Some(true) => "serving",
            Some(false) => "not serving",
            None => "serving unknown",
        };
        let suffix = self.service.map(|s| format!(" [{s}]")).unwrap_or_default();
        let alt = direct
            .map(|s| format!(" -> loopback: {s}"))
            .unwrap_or_default();
        let dns = dns.replace('_', " ");
        let mut status = format!("  {url}{suffix}  {state} · dns: {dns}{alt}");
        if let Some(fix) = fix {
            status.push_str(&format!("\n  Fix DNS: {fix}"));
        }
        let Some(opener) = opener(url) else {
            output::diagnostic(&status);
            output::diagnostic(NO_OPENER);
            return Some(output::text(url).map(|_| ExitCode::SUCCESS));
        };
        Some((|| {
            output::text(&status)?;
            if let Some(hint) = hint {
                output::diagnostic(&format!("WARN: {hint}"));
            }
            match self.serving {
                Some(false) => Ok(ExitCode::SUCCESS),
                _ => launch(opener, url, signal),
            }
        })())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_keeps_the_base_resolver_domain() {
        assert_eq!(
            Backend::Native("shop.example.test", None).fix("work.shop.example.test"),
            "hack global dns activate --domain example.test"
        );
    }
}
