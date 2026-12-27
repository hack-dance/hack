//! A bounded subset of public Caddy labels, not runtime routing authorization.
use super::super::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn recognized(key: &str) -> bool {
    matches!(key, "caddy" | "caddy.reverse_proxy" | "caddy.tls")
}

/// Keys of an inert declaration: hostnames and internal TLS, with no upstream.
pub(crate) fn recognized_inert(key: &str) -> bool {
    matches!(key, "caddy" | "caddy.tls")
}

/// A reviewed Caddy label declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Declaration {
    /// Hostnames proxied to one service port.
    Route(RoutingPlan),
    /// Exactly `caddy` hostnames plus `caddy.tls: internal` and no
    /// `caddy.reverse_proxy`. The Compose router serves such a site without
    /// proxying anything to the service, so it carries no traffic to it.
    Inert,
}

fn refused() -> CandidateError {
    problem(
        "invalid_routing_labels",
        "Routing requires only caddy hostnames, caddy.reverse_proxy with one upstream port, and caddy.tls=internal; declarations must be complete, unique and bounded; values omitted.",
    )
}

pub(in crate::project) fn declares_dev_host(environment: Option<&Value>) -> bool {
    match environment {
        None | Some(Value::Null) => false,
        Some(Value::Object(map)) => map.contains_key("HACK_DEV_HOST"),
        Some(Value::Array(list)) => list.iter().any(|v| {
            v.as_str()
                .is_none_or(|s| s.split('=').next() == Some("HACK_DEV_HOST"))
        }),
        _ => true,
    }
}

/// Match Hack's qualified runtime host to a public label. Save only a
/// suffix from that label, never a value supplied by the environment.
pub(super) fn project_host(route: &RoutingPlan, environment: Option<&Value>) -> Option<String> {
    let dev = match environment? {
        Value::Object(map) => map.get("HACK_DEV_HOST")?.as_str()?,
        Value::Array(list) => {
            let mut values = list
                .iter()
                .filter_map(|v| v.as_str()?.strip_prefix("HACK_DEV_HOST="));
            let value = values.next()?;
            if values.next().is_some() {
                return None;
            }
            value
        }
        _ => return None,
    };
    let dev = crate::provider::publication::normalize_hostname(dev).ok()?;
    route
        .hostnames
        .iter()
        .find_map(|host| super::super::localhost::project_site(host, Some(&dev)))
        .map(str::to_owned)
}

/// Reads only routing labels and leaves unrelated declarations untouched. Indexed
/// Caddy sites/directives are deliberately outside this subset. No filesystem,
/// environment interpolation, Caddy configuration or network effects occur here.
/// An inert declaration yields no route here; see [`declaration`].
pub(crate) fn parse(value: Option<&Value>) -> Result<Option<RoutingPlan>, CandidateError> {
    Ok(match declaration(value)? {
        Some(Declaration::Route(route)) => Some(route),
        Some(Declaration::Inert) | None => None,
    })
}

/// Like [`parse`], but distinguishes an inert hostname declaration from no
/// declaration. Every other partial, extra or indexed form is still refused.
pub(crate) fn declaration(value: Option<&Value>) -> Result<Option<Declaration>, CandidateError> {
    let mut routing = BTreeMap::new();
    let mut take = |key: &str, value: &Value| -> Result<(), CandidateError> {
        if !key.starts_with("caddy") {
            return Ok(());
        }
        if !recognized(key) {
            return Err(refused());
        }
        let text = value.as_str().ok_or_else(refused)?;
        if text.len() > 8192 || text.chars().any(char::is_control) {
            return Err(refused());
        }
        if routing.insert(key.to_owned(), text.to_owned()).is_some() {
            return Err(refused());
        }
        Ok(())
    };
    match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(labels)) => {
            for (key, value) in labels {
                take(key, value)?;
            }
        }
        Some(Value::Array(labels)) => {
            for label in labels {
                let label = label.as_str().ok_or_else(refused)?;
                let (key, value) = label.split_once('=').unwrap_or((label, ""));
                take(key, &Value::String(value.to_owned()))?;
            }
        }
        _ => return Err(refused()),
    }
    if routing.is_empty() {
        return Ok(None);
    }
    let inert = !routing.contains_key("caddy.reverse_proxy");
    if routing.len() != if inert { 2 } else { 3 }
        || routing.get("caddy.tls").map(String::as_str) != Some("internal")
    {
        return Err(refused());
    }
    let mut hosts = BTreeSet::new();
    for host in routing.get("caddy").ok_or_else(refused)?.split(',') {
        let host =
            crate::provider::publication::normalize_hostname(host.trim()).map_err(|_| refused())?;
        if (!inert && host == "localhost") || !hosts.insert(host) || hosts.len() > 8 {
            return Err(refused());
        }
    }
    if inert {
        return Ok(Some(Declaration::Inert));
    }
    let port = routing
        .get("caddy.reverse_proxy")
        .and_then(|value| value.strip_prefix("{{upstreams "))
        .and_then(|value| value.strip_suffix("}}"))
        .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or_else(refused)?;
    Ok(Some(Declaration::Route(RoutingPlan {
        project_host: None,
        hostnames: hosts.into_iter().collect(),
        port,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn labels(hosts: &str, port: &str) -> Value {
        json!({"caddy":hosts,"caddy.reverse_proxy":format!("{{{{upstreams {port}}}}}"),"caddy.tls":"internal"})
    }

    #[test]
    fn qualified_host_must_be_bound_to_a_public_site() {
        let route = parse(Some(&labels("web.shop.hack.local, shop.hack.gy", "3000")))
            .unwrap()
            .unwrap();
        for dev in ["shop.hack.local", "web.shop.hack.local"] {
            for env in [
                json!({"HACK_DEV_HOST":dev}),
                json!([format!("HACK_DEV_HOST={dev}")]),
            ] {
                assert_eq!(project_host(&route, Some(&env)).as_deref(), Some(dev));
            }
        }
        for env in [
            json!({}),
            json!({"HACK_DEV_HOST":"shop.hack.gy"}),
            json!({"HACK_DEV_HOST":"other.hack.local"}),
            json!([
                "HACK_DEV_HOST=shop.hack.local",
                "HACK_DEV_HOST=web.shop.hack.local"
            ]),
        ] {
            assert_eq!(project_host(&route, Some(&env)), None);
        }
    }

    #[test]
    fn normalizes_search_pair_and_supported_ports() {
        for port in [1, 6980, 65535] {
            let value = labels(
                "Search.Example-App.Hack., search.example-app.localhost",
                &port.to_string(),
            );
            let route = parse(Some(&value)).unwrap().unwrap();
            assert_eq!(route.port, port);
            assert_eq!(
                route.hostnames,
                ["search.example-app.hack", "search.example-app.localhost"]
            );
        }
    }

    #[test]
    fn accepts_multi_subdomain_route_shapes() {
        for (prefix, port) in [
            ("sessions.", 3333),
            ("chat.", 3001),
            ("", 3000),
            ("chat-2.", 9001),
            ("sync.", 9002),
            ("worker.", 9007),
            ("core.", 6969),
            ("search.", 6980),
            ("ws.", 6970),
        ] {
            let hosts = format!("{prefix}example-app.hack, {prefix}example-app.hack.gy");
            let route = parse(Some(&labels(&hosts, &port.to_string())))
                .unwrap()
                .unwrap();
            assert_eq!(route.port, port);
            assert_eq!(route.hostnames.len(), 2);
        }
    }

    #[test]
    fn unrelated_labels_are_untouched_and_list_mapping_matches() {
        let unrelated = json!({"other":null,"hack.dependencies.bootstrap":"true"});
        assert_eq!(parse(Some(&unrelated)).unwrap(), None);
        assert_eq!(parse(None).unwrap(), None);
        let list = json!([
            "other=value=with=equals",
            "caddy=search.example",
            "caddy.reverse_proxy={{upstreams 6980}}",
            "caddy.tls=internal"
        ]);
        assert_eq!(
            parse(Some(&list)).unwrap(),
            parse(Some(&labels("search.example", "6980"))).unwrap()
        );
        assert_eq!(unrelated["other"], Value::Null);
    }

    #[test]
    fn refuses_partial_extra_indexed_and_duplicate_labels() {
        for key in ["caddy", "caddy.tls"] {
            let mut value = labels("search.example", "6980");
            value.as_object_mut().unwrap().remove(key);
            assert!(parse(Some(&value)).is_err());
        }
        for value in [
            json!({"caddy.reverse_proxy":"{{upstreams 6980}}"}),
            json!({"caddy.tls":"internal"}),
            json!({"caddy":"search.example"}),
            json!({"caddy":"search.example","caddy.tls":"external"}),
            json!({"caddy":"search.example","caddy.tls":"internal","caddy.header":"x"}),
        ] {
            assert!(declaration(Some(&value)).is_err(), "{value}");
        }
        for key in [
            "caddy.header",
            "caddy.0",
            "caddy_0",
            "caddy.reverse_proxy.0",
        ] {
            let mut value = labels("search.example", "6980");
            value[key] = json!("canary");
            let error = parse(Some(&value)).unwrap_err();
            assert!(!error.message.contains("canary"));
        }
        assert!(
            parse(Some(&json!([
                "caddy=x.example",
                "caddy=x.example",
                "caddy.tls=internal",
                "caddy.reverse_proxy={{upstreams 1}}"
            ])))
            .is_err()
        );
    }

    #[test]
    fn hostnames_with_internal_tls_and_no_upstream_are_inert() {
        let mut value = labels("Web.Example., web.example.localhost", "6980");
        value.as_object_mut().unwrap().remove("caddy.reverse_proxy");
        assert_eq!(declaration(Some(&value)).unwrap(), Some(Declaration::Inert));
        assert_eq!(parse(Some(&value)).unwrap(), None);
        let list = json!(["caddy=web.example", "caddy.tls=internal", "other=value"]);
        assert_eq!(declaration(Some(&list)).unwrap(), Some(Declaration::Inert));
        for hosts in [
            "",
            "*.example",
            "${HOST}",
            "x.example,X.EXAMPLE.",
            "127.0.0.1",
        ] {
            let value = json!({"caddy":hosts,"caddy.tls":"internal"});
            assert!(declaration(Some(&value)).is_err(), "{hosts}");
        }
        let hosts = (0..9).map(|i| format!("h{i}.example")).collect::<Vec<_>>();
        assert!(
            declaration(Some(
                &json!({"caddy":hosts.join(","),"caddy.tls":"internal"})
            ))
            .is_err()
        );
        assert!(matches!(
            declaration(Some(&labels("web.example", "6980"))).unwrap(),
            Some(Declaration::Route(_))
        ));
    }

    #[test]
    fn refuses_port_commands_interpolation_and_unsafe_hosts() {
        for port in ["0", "65536", "-1", "1 2", "${PORT}", "1}}; evil {{", ""] {
            assert!(parse(Some(&labels("search.example", port))).is_err());
        }
        for hosts in [
            "",
            "x.example,",
            "LOCALHOST.",
            "x.example,X.EXAMPLE.",
            "*.example",
            "https://x.example",
            "${HOST}",
            "x.example\nother",
            "127.0.0.1",
        ] {
            assert!(parse(Some(&labels(hosts, "6980"))).is_err());
        }
    }

    #[test]
    fn enforces_host_count_and_value_bounds() {
        let hosts = (0..8).map(|i| format!("h{i}.example")).collect::<Vec<_>>();
        assert!(parse(Some(&labels(&hosts.join(","), "6980"))).is_ok());
        assert!(parse(Some(&labels(&(hosts.join(",") + ",extra.example"), "6980"))).is_err());
        assert!(parse(Some(&labels(&"x".repeat(8193), "6980"))).is_err());
        assert!(parse(Some(&json!({"caddy":true}))).is_err());
    }
}
