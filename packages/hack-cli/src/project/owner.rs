//! Ownership is a projection of the legacy project configuration. Neither
//! an absent config nor an explicit local mode inherits shared identities.
use super::{
    inspection::{
        Failure::{Defer, Target},
        Read, Request, Selected,
    },
    slug,
};
use crate::{
    config::legacy::{self, Ownership},
    output, settings,
};
use serde::Serialize;
use serde_json::Value;
use std::{io, path::PathBuf};

#[derive(Serialize)]
pub(super) struct Owner {
    project_root: PathBuf,
    project_slug: Option<String>,
    ownership: Ownership,
}

pub(super) fn project_slug(name: &str) -> String {
    slug(&name.to_lowercase()).unwrap_or_else(|| "project".into())
}

fn parse(cfg: &Value) -> Read<Ownership> {
    legacy::validate(cfg).map_err(|_| Target("config_parse_failed"))
}

impl Owner {
    pub(super) fn checked(cfg: &Value) -> Read<()> {
        parse(cfg).map(drop)
    }

    pub(super) fn read(request: &Request, selected: &Selected) -> Read<Self> {
        let project = &selected.project;
        let config = legacy::read(&project.dir)
            .ok_or(Defer)?
            .map_err(|_| Defer)?;
        let ownership = parse(&config).map_err(|_| Defer)?;
        let project_slug = config["name"]
            .as_str()
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(project_slug);
        if !selected.unchanged(request)
            || legacy::read(&project.dir)
                .ok_or(Defer)?
                .map_err(|_| Defer)?
                != config
        {
            return Err(Defer);
        }
        Ok(Self {
            project_root: project.root.clone(),
            project_slug,
            ownership,
        })
    }

    pub(super) fn emit(&self, json: bool) -> io::Result<()> {
        if json {
            return output::json(self);
        }
        output::display::kv(
            "",
            &[
                (
                    "Project root",
                    self.project_root.to_str().unwrap_or_default(),
                ),
                (
                    "Project slug",
                    self.project_slug.as_deref().unwrap_or_default(),
                ),
                ("Ownership mode", self.ownership.mode),
                ("Owner type", self.ownership.owner_type),
                (
                    "Owner id",
                    self.ownership.owner_id.as_deref().unwrap_or_default(),
                ),
                ("Managed by", self.ownership.managed_by),
            ],
        )
    }
}
