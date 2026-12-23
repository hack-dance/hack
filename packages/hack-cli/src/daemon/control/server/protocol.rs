use crate::projects::snapshot::Query;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read},
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

pub(super) enum Request {
    Status,
    Metrics,
    Projects(Query, Option<Wait>),
    Ps {
        compose: String,
        project: String,
        branch: Option<String>,
    },
}

#[derive(Debug)]
pub(super) struct Wait {
    pub token: String,
    pub until: Instant,
}

type Invalid = (u16, &'static str);

fn parse(route: &str) -> Result<Request, Invalid> {
    let (path, query) = route.split_once('?').unwrap_or((route, ""));
    let args = url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>();
    let param = |key: &str| args.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_ref());
    let text = |key: &str| {
        param(key)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let flag = |key: &str| {
        param(key).is_some_and(|s| {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            )
        })
    };
    match path {
        "/v1/status" => Ok(Request::Status),
        "/v1/metrics" => Ok(Request::Metrics),
        "/v1/projects" => {
            let query = Query {
                filter: text("filter"),
                global: flag("include_global"),
                all: flag("include_unregistered"),
                summary: flag("summary"),
                meta: flag("include_meta"),
                profile: flag("profile"),
            };
            if query.summary && query.meta {
                return Err((400, "summary_incompatible_with_meta"));
            }
            let wait = match (param("wait"), param("wait_timeout_ms")) {
                (None, None) => None,
                (None, Some(_)) => return Err((400, "wait_timeout_requires_wait")),
                (Some(token), timeout) => {
                    if token.len() != 32
                        || !token
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    {
                        return Err((400, "invalid_wait"));
                    }
                    let timeout = timeout.unwrap_or("25000");
                    let ms = timeout
                        .parse::<u64>()
                        .ok()
                        .filter(|ms| {
                            (1000..=55000).contains(ms)
                                && timeout.bytes().all(|b| b.is_ascii_digit())
                        })
                        .ok_or((400, "invalid_wait_timeout_ms"))?;
                    Some(Wait {
                        token: token.into(),
                        until: Instant::now() + Duration::from_millis(ms),
                    })
                }
            };
            Ok(Request::Projects(query, wait))
        }
        "/v1/ps" => {
            let compose = text("compose_project").ok_or((400, "missing_compose_project"))?;
            let project = text("project").unwrap_or_else(|| compose.clone());
            Ok(Request::Ps {
                compose,
                project,
                branch: text("branch"),
            })
        }
        _ => Err((404, "not_found")),
    }
}

fn invalid() -> Invalid {
    (400, "invalid_request")
}

pub(super) fn read(stream: &mut UnixStream) -> Result<Request, Invalid> {
    // This endpoint serves one read request per connection. Neither bodies
    // nor HTTP framing controlled by the peer enter the inventory worker.
    let until = Instant::now() + Duration::from_millis(750);
    let mut header = [0; 16384];
    let mut used = 0;
    loop {
        let remaining = until
            .checked_duration_since(Instant::now())
            .ok_or_else(invalid)?;
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|_| invalid())?;
        let count = match stream.read(&mut header[used..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Ok(n) if n > 0 => n,
            _ => return Err(invalid()),
        };
        used += count;
        if header[..used].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let raw = std::str::from_utf8(&header[..used]).map_err(|_| invalid())?;
    let mut lines = raw
        .strip_suffix("\r\n\r\n")
        .ok_or_else(invalid)?
        .split("\r\n");
    let mut parts = lines.next().ok_or_else(invalid)?.split(' ');
    if parts.next() != Some("GET") {
        return Err((405, "method_not_allowed"));
    }
    let route = parts.next().ok_or_else(invalid)?;
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0"))
        || parts.next().is_some()
        || !route.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(invalid());
    }
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        if name.trim() != name
            || name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("content-length") && value.trim() != "0"
        {
            return Err(invalid());
        }
    }
    parse(route)
}

fn stable(text: &str) -> String {
    let mut result = text.split_whitespace().next().unwrap_or("").to_owned();
    let mut rest = text;
    while let Some((_, tail)) = rest.split_once('(')
        && let Some((info, next)) = tail.split_once(')')
    {
        result.push_str(" (");
        result.push_str(info);
        result.push(')');
        rest = next;
    }
    result
}

fn normalize(doc: &mut Value) {
    match doc {
        Value::Array(array) => array.iter_mut().for_each(normalize),
        Value::Object(map) => {
            if map.contains_key("state")
                && map.contains_key("id")
                && let Some(Value::String(text)) = map.get_mut("status")
            {
                *text = stable(text)
            }
            map.values_mut().for_each(normalize);
        }
        _ => (),
    }
}

pub(super) fn token(doc: &Value) -> Option<String> {
    let mut view = doc.clone();
    let map = view.as_object_mut()?;
    for k in [
        "generated_at",
        "profiling",
        "state_token",
        "runtime_checked_at",
        "runtime_last_ok_at",
    ] {
        map.remove(k);
    }
    normalize(&mut view);
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&view).ok()?);
    Some(format!(
        "{:x}",
        hack_runtime_core::Hex(&hash.finalize()[..16])
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn reject_invalid_waits_and_conflicting_views_before_refresh() {
        let id = "bf06df2b59ad02337ca268c3681ec774";
        for (args, error) in [
            (
                "summary=true&include_meta=1",
                "summary_incompatible_with_meta",
            ),
            ("wait_timeout_ms=2222", "wait_timeout_requires_wait"),
            ("wait=not-a-token", "invalid_wait"),
            (
                &format!("wait={id}&wait_timeout_ms=55001"),
                "invalid_wait_timeout_ms",
            ),
            (
                &format!("wait={id}&wait_timeout_ms=999"),
                "invalid_wait_timeout_ms",
            ),
        ] {
            assert_eq!(
                parse(&format!("/v1/projects?{args}")).err(),
                Some((400, error))
            );
        }
        assert!(matches!(
            parse(&format!("/v1/projects?wait={id}&wait_timeout_ms=1000")),
            Ok(Request::Projects(_, Some(_)))
        ));
        assert_eq!(
            parse("/v1/ps").err(),
            Some((400, "missing_compose_project"))
        );
        assert_eq!(parse("/v1/unsupported").err(), Some((404, "not_found")));
    }
    #[test]
    fn wait_token_tracks_health_and_ignores_clocks_and_container_age() {
        let mut doc = json!({"generated_at":"then","projects":[{"containers":[{"id":"a","state":"running","status":"Up 2 seconds (healthy)"}]}]});
        let first = token(&doc).unwrap();
        doc["generated_at"] = json!("now");
        doc["profiling"] = json!({"time":11});
        doc["projects"][0]["containers"][0]["status"] = json!("Up 3 minutes (healthy)");
        assert_eq!(token(&doc).unwrap(), first);
        doc["projects"][0]["containers"][0]["status"] = json!("Up 4 minutes (unhealthy)");
        assert_ne!(token(&doc).unwrap(), first);
    }
}
