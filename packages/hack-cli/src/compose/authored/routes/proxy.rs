//! Interpret only the frontend and reverse-proxy fields needed for the
//! owned hostnames. Treat an earlier handler that might intercept a request
//! as a collision, including inside nested subroutes. Never log raw config.
use crate::saved::compose::routing::Site;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use url::Url;

pub(super) struct Expected<'a> {
    pub site: &'a Site,
    pub dials: Vec<String>,
}

pub(super) fn covers(pattern: &str, name: &str) -> bool {
    pattern == name || pattern == "*" || pattern.starts_with("*.") && name.ends_with(&pattern[1..])
}

fn strings(v: &Value) -> Option<Vec<&str>> {
    v.as_array()?
        .iter()
        .map(|s| s.as_str().filter(|s| !s.is_empty()))
        .collect()
}
fn only(row: &Map<String, Value>, allowed: &[&str]) -> bool {
    row.keys().all(|k| allowed.contains(&k.as_str()))
}

#[derive(Clone)]
struct Scope<'a> {
    hosts: BTreeSet<&'a str>,
    conditional: bool,
}
impl<'a> Scope<'a> {
    fn matches(&self, host: &str) -> bool {
        self.hosts.iter().any(|name| covers(name, host))
    }
    fn narrow(&self, matchers: Option<&'a Value>) -> Option<Self> {
        let Some(value) = matchers else {
            return Some(self.clone());
        };
        let rows = value.as_array()?;
        if rows.is_empty() {
            return Some(self.clone());
        }
        let mut conditional = self.conditional;
        let mut hosts = BTreeSet::new();
        for row in rows {
            let matcher = row.as_object()?;
            conditional |= !only(matcher, &["host"]);
            for host in matcher
                .get("host")
                .map_or_else(|| Some(vec!["*"]), strings)?
            {
                for &parent in &self.hosts {
                    if covers(parent, host) {
                        hosts.insert(host);
                    } else if covers(host, parent) {
                        hosts.insert(parent);
                    }
                }
            }
        }
        Some(Self { hosts, conditional })
    }
}
struct Proxy<'a> {
    dials: Vec<&'a str>,
    protocol: &'static str,
}
impl<'a> Proxy<'a> {
    fn parse(row: &'a Map<String, Value>) -> Option<Self> {
        if !only(row, &["handler", "upstreams", "transport"]) {
            return None;
        }
        let mut dials = BTreeSet::new();
        for upstream in row.get("upstreams")?.as_array()? {
            if upstream.as_object()?.len() != 1 || !dials.insert(upstream["dial"].as_str()?) {
                return None;
            }
        }
        if dials.is_empty() {
            return None;
        }
        let mut protocol = "http";
        if let Some(t) = row.get("transport") {
            if t["protocol"] != "http" || !only(t.as_object()?, &["protocol", "tls"]) {
                return None;
            }
            if let Some(tls) = t.get("tls") {
                if !tls.as_object()?.is_empty() {
                    return None;
                }
                protocol = "https";
            }
        }
        Some(Self {
            dials: dials.into_iter().collect(),
            protocol,
        })
    }
}

struct Activity<'a> {
    scope: Scope<'a>,
    proxy: Option<Proxy<'a>>,
}
#[derive(PartialEq)]
enum Tls {
    Automatic,
    Explicit,
    Off,
    Unknown,
}
impl Tls {
    fn read(server: &Value) -> Self {
        if let Some(policies) = server.get("tls_connection_policies") {
            return match policies.as_array().map(Vec::as_slice) {
                Some([]) => Self::Off,
                Some([one]) if one.as_object().is_some_and(Map::is_empty) => Self::Explicit,
                _ => Self::Unknown,
            };
        }
        match server.get("automatic_https") {
            None => Self::Automatic,
            Some(Value::Object(settings)) => match settings.get("disable") {
                None | Some(Value::Bool(false)) => Self::Automatic,
                Some(Value::Bool(true)) => Self::Off,
                _ => Self::Unknown,
            },
            _ => Self::Unknown,
        }
    }
}
struct Server<'a> {
    listen: Vec<&'a str>,
    tls: Tls,
    actions: Vec<Activity<'a>>,
}
impl<'a> Server<'a> {
    fn push(&mut self, scope: &Scope<'a>, proxy: Option<Proxy<'a>>) {
        self.actions.push(Activity {
            scope: scope.clone(),
            proxy,
        })
    }
    fn collect(
        &mut self,
        routes: &'a Value,
        parent: &Scope<'a>,
        hosts: &mut BTreeSet<&'a str>,
        depth: u8,
    ) -> Option<()> {
        if depth > 64 {
            return None;
        }
        for row in routes.as_array()? {
            let route = row.as_object()?;
            let scope = parent.narrow(route.get("match"))?;
            if !only(route, &["match", "handle", "terminal"]) {
                self.push(&scope, None);
            }
            if route.contains_key("match") {
                hosts.extend(&scope.hosts);
            }
            if let Some(handlers) = route.get("handle") {
                for handler in handlers.as_array()? {
                    let map = handler.as_object()?;
                    match handler["handler"].as_str() {
                        Some("reverse_proxy") => {
                            self.push(&scope, Proxy::parse(map));
                            hosts.extend(&scope.hosts);
                        }
                        Some("subroute") => {
                            if !only(map, &["handler", "routes"]) {
                                self.push(&scope, None);
                            }
                            self.collect(&handler["routes"], &scope, hosts, depth + 1)?;
                        }
                        _ => self.push(&scope, None),
                    }
                }
            }
            if row["terminal"] == true {
                self.push(&scope, None);
            }
        }
        Some(())
    }
    fn listens(&self, https: bool) -> bool {
        if self.tls != Tls::Automatic && self.tls != if https { Tls::Explicit } else { Tls::Off } {
            return false;
        }
        let addrs = if https {
            [":443", "0.0.0.0:443", "[::]:443"]
        } else {
            [":80", "0.0.0.0:80", "[::]:80"]
        };
        self.listen.iter().any(|addr| addrs.contains(addr))
    }
    fn routes(&self, host: &str, expected: &Expected<'_>) -> bool {
        let mut matched = self.actions.iter().filter(|a| a.scope.matches(host));
        let Some(Activity {
            scope,
            proxy: Some(proxy),
        }) = matched.next()
        else {
            return false;
        };
        !scope.conditional
            && scope.hosts.contains(host)
            && proxy.protocol == expected.site.protocol
            && proxy.dials == expected.dials
            && !matched.any(|a| a.proxy.is_some())
    }
}
pub(super) struct Projection<'a> {
    hosts: BTreeSet<&'a str>,
    servers: Vec<Server<'a>>,
}
impl<'a> Projection<'a> {
    pub(super) fn read(value: &'a Value) -> Option<Self> {
        let mut hosts = BTreeSet::new();
        let mut servers = Vec::new();
        let all = Scope {
            hosts: BTreeSet::from(["*"]),
            conditional: false,
        };
        for row in value.as_object()?.values() {
            let fields = row.as_object()?;
            let mut server = Server {
                listen: fields.get("listen").map_or_else(|| Some(vec![]), strings)?,
                tls: Tls::read(row),
                actions: vec![],
            };
            if let Some(routes) = fields.get("routes") {
                server.collect(routes, &all, &mut hosts, 0)?;
            }
            servers.push(server);
        }
        Some(Self { hosts, servers })
    }
    /// A match returns every origin still requiring a live certificate check.
    pub(super) fn verify(
        &self,
        expected: &[Expected<'_>],
        absent: &[String],
    ) -> Option<BTreeSet<String>> {
        if absent
            .iter()
            .any(|name| self.hosts.iter().any(|pattern| covers(pattern, name)))
        {
            return None;
        }
        let mut automatic = BTreeSet::new();
        for route in expected {
            route.site.valid()?;
            for origin in &route.site.origins {
                let url = Url::parse(origin).ok()?;
                let https = url.scheme() == "https";
                let mut candidates = self.servers.iter().filter(|s| s.listens(https));
                let server = candidates.next()?;
                if candidates.next().is_some() || !server.routes(url.host_str()?, route) {
                    return None;
                }
                if https && server.tls == Tls::Automatic {
                    automatic.insert(origin.clone());
                }
            }
        }
        Some(automatic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn site() -> Site {
        Site {
            service: "web".into(),
            protocol: "http".into(),
            port: 8080,
            origins: vec!["https://a.site.test".into(), "https://b.site.test".into()],
            hostnames: vec!["a.site.test".into(), "b.site.test".into()],
        }
    }
    fn sample() -> Value {
        json!({"https":{
            "listen":[":443"],
            "routes":[{"match":[{"host":site().hostnames}],"terminal":true,"handle":[
                {"handler":"subroute","routes":[{"handle":[
                    {"handler":"reverse_proxy","upstreams":[{"dial":"10.0.0.3:8080"},{"dial":"10.0.0.2:8080"}]}
                ]}]}
            ]}]
        }})
    }
    fn match_origins(value: &Value) -> Option<BTreeSet<String>> {
        Projection::read(value)?.verify(
            &[Expected {
                site: &site(),
                dials: vec!["10.0.0.2:8080".into(), "10.0.0.3:8080".into()],
            }],
            &[],
        )
    }
    #[test]
    fn exact_dispatch_requires_one_listener_and_one_unconditional_proxy() {
        let mut value = sample();
        assert_eq!(
            match_origins(&value),
            Some(site().origins.into_iter().collect())
        );
        value["https"]["tls_connection_policies"] = json!([{}]);
        assert_eq!(match_origins(&value), Some(BTreeSet::new()));
        for (pointer, replacement) in [
            ("/https/listen", json!(["127.0.0.1:443"])),
            ("/https/tls_connection_policies", json!([])),
            ("/https/tls_connection_policies", json!([{"match":{}}])),
            ("/https/routes/0/match", json!([{"host":["*.site.test"]}])),
            (
                "/https/routes/0/match",
                json!([{"host":site().hostnames,"path":["/api"]}]),
            ),
            (
                "/https/routes/0/handle/0/routes/0/handle/0/upstreams/0/dial",
                json!("10.0.0.1:8080"),
            ),
            (
                "/https/routes/0/handle/0/routes/0/handle/0/upstreams/0/dial",
                json!("10.0.0.2:8080"),
            ),
        ] {
            let mut wrong = value.clone();
            *wrong.pointer_mut(pointer).unwrap() = replacement;
            assert!(match_origins(&wrong).is_none(), "{pointer}");
        }
        let mut wrong = value.clone();
        wrong["second"] = wrong["https"].clone();
        assert!(match_origins(&wrong).is_none());
        let mut wrong = value.clone();
        wrong["https"]["routes"][0]["handle"][0]["routes"][0]["handle"][0]["transport"] =
            json!({"protocol":"http","tls":{}});
        assert!(match_origins(&wrong).is_none());
        let mut wrong = value.clone();
        let same = wrong["https"]["routes"][0].clone();
        wrong["https"]["routes"].as_array_mut().unwrap().push(same);
        assert!(match_origins(&wrong).is_none());
        value["https"]["routes"].as_array_mut().unwrap().insert(
            0,
            json!({"match":[{"host":["*.site.test"]}],"handle":[{"handler":"static_response"}]}),
        );
        assert!(match_origins(&value).is_none());
        value["https"]["routes"][0]["match"][0]["host"] = json!(["unrelated.test"]);
        assert!(match_origins(&value).is_some());
    }
    #[test]
    fn refuse_malformed_projection_and_remaining_wildcard_matches() {
        assert!(Projection::read(&json!({"a":{"routes":false}})).is_none());
        let v = json!({"a":{"routes":[{"match":[{"host":["*.site.test"]}]}]}});
        let p = Projection::read(&v).unwrap();
        assert!(p.verify(&[], &site().hostnames).is_none());
        assert!(p.verify(&[], &["outside.test".into()]).is_some());
    }
}
