//! Verify the actual proxy and its live dispatch. Admin reads and certificate
//! checks run inside the bound proxy and never contact an arbitrary host.
use super::{
    Error, Formats, Probe, Result, Routes, batch, id, lines,
    proxy::{Expected, Projection},
};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeSet, net::Ipv4Addr};
use url::Url;

const PROXY_PROJECT: &str = "hack-dev-proxy";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Network {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proxy {
    id: String,
    project: String,
    service: String,
    running: bool,
    network: String,
    ip: Ipv4Addr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: String,
    project: String,
    owner: String,
    instance: String,
    generation: String,
    service: String,
    oneoff: String,
    running: bool,
    network: Value,
    ip: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OneOff {
    id: String,
    route_labels: Vec<Option<String>>,
}

pub(super) fn unexposed(probe: &mut impl Probe, formats: &Formats, selected: &str) -> Result<()> {
    if !id(selected) {
        return Err(Error::Ownership);
    }
    let raw = probe.read(&[
        "container",
        "inspect",
        "--format",
        &formats.oneoff,
        selected,
    ])?;
    let row: OneOff = serde_json::from_slice(&raw).map_err(|_| Error::Probe)?;
    if row.id != selected || row.route_labels != [None] {
        return Err(Error::Ownership);
    }
    Ok(())
}

fn targets(batch: &[String], raw: &[u8], rows: &mut Vec<Target>) -> Result<()> {
    let mut ids: BTreeSet<_> = batch.iter().map(String::as_str).collect();
    for line in lines(raw) {
        let row: Target = serde_json::from_slice(line).map_err(|_| Error::Probe)?;
        if !ids.remove(row.id.as_str()) {
            return Err(Error::Ownership);
        }
        rows.push(row);
    }
    if !ids.is_empty() {
        return Err(Error::Ownership);
    }
    Ok(())
}

pub(super) struct Endpoint {
    pub network: String,
    pub proxy: String,
    pub ip: String,
}
pub(super) fn discover(probe: &mut impl Probe, formats: &Formats) -> Result<Endpoint> {
    let net = probe.read(&[
        "network",
        "inspect",
        "--format",
        &formats.network,
        "hack-dev",
    ])?;
    let network: Network = serde_json::from_slice(&net).map_err(|_| Error::Probe)?;
    if network.name != "hack-dev" || !id(&network.id) {
        return Err(Error::Ownership);
    }
    let ids = probe.containers(&[
        "--no-trunc",
        "--filter",
        &format!("label=com.docker.compose.project={PROXY_PROJECT}"),
        "--filter",
        "label=com.docker.compose.service=caddy",
    ])?;
    let [proxy] = ids.as_slice() else {
        return Err(Error::Ownership);
    };
    let raw = probe.read(&["container", "inspect", "--format", &formats.proxy, proxy])?;
    let row: Proxy = serde_json::from_slice(&raw).map_err(|_| Error::Probe)?;
    if row.id != *proxy
        || row.project != PROXY_PROJECT
        || row.service != "caddy"
        || !row.running
        || row.network != network.id
    {
        return Err(Error::Ownership);
    }
    Ok(Endpoint {
        network: network.id,
        proxy: row.id,
        ip: row.ip.to_string(),
    })
}
impl Routes<'_> {
    pub(super) fn ingress(&self, probe: &mut impl Probe, formats: &Formats) -> Result<()> {
        let endpoint = discover(probe, formats)?;
        if endpoint.network != self.network
            || endpoint.proxy != self.proxy
            || endpoint.ip != self.ip
        {
            return Err(Error::Ownership);
        }
        Ok(())
    }
    fn expected(&self, probe: &mut impl Probe, formats: &Formats) -> Result<Vec<Expected<'_>>> {
        if self.sites.is_empty() {
            return Ok(vec![]);
        }
        let selected = probe.containers(&[
            "--no-trunc",
            "--filter",
            &format!("label=com.docker.compose.project={}", self.project),
        ])?;
        let mut rows = Vec::new();
        for chunk in selected.chunks(64) {
            targets(
                chunk,
                &probe.read(&batch(&formats.target, chunk))?,
                &mut rows,
            )?;
        }
        let mut expected = Vec::new();
        for site in self.sites {
            let mut dials = Vec::new();
            for row in rows
                .iter()
                .filter(|r| r.service == site.service && r.oneoff == "False")
            {
                if row.project != self.project
                    || row.instance != self.project
                    || row.owner != self.owner
                    || !row.running
                    || !matches!(self.workloads,super::Workloads::Current(id) if row.generation==id)
                    || row.network != self.network
                {
                    return Err(Error::Ownership);
                }
                let ip: Ipv4Addr = row
                    .ip
                    .as_str()
                    .and_then(|v| v.parse().ok())
                    .ok_or(Error::Ownership)?;
                dials.push(format!("{ip}:{}", site.port));
            }
            if dials.is_empty() {
                return Err(Error::Ownership);
            }
            dials.sort();
            expected.push(Expected { site, dials });
        }
        Ok(expected)
    }
    fn dispatch(
        &self,
        probe: &mut impl Probe,
        expected: &[Expected],
        absent: &[String],
    ) -> Result<Option<BTreeSet<String>>> {
        let raw = probe.read(&[
            "exec",
            self.proxy,
            "curl",
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--proxy",
            "",
            "--noproxy",
            "*",
            "--proto",
            "=http",
            "--max-time",
            "10",
            "--max-redirs",
            "0",
            "--write-out",
            "\n%{http_code}",
            "--url",
            "http://127.0.0.1:2019/config/apps/http/servers",
        ])?;
        let servers: Value =
            serde_json::from_slice(raw.strip_suffix(b"\n200").ok_or(Error::Probe)?)
                .map_err(|_| Error::Probe)?;
        Ok(Projection::read(&servers).and_then(|p| p.verify(expected, absent)))
    }
    fn certificate(&self, probe: &mut impl Probe, origin: &str) -> Result<bool> {
        let url = Url::parse(origin).map_err(|_| Error::Ownership)?;
        let host = url.host_str().ok_or(Error::Ownership)?;
        let status = probe.capture(&[
            "exec",
            self.proxy,
            "curl",
            "--disable",
            "--silent",
            "--show-error",
            "--proxy",
            "",
            "--noproxy",
            "*",
            "--proto",
            "=https",
            "--head",
            "--output",
            "/dev/null",
            "--max-redirs",
            "0",
            "--connect-timeout",
            "2",
            "--max-time",
            "5",
            "--cacert",
            "/data/caddy/pki/authorities/local/root.crt",
            "--resolve",
            &format!("{host}:443:127.0.0.1"),
            "--write-out",
            "%{http_code}",
            "--url",
            &format!("{origin}/"),
        ])?;
        Ok(matches!(
            status.as_deref(),
            Some([b'1'..=b'5', b'0'..=b'9', b'0'..=b'9'])
        ))
    }

    // Confirm the same admission twice, recomputing current IPs both times.
    // A HEAD probe proves TLS only. Read the actual dispatch again afterwards.
    pub(super) fn active(&self, probe: &mut impl Probe, formats: &Formats) -> Result<bool> {
        let absent: Vec<_> = self
            .names
            .iter()
            .filter(|name| !self.sites.iter().any(|s| s.hostnames.contains(name)))
            .cloned()
            .collect();
        for _ in 0..2 {
            self.ingress(probe, formats)?;
            let expected = self.expected(probe, formats)?;
            let Some(automatic) = self.dispatch(probe, &expected, &absent)? else {
                return Ok(false);
            };
            if !automatic.is_empty() {
                for origin in &automatic {
                    if !self.certificate(probe, origin)? {
                        return Ok(false);
                    }
                }
                if !self
                    .dispatch(probe, &expected, &absent)?
                    .is_some_and(|again| again.is_subset(&automatic))
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
