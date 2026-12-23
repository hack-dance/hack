//! A workspace's environment and service are independent. A flag only
//! replaces its own component. Explicit base suppresses the default overlay.
use crate::{cli::Invocation, config, settings};
#[derive(Default)]
pub(super) struct Scope {
    pub env: Option<Option<String>>,
    service: Option<String>,
}

impl Scope {
    pub fn selected(&self) -> bool {
        self.env.is_some() || self.service.is_some()
    }
    pub fn inherit(self, other: Self) -> Self {
        Self {
            env: self.env.or(other.env),
            service: self.service.or(other.service),
        }
    }

    pub fn inferred(name: &str) -> Option<Self> {
        let suffix = name
            .split("--")
            .next()?
            .split_once('.')
            .map(|v| v.1)
            .unwrap_or_default();
        let (prefix, service) = if let Some(service) = suffix.strip_prefix("svc-") {
            ("", Some(service))
        } else if let Some((p, s)) = suffix.split_once(".svc-") {
            (p, Some(s))
        } else {
            (suffix, None)
        };
        let env = match prefix.strip_prefix("env-") {
            None => None,
            Some(value) => Some(config::overlay(value)?),
        };
        Some(Self {
            env,
            service: service.map(str::to_owned),
        })
    }

    pub fn explicit(cmd: &Invocation) -> Option<Self> {
        let env = match cmd.value("env") {
            Some(value) => Some(config::overlay(value)?),
            None => None,
        };
        let service = cmd
            .value("service")
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(Self { env, service })
    }
    pub fn valid(&self) -> Result<(), &'static str> {
        config::ExecutionEnv::valid_scope(self.service())
    }
    pub fn service(&self) -> &str {
        self.service.as_deref().unwrap_or("global")
    }
    pub fn name(&self, mut base: String) -> String {
        if let Some(env) = &self.env {
            base.push_str(".env-");
            base.push_str(env.as_deref().unwrap_or("base"));
        }
        if self.service() != "global" {
            base.push_str(".svc-");
            base.push_str(self.service());
        }
        base
    }
}
