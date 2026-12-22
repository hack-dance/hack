//! The proxy's advertised ports are insufficient to establish that its
//! containers joined the reserved network. Require complete inspect data.
use super::*;

pub(super) fn unknown() -> Value {
    json!({"ok":UNKNOWN,"readable":false,"issues":[]})
}

impl Client<'_> {
    pub(super) fn proxy(&self, rows: Option<&[Value]>, file: &str) -> Option<Value> {
        let ids = rows?
            .iter()
            .map(|row| {
                let id = row["ID"].as_str()?;
                (!id.is_empty()
                    && !id.starts_with('-')
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-')))
                .then_some(id)
            })
            .collect::<Option<Vec<_>>>()?;
        let containers = if ids.is_empty() {
            vec![]
        } else {
            let raw = self.read(self.stack.command().arg("inspect").args(&ids))?;
            let list: Vec<Value> = serde_json::from_slice(&raw).ok()?;
            if list.len() != ids.len() {
                return None;
            }
            list
        };
        let mut issues = vec![];
        for row in containers {
            let service = row
                .pointer("/Config/Labels/com.docker.compose.service")?
                .as_str()?;
            let ip = match service {
                "caddy" => "172.30.0.2",
                "coredns" => "172.30.0.53",
                _ => continue,
            };
            let state = &row["State"];
            let running = state["Running"].as_bool()?;
            let restarting = state["Restarting"].as_bool()?;
            let paused = state["Paused"].as_bool()?;
            let networks = row.pointer("/NetworkSettings/Networks")?.as_object()?;
            if !networks
                .values()
                .all(|entry| entry["IPAddress"].is_string())
            {
                return None;
            }
            if !running || restarting || paused {
                continue;
            }
            let name = value(&row, "Name");
            let name = name.strip_prefix('/').unwrap_or(name);
            let expected = file.contains(&format!("ipv4_address: {ip}")).then_some(ip);
            let actual = networks
                .get(INGRESS)
                .and_then(|n| n["IPAddress"].as_str())
                .filter(|s| !s.is_empty());
            let (problem, description) = if networks.is_empty() {
                (
                    "no_network",
                    "is running but attached to no network".to_owned(),
                )
            } else if !networks.contains_key(INGRESS) {
                (
                    "not_on_ingress",
                    format!("is running but not attached to {INGRESS}"),
                )
            } else if expected.is_some() && actual != expected {
                (
                    "wrong_address",
                    format!("holds {} on {INGRESS}", actual.unwrap_or("no address")),
                )
            } else {
                continue;
            };
            let suffix = expected
                .map(|ip| format!(" (expected {ip})"))
                .unwrap_or_default();
            issues.push(
                json!({"service":service,"name":name,"problem":problem,"expected_ip":expected,
                "actual_ip":actual,"message":format!("{name} {description}{suffix}")}),
            );
        }
        Some(json!({"ok":issues.is_empty(),"readable":true,"issues":issues}))
    }
}
