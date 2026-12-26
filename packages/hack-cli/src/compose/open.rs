//! Resolve the requested host independently of serving state. Status is
//! observational. Never register the project or update branch usage here.
mod grafana;
pub(crate) mod ports;
use super::{
    Compose, Instance,
    client::Client,
    ingress::{self, Container},
    run::{self, metadata},
    target,
};
use crate::{
    cli::Invocation,
    config::Engine,
    output,
    process::{QuitSignals, Task, interrupted_exit},
    project::Project,
    routes::Route,
    settings,
};
use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use std::{env, io, path::Path, process::ExitCode, sync::atomic::AtomicUsize, time::Duration};
use url::Url;

pub(crate) fn caddy(signal: &AtomicUsize) -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let client = Client {
        cwd: &cwd,
        globals: &Default::default(),
        signal,
    };
    let inspect = |args: &[&str]| {
        let mut command = crate::host::Program::isolated(&client.helper(args))?;
        Task::inspect(&mut command, signal, Duration::from_secs(5))
    };
    let listed = inspect(&[
        "ps",
        "-q",
        "--filter",
        "label=com.docker.compose.project=hack-dev-proxy",
        "--filter",
        "label=com.docker.compose.service=caddy",
    ])?;
    let id = std::str::from_utf8(&listed)
        .ok()?
        .split_whitespace()
        .next()?;
    if !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let data = inspect(&[
        "inspect",
        "--format",
        "{{json .NetworkSettings.Networks}}",
        id,
    ])?;
    let networks: Value = serde_json::from_slice(&data).ok()?;
    let addr = networks["hack-dev"]["IPAddress"].as_str()?;
    addr.parse::<std::net::IpAddr>()
        .ok()
        .map(|_| addr.to_owned())
}

fn runtime<'a>(
    items: &'a [Container],
    project: &Project,
    name: &str,
    instance: &Instance,
) -> Vec<&'a Container> {
    let matches = |item: &&Container| item.project == name;
    let found = items.iter().find(matches).or_else(|| {
        items.iter().find(|item| {
            let dir = Path::new(&item.directory);
            dir.is_absolute()
                && (project.dir == dir || dir.canonicalize().is_ok_and(|path| path == project.dir))
                && instance.branch.as_ref().map_or_else(
                    || !item.project.contains("--"),
                    |slug| item.project.ends_with(&format!("--{slug}")),
                )
        })
    });
    items
        .iter()
        .filter(|item| found.is_some_and(|f| item.project == f.project))
        .collect()
}

fn parse_url(raw: &str) -> Option<Url> {
    let parsed = if raw.contains("://") {
        Url::parse(raw)
    } else {
        Url::parse(&format!("https://{raw}"))
    }
    .ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some(parsed)
}

fn label_matches(
    labels: &[(&str, &str)],
    site: &str,
    hosts: &metadata::Hosts,
    instance: &Instance,
) -> Option<bool> {
    for (key, value) in labels {
        if !ports::site(key) {
            continue;
        }
        for item in value
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            if item.contains(['{', '}', '$', '*']) {
                continue;
            }
            let Some(url) = parse_url(item) else {
                continue;
            };
            let Some(host) = url.host_str() else {
                continue;
            };
            if hosts.rewrite(host, instance.branch.as_deref())? == site {
                return Some(true);
            }
        }
    }
    Some(false)
}

fn service<'a>(
    yaml: &'a Yaml,
    instance: &Instance,
    hosts: &metadata::Hosts,
    target: &'a str,
    host: &str,
    active: &[&Container],
) -> Option<Option<&'a str>> {
    let target = (!matches!(target, "" | "www")).then_some(target);
    if let Some(name) = target
        && active.iter().any(|item| item.service == name)
    {
        return Some(Some(name));
    }
    let mut matched = None;
    for (name, service) in yaml.get("services")?.as_mapping()? {
        let name = name.as_str()?;
        let labels = metadata::labels(service, false)?;
        if target == Some(name)
            && labels.iter().any(|(key, val)| {
                ports::site(key) && !val.is_empty() && !val.contains(['{', '}', '$', '*'])
            })
        {
            return Some(Some(name));
        }
        if matched.is_none() && label_matches(&labels, host, hosts, instance)? {
            matched = Some(name);
        }
    }
    Some(matched)
}

#[derive(PartialEq)]
pub(crate) struct NativeSite {
    pub url: String,
    pub service: Option<String>,
    pub dev: String,
    pub upstream: Option<ports::Upstream>,
    pub notice: Option<String>,
    /// Candidate only. The running generation must also own this hostname.
    pub local: Option<String>,
}
pub(crate) fn native_site(
    cmd: &Invocation,
    project: &Project,
    instance: &Instance,
    home: &Path,
) -> Option<Result<NativeSite, &'static str>> {
    if !cmd.only(&[
        "@target",
        "project",
        "path",
        "prefer",
        "branch",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let raw = settings::trim(cmd.value("@target").unwrap_or_default());
    if raw == "logs" || raw.contains("://") || raw.chars().any(char::is_control) {
        return None;
    }
    let (compose, yaml) = Compose::parse(project, target::start(cmd, project))?;
    let doc = &compose.settings;
    let hosts = metadata::project_hosts(project, doc)?;
    let Some(prefer) = preference(cmd, doc) else {
        return Some(Err(BAD_PREFERENCE));
    };
    let mut url = match project_url(project, doc, instance, raw, &prefer)? {
        Ok(url) => url,
        Err(msg) => return Some(Err(msg)),
    };
    let parsed = parse_url(&url)?;
    let host = parsed.host_str()?;
    if (raw.contains('.') && !host.eq_ignore_ascii_case(raw))
        || host.starts_with('-')
        || parsed.port().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let named = !matches!(raw, "" | "www") && !raw.contains('.');
    let service = if named {
        Some(raw)
    } else {
        service(&yaml, instance, &hosts, "", host, &[])?
    };
    if raw.contains('.') && !hosts.contains(host) && service.is_none() {
        return None;
    }
    let upstream = service
        .and_then(|name| metadata::labels(yaml.get("services")?.get(name)?, false))
        .and_then(|labels| ports::upstream(&labels, host));
    use crate::native::https::{self, Https};
    match https::select(&project.root, Some(&compose.name), || Some(home.to_owned()))? {
        Https::Invalid => return None,
        Https::Port(port) if port != 443 => url.push_str(&format!(":{port}")),
        _ => (),
    }
    let dev = run::selected_host(project, doc, None, "dev")??;
    let qualified = run::selected_host(project, doc, instance.branch.as_deref(), "dev")??;
    let local = service
        .filter(|_| {
            prefer == "auto"
                && !raw.contains('.')
                && matches!(run::selected_host(project, doc, None, "alias"), Some(None))
        })
        .and_then(|key| hack_runtime_core::project::localhost::alias(key, &qualified));
    Some(Ok(NativeSite {
        url,
        service: service.map(str::to_owned),
        dev,
        local,
        upstream,
        notice: instance.notice_text(),
    }))
}

const BAD_PREFERENCE: &str = "--prefer must be 'auto', 'alias', or 'dev'";
fn preference(cmd: &Invocation, doc: &Value) -> Option<String> {
    let prefer = settings::trim(
        cmd.value("prefer")
            .or_else(|| doc.pointer("/open/prefer").and_then(Value::as_str))
            .unwrap_or("auto"),
    )
    .to_ascii_lowercase();
    matches!(prefer.as_str(), "auto" | "dev" | "alias").then_some(prefer)
}

fn project_url(
    project: &Project,
    doc: &Value,
    instance: &Instance,
    raw: &str,
    prefer: &str,
) -> Option<Result<String, &'static str>> {
    let explicit = raw.contains('.') || raw.contains("://");
    if explicit {
        return Some(Ok(if raw.contains("://") {
            raw.to_owned()
        } else {
            format!("https://{raw}")
        }));
    }
    let Some(base) = run::selected_host(project, doc, instance.branch.as_deref(), prefer)? else {
        return Some(Err(
            "OAuth alias host is unavailable. Enable oauth.enabled or use --prefer dev.",
        ));
    };
    Some(Ok(if matches!(raw, "" | "www") {
        format!("https://{base}")
    } else if raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        format!("https://{raw}.{base}")
    } else {
        return None;
    }))
}

type Outcome = io::Result<ExitCode>;

pub fn open(cmd: &Invocation) -> Option<Outcome> {
    if !cmd.only(&[
        "@target",
        "project",
        "path",
        "prefer",
        "branch",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let raw = settings::trim(cmd.value("@target").unwrap_or_default());
    if raw.chars().any(char::is_control) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let project = Project::select(cmd).ok()?;
    let (compose, yaml) = Compose::parse(&project, target::start(cmd, &project))?;
    let doc = &compose.settings;
    if compose.name.contains('$') || super::only_logs(&project.dir).is_none() {
        return None;
    }
    let json = cmd.flag("json");
    let select = || Instance::select(cmd, &project, doc, signal);
    let instance = select();
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let instance = instance?;
    let current = || project.unchanged() && select().as_ref() == Some(&instance);
    if target::engine(cmd, doc)? == Engine::Native {
        if let Some(message) = crate::native::platform_refusal() {
            return Some(output::failure(json, "E_UNSUPPORTED_PLATFORM", &message));
        }
        if raw != "logs" {
            return None;
        }
    }
    let hosts = metadata::project_hosts(&project, doc)?;
    let Some(prefer) = preference(cmd, doc) else {
        return Some(output::usage(json, &cmd.path, BAD_PREFERENCE));
    };
    if raw == "logs" {
        return grafana::open(json, instance.notice_text().as_deref(), signal);
    }
    let explicit = raw.contains('.') || raw.contains("://");
    let url = match project_url(&project, doc, &instance, raw, &prefer)? {
        Ok(url) => url,
        Err(message) => return Some(output::usage(json, &cmd.path, message)),
    };
    let parsed = parse_url(&url)?;
    let host = parsed.host_str()?;
    if host.starts_with('-') {
        return None;
    }
    if explicit
        && !hosts.contains(host)
        && service(&yaml, &instance, &hosts, "", host, &[])?.is_none()
    {
        if !current() {
            return interrupted_exit(signal).map(Ok);
        }
        return crate::routes::external(
            &url,
            &parsed,
            json,
            instance.notice_text().as_deref(),
            signal,
        );
    }
    let mut containers = None;
    let mut proxy = None;
    if !compose.services.is_empty() {
        containers = ingress::inventory(signal);
        if containers.is_some() {
            proxy = caddy(signal);
        }
    }
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let name = instance.name(&compose.name);
    let active = runtime(
        containers.as_deref().unwrap_or_default(),
        &project,
        &name,
        &instance,
    );
    let selected = if compose.services.is_empty() {
        None
    } else {
        service(&yaml, &instance, &hosts, raw, host, &active)?
    };
    let running = active
        .into_iter()
        .filter(|item| item.running && selected.is_none_or(|s| item.service == s))
        .collect::<Vec<_>>();
    let serving = if compose.services.is_empty() {
        yaml.get("services")?
            .as_mapping()?
            .is_empty()
            .then_some(false)
    } else {
        containers.as_ref().map(|_| !running.is_empty())
    };
    let upstream = selected
        .and_then(|name| metadata::labels(&yaml["services"][name], false))
        .and_then(|labels| ports::upstream(&labels, host));
    let direct = ports::direct(
        &parsed,
        running.iter().map(|item| item.ports.as_str()),
        upstream.as_ref(),
    );
    if !current() {
        return interrupted_exit(signal).map(Ok);
    }
    Route {
        url: &url,
        service: selected,
        serving,
        direct,
        backend: crate::routes::Backend::Compose(proxy.as_deref()),
    }
    .show(json, instance.notice_text().as_deref(), signal)
}
