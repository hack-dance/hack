//! Foreign Caddy advertisements on this engine can collide even when the
//! advertising container belongs to a different Compose project.
use super::{Error, Formats, Probe, Result, Routes, batch, lines, proxy};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    project: Value,
    instance: Value,
    owner: Value,
    generation: Value,
    sites: Vec<Option<String>>,
}

fn collides(site: &str, names: &[String]) -> Option<bool> {
    if names.is_empty() {
        return Some(false);
    }
    if site.starts_with(':') {
        return Some(true);
    }
    let url = if site.contains("://") {
        Url::parse(site)
    } else {
        Url::parse(&format!("https://{site}"))
    }
    .ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    Some(names.iter().any(|name| proxy::covers(host, name)))
}

impl Row {
    fn allowed(mut self, routes: &Routes) -> Option<()> {
        for field in [&self.project, &self.instance, &self.owner, &self.generation] {
            if !field.is_null() && !field.is_string() {
                return None;
            }
        }
        if self.sites.pop()?.is_some() {
            return None;
        }
        let ours = self.project == routes.project
            && self.instance == routes.project
            && self.owner == routes.owner;
        if ours && matches!(routes.workloads, super::Workloads::Absent) {
            return None;
        }
        for label in self.sites {
            let label = label?;
            if ours {
                if !matches!(routes.workloads, super::Workloads::Before)
                    && !matches!(routes.workloads,super::Workloads::Current(id) if self.generation==id)
                {
                    return None;
                }
            } else {
                for site in label
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|s| !s.is_empty())
                {
                    if collides(site, routes.names)? {
                        return None;
                    }
                }
            }
        }
        Some(())
    }
}

fn inspect(raw: &[u8], ids: &[String], routes: &Routes) -> Option<()> {
    let mut outstanding: BTreeSet<_> = ids.iter().map(String::as_str).collect();
    for line in lines(raw) {
        let row: Row = serde_json::from_slice(line).ok()?;
        if !outstanding.remove(row.id.as_str()) {
            return None;
        }
        row.allowed(routes)?;
    }
    outstanding.is_empty().then_some(())
}

impl Routes<'_> {
    pub(super) fn inventory(&self, probe: &mut impl Probe, formats: &Formats) -> Result<()> {
        for _ in 0..2 {
            let mut selected = probe.containers(&["--all", "--no-trunc"])?;
            'pass: for attempt in 1..=8 {
                for ids in selected.chunks(64) {
                    let Some(raw) = probe.capture(&batch(&formats.inventory, ids))? else {
                        let current = probe.containers(&["--all", "--no-trunc"])?;
                        if attempt == 8 || ids.iter().all(|id| current.binary_search(id).is_ok()) {
                            return Err(Error::Probe);
                        }
                        selected = current;
                        continue 'pass;
                    };
                    inspect(&raw, ids, self).ok_or(Error::Ownership)?;
                }
                break;
            }
        }
        Ok(())
    }
}
