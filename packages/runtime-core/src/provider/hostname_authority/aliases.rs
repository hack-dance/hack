//! Optional names are a view of current publications. They never acquire
//! a second lease or displace an explicit claim, and disappear on withdrawal.
use crate::project::localhost::{alias, project_site};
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
    pub(in crate::provider) fn add(
        &mut self,
        host: String,
        service: Option<&str>,
        run: &str,
        project: Option<&str>,
    ) {
        if host.ends_with(".localhost") {
            self.explicit.insert(host);
            return;
        }
        let Some(service) = service else { return };
        let Some(local) = project_site(&host, project).and_then(|dev| alias(service, dev)) else {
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

    pub(in crate::provider) fn names(&self) -> Vec<String> {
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
    fn a_branch_named_after_the_service_never_claims_the_base_project() {
        let mut aliases = Aliases::default();
        let host = "web.shop.hack.local";
        aliases.add(host.into(), Some("web"), "legacy", None);
        assert!(aliases.names().is_empty());
        aliases.add(host.into(), Some("web"), "branch", Some(host));
        assert_eq!(aliases.names(), ["web.web.shop.localhost"]);
        aliases.add(
            "shop.hack.local".into(),
            Some("web"),
            "base",
            Some("shop.hack.local"),
        );
        assert_eq!(aliases.source("web.shop.localhost").unwrap().run, "base");
        assert_eq!(
            aliases.source("web.web.shop.localhost").unwrap().run,
            "branch"
        );
        aliases.add(
            "www.work.shop.hack.local".into(),
            Some("web"),
            "work",
            Some("work.shop.hack.local"),
        );
        assert_eq!(
            aliases.source("web.work.shop.localhost").unwrap().run,
            "work"
        );
    }

    #[test]
    fn service_aliases_follow_the_published_run_and_collisions_never_win() {
        let mut aliases = Aliases::default();
        aliases.add(
            "api.work.shop.hack.local".into(),
            Some("api"),
            "one",
            Some("work.shop.hack.local"),
        );
        aliases.add("shop.hack.local".into(), Some("web"), "one", None);
        aliases.add("shop.hack.gy".into(), Some("web"), "one", None);
        aliases.add("custom.example".into(), Some("web"), "one", None);
        assert_eq!(
            aliases.names(),
            ["api.work.shop.localhost", "web.shop.localhost"]
        );
        assert_eq!(
            aliases.source("web.shop.localhost").unwrap().host,
            "shop.hack.local"
        );
        aliases.add("shop.hack".into(), Some("web"), "two", None);
        assert!(aliases.source("web.shop.localhost").is_none());
        aliases.add("api.work.shop.localhost".into(), None, "other", None);
        assert!(aliases.source("api.work.shop.localhost").is_none());
        assert_eq!(aliases.names(), ["api.work.shop.localhost"]);
    }
}
