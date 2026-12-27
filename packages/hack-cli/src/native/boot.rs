//! Preserve Native host settings in the launch policy so the worker
//! must agree before stopping or starting a pool.
mod creation;
use crate::settings;
pub(crate) use creation::Creation;
pub(super) use hack_runtime_core::provider::direct_vmm::BALLOON_RECLAIM_ENV;
use hack_runtime_core::provider::{admission, hot_reload};
use serde::Serialize;
use std::{env, ffi::OsStr, process::Command};

const RELOAD: &str = "HACK_NATIVE_HOT_RELOAD must be auto, on or off.";
const SKIP: &str = "HACK_NATIVE_HOT_RELOAD_SKIP must be a comma-separated list of literal folder names or share-relative paths (optional leading ! to negate, no wildcards or ..).";
const COUNT: &str = "HACK_NATIVE_HOT_RELOAD_SKIP must contain at most 64 rules.";
const REUSE: &str = "HACK_NATIVE_ADMISSION_REUSE_SECONDS must be a whole number of seconds from 0 to 600; 0 turns reuse off. A larger value is refused, not reduced to 600.";

/// Keep the caller's guest-memory setting on Direct VM requests. `hack-vmm`
/// owns the default and the accepted values; a pool uses its recorded policy.
pub(super) fn apply_balloon(child: &mut Command, family: &OsStr, value: Option<&OsStr>) {
    if family == "direct-vmm"
        && let Some(value) = value
    {
        child.env(BALLOON_RECLAIM_ENV, value);
    }
}

pub(super) const RECLAIM: &str = "HACK_NATIVE_POST_START_RECLAIM";
const INVALID_RECLAIM: &str = "HACK_NATIVE_POST_START_RECLAIM must be '1' (or unset); refusing invalid memory reclaim setting.";

fn reclaim(value: Option<&OsStr>) -> Result<bool, &'static str> {
    match value {
        None => Ok(false),
        Some(v) if v.is_empty() => Ok(false),
        Some(v) if v == "1" => Ok(true),
        _ => Err(INVALID_RECLAIM),
    }
}

pub(super) fn reclaim_enabled() -> Result<bool, &'static str> {
    reclaim(env::var_os(RECLAIM).as_deref())
}

/// The runtime and graph owners can return guest memory. A Direct VM,
/// source probe or unrelated helper must never inherit this experiment.
pub(super) fn apply_reclaim(
    child: &mut Command,
    family: &OsStr,
    value: Option<&OsStr>,
) -> Result<(), &'static str> {
    if (family == "runtime" || family == "graph") && reclaim(value)? {
        child.env(RECLAIM, "1");
    }
    Ok(())
}

/// Send boot settings with the request that boots a Direct VM. No other
/// request reads them: an invalid value must never block `hack down`.
pub(super) fn forward_direct(child: &mut Command, action: &str) -> Result<(), &'static str> {
    if action == "up" {
        PoolBoot::read()?.apply_direct(child);
    }
    Ok(())
}

#[derive(Default, PartialEq, Eq, Serialize)]
pub(crate) struct PoolBoot {
    reload: Option<String>,
    skip: Option<String>,
    reuse: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    reclaim: bool,
}

fn variable(key: &str, failure: &'static str) -> Result<Option<String>, &'static str> {
    match env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(failure),
    }
}

impl PoolBoot {
    pub(crate) fn read() -> Result<Self, &'static str> {
        let mut boot = Self::parse(
            variable(hot_reload::SETTING, RELOAD)?,
            variable(hot_reload::SKIP_SETTING, SKIP)?,
            variable(admission::REUSE_SETTING, REUSE)?,
        )?;
        boot.reclaim = reclaim_enabled()?;
        creation::validate_environment()?;
        Ok(boot)
    }

    fn parse(
        reload: Option<String>,
        skip: Option<String>,
        reuse: Option<String>,
    ) -> Result<Self, &'static str> {
        hot_reload::Setting::parse(reload.as_deref()).map_err(|_| RELOAD)?;
        let skip = match skip.filter(|v| !v.is_empty()) {
            None => None,
            Some(raw) => {
                if raw.split(',').count() > hot_reload::MAX_SKIP_RULES {
                    return Err(COUNT);
                }
                let rules = raw
                    .split(',')
                    .map(settings::trim)
                    .collect::<Vec<_>>()
                    .join(",");
                let parsed = hot_reload::SkipSetting::parse(Some(&rules)).map_err(|_| SKIP)?;
                if parsed.as_deref() != Some(&rules) {
                    return Err(SKIP);
                }
                parsed
            }
        };
        admission::SampleReuse::parse(reuse.as_deref()).map_err(|_| REUSE)?;
        Ok(Self {
            reload: reload.filter(|v| !v.is_empty()),
            skip,
            reuse: reuse.filter(|v| !v.is_empty()),
            reclaim: false,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.reload.is_none() && self.skip.is_none() && self.reuse.is_none() && !self.reclaim
    }

    /// Explicit watcher settings leave a pool share update to the pool's
    /// own client. A Direct VM applies the same settings to its own boot.
    pub(super) fn needs_pool(&self, direct: bool) -> bool {
        !direct && (self.skip.is_some() || matches!(self.reload.as_deref(), Some("on" | "off")))
    }

    /// A Direct VM has no pool admission sample to reuse. An in-place
    /// restart keeps the watcher that the VM started with.
    fn apply_direct(&self, command: &mut Command) {
        for (key, value) in [
            (hot_reload::SETTING, &self.reload),
            (hot_reload::SKIP_SETTING, &self.skip),
        ] {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
    }

    pub(crate) fn apply(&self, command: &mut Command, args: &[String]) {
        if !matches!(args, [group, action, ..] if group == "runtime" && action == "up") {
            return;
        }
        for (key, value) in [
            (hot_reload::SETTING, &self.reload),
            (hot_reload::SKIP_SETTING, &self.skip),
            (admission::REUSE_SETTING, &self.reuse),
        ] {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
    }
}

#[cfg(test)]
mod tests;
