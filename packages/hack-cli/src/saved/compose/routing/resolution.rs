//! Only select canonical HTTP(S) origins present in the immutable site list.
//! Alias and preference fields alone never authorize an address.
use super::{Site, hostname, valid};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

type Aliases = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    service: String,
    protocol: String,
    port: u16,
    origin: String,
    aliases: Aliases,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resolution {
    domain: String,
    domain_origin: String,
    project_origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_origin_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overridden_dev_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    derived_oauth_alias: Option<String>,
    aliases: Aliases,
    oauth_alias: Option<String>,
    open_preference: String,
    open_preference_origin: String,
    open_origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    routes: BTreeMap<String, Route>,
}

pub(crate) enum OpenError {
    Preference,
    Alias,
    Unsupported,
}

fn domain(s: &str) -> bool {
    let last = s.rsplit('.').next().unwrap_or_default();
    (s == "hack" || s.contains('.'))
        && hostname(s)
        && !last.bytes().all(|b| b.is_ascii_digit())
        && !last
            .strip_prefix("0x")
            .is_some_and(|suffix| suffix.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn origin(raw: &str) -> bool {
    raw.len() <= 2048
        && Url::parse(raw).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.origin().ascii_serialization() == raw
                && url
                    .host_str()
                    .is_some_and(|s| s.starts_with('[') || hostname(s))
        })
}

fn aliases(map: &Aliases) -> bool {
    map.iter().all(|(name, value)| valid(name) && origin(value))
}

impl Resolution {
    pub(super) fn parse(value: Value, sites: &[Site]) -> Option<Self> {
        let parsed: Self = serde_json::from_value(value.clone()).ok()?;
        // Preserve the difference between missing legacy optional fields and
        // explicitly invalid nulls. oauth_alias, in contrast, must be present.
        if serde_json::to_value(&parsed).ok()? != value
            || !parsed.valid()
            || sites.len() != parsed.routes.len()
        {
            return None;
        }
        for ((name, route), site) in parsed.routes.iter().zip(sites) {
            let mut origins = vec![&route.origin];
            origins.extend(route.aliases.values());
            origins.sort_unstable();
            if !valid(name)
                || !origin(&route.origin)
                || !aliases(&route.aliases)
                || route.service != site.service
                || route.port != site.port
                || route.protocol != site.protocol
                || !origins.into_iter().eq(&site.origins)
            {
                return None;
            }
        }
        parsed.declared(&parsed.open_origin).then_some(parsed)
    }

    fn valid(&self) -> bool {
        let defaults: BTreeSet<_> = std::iter::once(&self.project_origin)
            .chain(self.aliases.values())
            .collect();
        domain(&self.domain)
            && matches!(
                self.domain_origin.as_str(),
                "default" | "global" | "project" | "primary_local" | "checkout_local" | "explicit"
            )
            && origin(&self.project_origin)
            && self
                .project_origin_source
                .as_deref()
                .is_none_or(|s| matches!(s, "route_origin" | "dev_host" | "generated"))
            && self.overridden_dev_host.as_deref().is_none_or(domain)
            && self.derived_oauth_alias.as_deref().is_none_or(origin)
            && matches!(self.open_preference.as_str(), "auto" | "alias" | "dev")
            && matches!(
                self.open_preference_origin.as_str(),
                "default" | "project" | "primary_local" | "checkout_local"
            )
            && self.branch.as_deref().is_none_or(super::label)
            && defaults.len() == self.aliases.len() + 1
            && aliases(&self.aliases)
            && self
                .oauth_alias
                .as_ref()
                .is_none_or(|key| self.aliases.contains_key(key))
    }

    fn declared(&self, url: &str) -> bool {
        self.routes
            .values()
            .any(|route| route.origin == url || route.aliases.values().any(|alias| alias == url))
    }

    pub(crate) fn select(&self, target: &str, prefer: Option<&str>) -> Result<&str, OpenError> {
        if !matches!(prefer, None | Some("auto" | "dev" | "alias")) {
            return Err(OpenError::Preference);
        }
        let route = self.routes.get(target);
        let (base, aliases) = match route {
            Some(route) => (&route.origin, &route.aliases),
            None if matches!(target, "" | "www") => (&self.project_origin, &self.aliases),
            None => return Err(OpenError::Unsupported),
        };
        let alias = match &self.oauth_alias {
            Some(name) => aliases.get(name),
            None if self.derived_oauth_alias.as_ref() == Some(&self.project_origin) => Some(base),
            None => None,
        };
        let url = match prefer {
            Some("dev") => base,
            Some("alias") => alias.ok_or(OpenError::Alias)?,
            Some("auto") => alias.unwrap_or(base),
            _ if route.is_none() => &self.open_origin,
            _ if self.open_preference == "dev" => base,
            _ => alias.unwrap_or(base),
        };
        self.declared(url)
            .then_some(url.as_str())
            .ok_or(OpenError::Unsupported)
    }
}
