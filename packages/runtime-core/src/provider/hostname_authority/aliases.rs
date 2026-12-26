//! Optional names are a view of current publications. They never acquire
//! a second lease or displace an explicit claim, and disappear on withdrawal.
use crate::project::localhost::alias;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    pub host: String,
    pub service: String,
    pub run: String,
}

#[derive(Default, PartialEq, Eq)]
pub(in crate::provider) struct Aliases {
    explicit: BTreeSet<String>,
    derived: BTreeMap<String, Option<Source>>,
}

impl Aliases {
    pub(in crate::provider) fn add(&mut self, host: String, service: Option<&str>, run: &str) {
        if host.ends_with(".localhost") {
            self.explicit.insert(host);
            return;
        }
        let Some(service) = service else { return };
        // A Compose service can own either the project origin itself or
        // its service subdomain. Keep the existing branch qualification.
        let prefix = format!("{}.", service.to_ascii_lowercase());
        let Some(local) = host
            .strip_prefix(&prefix)
            .and_then(|base| alias(service, base))
            .or_else(|| alias(service, &host))
        else {
            return;
        };
        let source = Source {
            host,
            service: service.into(),
            run: run.into(),
        };
        self.derived
            .entry(local)
            .and_modify(|current| {
                if let Some(previous) = current
                    && (previous.run != source.run || previous.service != source.service)
                {
                    *current = None;
                }
            })
            .or_insert(Some(source));
    }

    pub(super) fn source(&self, name: &str) -> Option<&Source> {
        if self.explicit.contains(name) {
            return None;
        }
        self.derived.get(name)?.as_ref()
    }

    pub(super) fn names(&self) -> Vec<String> {
        self.explicit
            .iter()
            .chain(
                self.derived
                    .keys()
                    .filter(|name| self.source(name).is_some()),
            )
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_aliases_follow_the_published_run_and_collisions_never_win() {
        let mut aliases = Aliases::default();
        aliases.add("api.work.shop.hack.local".into(), Some("api"), "one");
        aliases.add("shop.hack.local".into(), Some("web"), "one");
        aliases.add("shop.hack.gy".into(), Some("web"), "one");
        aliases.add("custom.example".into(), Some("web"), "one");
        assert_eq!(
            aliases.names(),
            ["api.work.shop.localhost", "web.shop.localhost"]
        );
        assert_eq!(
            aliases.source("web.shop.localhost").unwrap().host,
            "shop.hack.local"
        );
        aliases.add("shop.hack".into(), Some("web"), "two");
        assert!(aliases.source("web.shop.localhost").is_none());
        aliases.add("api.work.shop.localhost".into(), None, "other");
        assert!(aliases.source("api.work.shop.localhost").is_none());
        assert_eq!(aliases.names(), ["api.work.shop.localhost"]);
    }
}
