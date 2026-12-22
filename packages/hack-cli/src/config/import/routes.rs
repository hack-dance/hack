//! A preview may describe the single-service checkout convention only.
//! Neither isolation nor an authored probe is implied by a route.
use super::*;

fn label(v: &str) -> bool {
    (1..=63).contains(&v.len())
        && !v.starts_with('-')
        && !v.ends_with('-')
        && v.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn host(s: &str) -> bool {
    s.len() <= 253
        && s.contains('.')
        && s.split('.').all(label)
        && s.rsplit('.').next().is_some_and(|last| {
            !last.bytes().all(|b| b.is_ascii_digit())
                && !last
                    .strip_prefix("0x")
                    .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
}
fn hosts(cfg: &Value) -> Option<BTreeSet<String>> {
    let dev = cfg["dev_host"].as_str().filter(|s| host(s))?;
    let mut result = BTreeSet::from([dev.to_owned()]);
    if let Some(oauth) = cfg.get("oauth") {
        if !only(oauth, &["enabled", "tld"])
            || oauth.get("enabled").is_some_and(|v| !v.is_boolean())
            || oauth
                .get("tld")
                .is_some_and(|v| !v.as_str().is_some_and(label))
        {
            return None;
        }
        if oauth["enabled"] == true {
            let tld = oauth["tld"].as_str().unwrap_or("gy");
            let base = dev
                .strip_suffix(".hack.local")
                .or_else(|| dev.strip_suffix(".hack"));
            if let Some(base) = base {
                let alias = format!("{base}.hack.{tld}");
                if !host(&alias) {
                    return None;
                }
                result.insert(alias);
            }
        }
    }
    Some(result)
}
fn port(raw: &Value, cfg: &Value) -> Option<u16> {
    let mut labels = BTreeMap::new();
    if let Some(list) = raw.as_array() {
        for v in list {
            let (key, val) = v.as_str()?.split_once('=')?;
            if labels.insert(key, val).is_some() {
                return None;
            }
        }
    } else {
        for (k, v) in raw.as_object()? {
            labels.insert(k.as_str(), v.as_str()?);
        }
    }
    if labels.keys().any(|&k| {
        !matches!(
            k,
            "caddy" | "caddy.reverse_proxy" | "caddy.tls" | "caddy_ingress_network"
        )
    }) || labels.get("caddy.tls") != Some(&"internal")
        || labels
            .get("caddy_ingress_network")
            .is_some_and(|k| *k != "hack-dev")
    {
        return None;
    }
    let mut expected = hosts(cfg)?;
    for site in labels.get("caddy")?.split(',') {
        if !expected.remove(settings::trim(site)) {
            return None;
        }
    }
    if !expected.is_empty() {
        return None;
    }
    let upstream = labels
        .get("caddy.reverse_proxy")?
        .strip_prefix("{{upstreams ")?
        .strip_suffix("}}")?;
    let digits = upstream.strip_prefix("http ").unwrap_or(upstream);
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}
fn probe(v: &Value) -> bool {
    let p = &v["x-hack-http"];
    only(v, &["x-hack-http"])
        && p.get("start_interval_ms").is_none()
        && crate::native::preflight::probe(p)
}
struct Checkout<'a> {
    id: &'a str,
    probe: bool,
    isolated: bool,
    port: u16,
    prefer: &'a str,
}
fn inspect<'a>(cfg: &'a Value, doc: &'a Value) -> Option<Checkout<'a>> {
    if !cfg["name"].is_string()
        || cfg["name"] != doc["name"]
        || !only(&doc["networks"], &["hack-dev"])
    {
        return None;
    }
    let net = &doc["networks"]["hack-dev"];
    if !only(net, &["external", "x-hack-isolated"])
        || net["external"] != true
        || net.get("x-hack-isolated").is_some_and(|v| v != true)
    {
        return None;
    }
    let services = doc["services"].as_object()?;
    let (id, svc) = services.iter().next()?;
    if services.len() != 1
        || !label(id)
        || svc["working_dir"] != "/app"
        || svc["volumes"] != json!(["..:/app"])
        || !(svc["networks"] == json!(["default", "hack-dev"])
            || svc["networks"] == json!(["hack-dev", "default"]))
        || [
            "build",
            "profiles",
            "depends_on",
            "ports",
            "deploy",
            "configs",
            "secrets",
        ]
        .iter()
        .any(|k| svc.get(*k).is_some())
    {
        return None;
    }
    if svc.get("healthcheck").is_some_and(|v| !probe(v)) {
        return None;
    }
    if cfg.get("open").is_some_and(|o| !only(o, &["prefer"])) {
        return None;
    }
    let prefer = match cfg["open"].get("prefer") {
        None => "auto",
        Some(v) => v.as_str()?,
    };
    if !(matches!(prefer, "dev" | "auto") || prefer == "alias" && hosts(cfg)?.len() > 1) {
        return None;
    }
    Some(Checkout {
        id,
        probe: svc.get("healthcheck").is_some(),
        isolated: net.get("x-hack-isolated").is_some(),
        port: port(&svc["labels"], cfg)?,
        prefer,
    })
}
pub(super) fn checkout(cfg: &Value, doc: &Value, out: &mut Value, fields: &mut Fields) -> bool {
    let Some(Checkout {
        id,
        probe,
        isolated,
        port,
        prefer,
    }) = inspect(cfg, doc)
    else {
        return false;
    };
    let Some(service) = out["services"].get_mut(id) else {
        return false;
    };
    if service.get("mounts").is_some() {
        return false;
    }
    service["mounts"] = json!([{"source":".","target":"/app","access":"read-write"}]);
    out["routes"] = json!({"http":{(id):{"service":id,"port":port,"hostname":"project"}}});
    out["open"] = json!({"prefer":prefer});
    let source = pointer("/services", id);
    let route = pointer("/routes/http", id);
    fields.mark(
        COMPOSE,
        &pointer(&source, "volumes"),
        &pointer(&source, "mounts"),
        "compose_checkout_bind",
        true,
    );
    if probe {
        fields.reject(
            COMPOSE,
            &pointer(&source, "healthcheck"),
            "http_probe_contract_unsupported",
            true,
        );
    }
    for key in ["/dev_host", "/oauth", "/open"] {
        fields.mark(CONFIG, key, key, "compose_checkout_route", true);
    }
    fields.mark(
        COMPOSE,
        &pointer(&source, "labels"),
        &route,
        "compose_checkout_route",
        true,
    );
    for path in ["/networks".to_owned(), pointer(&source, "networks")] {
        if isolated {
            fields.reject(COMPOSE, &path, "isolated_ingress_unsupported", true);
        } else {
            fields.mark(COMPOSE, &path, &route, "compose_route_ingress", true);
        }
    }
    true
}
