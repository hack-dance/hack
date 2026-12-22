//! Resolve capture policy only after a request-key miss. Global capture off
//! cannot be overridden by project configuration or a command-line default.
use super::request::{Failure, Request};
use crate::{inputs, settings};
use serde_json::Value;
use std::path::Path;

#[derive(Default)]
struct Config {
    capture: Option<String>,
    hours: Option<f64>,
    stall: Option<i64>,
}

#[derive(PartialEq)]
pub(super) struct Policy {
    pub capture: String,
    pub timeout: i64,
    pub stall: i64,
    pub retention: i64,
}

fn invalid(message: String) -> Failure {
    Failure::new("E_CONFIG_INVALID", message)
}

impl Config {
    fn parse(doc: Option<String>, scope: &str) -> Result<Self, Failure> {
        let Some(doc) = doc else {
            return Ok(Self::default());
        };
        let parsed: Value = serde_json::from_str(&doc)
            .map_err(|_| invalid(format!("The {scope} config is not valid JSON.")))?;
        let Some(section) = parsed.get("backgroundCommands") else {
            return Ok(Self::default());
        };
        let label = format!("The {scope} backgroundCommands");
        let Some(object) = section.as_object() else {
            return Err(invalid(format!("{label} setting must be an object.")));
        };
        let mut result = Self::default();
        if let Some(c) = object.get("capture") {
            let global = scope == "global";
            let options = if global {
                "full, metadata, off"
            } else {
                "full, metadata"
            };
            let allowed = |s: &&str| matches!(*s, "full" | "metadata") || global && *s == "off";
            result.capture = Some(
                c.as_str()
                    .filter(allowed)
                    .ok_or_else(|| {
                        invalid(format!("{label}.capture setting must be one of {options}."))
                    })?
                    .into(),
            )
        }
        if let Some(h) = object.get("retentionHours") {
            result.hours = Some(h.as_f64().filter(|v| (0.0..=24.).contains(v)).ok_or_else(
                || {
                    invalid(format!(
                        "{label}.retentionHours setting must be a number from 0 to 24."
                    ))
                },
            )?)
        }
        if let Some(s) = object.get("stallAfterMs") {
            result.stall = Some(
                s.as_f64()
                    .filter(|v| v.fract() == 0. && (0.0..=21_600_000.).contains(v))
                    .ok_or_else(|| {
                        invalid(format!(
                            "{label}.stallAfterMs setting must be an integer from 0 to 21600000."
                        ))
                    })? as i64,
            )
        }
        Ok(result)
    }
}

impl Request {
    pub(super) fn policy(&self, dir: &Path) -> Result<Policy, Failure> {
        let home =
            settings::activated_cli_home().map_err(|e| Failure::new("E_CONFIG_INVALID", e))?;
        let global = Config::parse(
            inputs::global_document(home.as_deref()).ok_or_else(Failure::private)?,
            "global",
        )?;
        let project = Config::parse(
            inputs::document(&dir.join("hack.config.json")).ok_or_else(Failure::private)?,
            "project",
        )?;
        let capture = if global.capture.as_deref() == Some("off") {
            if self.capture.as_deref() == Some("full") {
                return Err(Failure::new(
                    "E_CAPTURE_DISABLED",
                    "Output capture for background commands is turned off in the global config (backgroundCommands.capture = \"off\"). Start with capture \"metadata\", or change the setting.",
                ));
            }
            "metadata".into()
        } else {
            self.capture
                .clone()
                .or(project.capture)
                .or(global.capture)
                .unwrap_or_else(|| "full".into())
        };
        let retention = project
            .hours
            .unwrap_or(24.)
            .min(global.hours.unwrap_or(24.));
        Ok(Policy {
            capture,
            retention: (retention * 60. * 60. * 1000.).round() as i64,
            stall: self
                .stall
                .or(project.stall)
                .or(global.stall)
                .unwrap_or(120_000),
            timeout: self.timeout.unwrap_or(1_800_000),
        })
    }
}
