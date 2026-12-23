//! Only the rendered Compose model declares keys. Runtime ownership comes
//! from the selected daemon and both Compose labels on the actual volume.
use super::{
    archive::{self, Skip},
    *,
};

pub(super) const SOURCE: &str = "io.hack.data-backup.source";
pub(super) const PROJECT: &str = "com.docker.compose.project";
pub(super) const VOLUME: &str = "com.docker.compose.volume";
pub(super) const FORMAT: &str = r#"{"name":{{json .Name}},"createdAt":{{json .CreatedAt}},"driver":{{json .Driver}},"mountpoint":{{json .Mountpoint}},"options":{{json .Options}},"labels":{{json .Labels}}}"#;

#[derive(Clone)]
pub(super) struct Declaration {
    pub key: String,
    pub name: String,
    pub local: bool,
}
pub(super) struct Plan {
    pub project: String,
    pub declared: Vec<Declaration>,
    pub external: Vec<Skip>,
}
pub(super) fn name(v: &str) -> bool {
    (1..=255).contains(&v.len())
        && v.as_bytes()[0].is_ascii_alphanumeric()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn invalid(why: &str) -> Failure {
    Failure::new(
        "E_COMPOSE_OUTPUT_INVALID",
        format!("docker compose config returned a model Hack cannot read: {why}."),
    )
}
impl Plan {
    pub fn parse(text: &str) -> Answer<Self> {
        let model: Value = serde_json::from_str(text).map_err(|_| invalid("not an object"))?;
        if !model.is_object() {
            return Err(invalid("not an object"));
        }
        let project = model["name"]
            .as_str()
            .filter(|s| name(s))
            .ok_or_else(|| invalid("no valid project name"))?
            .to_owned();
        let mut plan = Self {
            project,
            declared: Vec::new(),
            external: Vec::new(),
        };
        if model["volumes"].is_null() {
            return Ok(plan);
        }
        let map = model["volumes"]
            .as_object()
            .ok_or_else(|| invalid("volumes is not an object"))?;
        let mut keys = map.keys().collect::<Vec<_>>();
        keys.sort_unstable();
        for key in keys {
            if !archive::plain(key) {
                return Err(invalid(
                    "a volume key must be a plain name of at most 251 bytes",
                ));
            }
            let item = &map[key];
            if !item.is_object() && !item.is_null() {
                return Err(invalid("a volume definition is not an object"));
            }
            if item["external"] == true || item["external"].is_object() {
                plan.external.push(Skip {
                    key: key.clone(),
                    reason: "external".into(),
                });
                continue;
            }
            let default = format!("{}_{key}", plan.project);
            let value = match &item["name"] {
                Value::Null => Some(default.as_str()),
                other => other.as_str(),
            };
            let resolved = value
                .filter(|s| name(s))
                .ok_or_else(|| invalid("a volume name is not a plain name"))?;
            let local = item["driver"].as_str().unwrap_or("local") == "local"
                && item["driver_opts"]
                    .as_object()
                    .is_none_or(|map| map.is_empty());
            plan.declared.push(Declaration {
                key: key.clone(),
                name: resolved.into(),
                local,
            });
        }
        Ok(plan)
    }
    pub fn owned(&self, client: &EngineClient) -> Answer<(Vec<Owned>, Vec<Skip>)> {
        let mut owned = Vec::new();
        let mut skipped = self
            .external
            .iter()
            .map(|s| Skip {
                key: s.key.clone(),
                reason: s.reason.clone(),
            })
            .collect::<Vec<_>>();
        for entry in &self.declared {
            let reason = match client.inspect(&entry.name)? {
                None => "absent",
                Some(v) if !v.owned_by(&self.project, &entry.key) => "foreign",
                Some(identity) => {
                    owned.push(Owned {
                        key: entry.key.clone(),
                        identity,
                    });
                    continue;
                }
            };
            skipped.push(Skip {
                key: entry.key.clone(),
                reason: reason.into(),
            });
        }
        skipped.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        let bad: Vec<_> = owned
            .iter()
            .filter(|v| !v.identity.plain())
            .map(|v| v.key.as_str())
            .collect();
        if !bad.is_empty() {
            return Err(Failure::new("E_CONFIG_INVALID",format!("hack data export reads only plain local volumes for now; the volume for {} uses another driver or driver options. Nothing was backed up.",bad.join(", "))).detail(json!({"keys":bad,"reason":"unsupported_driver"})));
        }
        Ok((owned, skipped))
    }
}

pub(super) struct Owned {
    pub key: String,
    pub identity: Identity,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Identity {
    pub name: String,
    pub created_at: String,
    pub driver: String,
    pub mountpoint: String,
    #[serde(default)]
    pub options: Value,
    #[serde(default)]
    pub labels: Value,
}
impl Identity {
    pub fn owned_by(&self, project: &str, key: &str) -> bool {
        self.labels[PROJECT] == project && self.labels[VOLUME] == key
    }
    pub fn plain(&self) -> bool {
        self.driver == "local"
            && (self.options.is_null()
                || self.options.as_object().is_some_and(|map| map.is_empty()))
    }
    pub fn same(&self, other: &Identity) -> bool {
        self.name == other.name
            && self.created_at == other.created_at
            && self.driver == other.driver
            && self.mountpoint == other.mountpoint
            && self.options == other.options
            && self.labels[PROJECT] == other.labels[PROJECT]
            && self.labels[VOLUME] == other.labels[VOLUME]
            && self.labels[SOURCE] == other.labels[SOURCE]
    }
    pub fn check(
        &self,
        client: &EngineClient,
        key: &str,
        when: &str,
        consequence: &str,
    ) -> Answer<()> {
        let now = client.inspect(&self.name)?;
        if now.as_ref().is_some_and(|v| self.same(v)) {
            return Ok(());
        }
        let change = if now.is_none() {
            "removed"
        } else {
            "removed, replaced or relabeled"
        };
        Err(changed(
            key,
            format!(
                "The volume for {key} was {change} {when}, so what was read may not be its data; {consequence} Make sure nothing removes or recreates the project's volumes, then retry."
            ),
        ))
    }
}
pub(super) fn changed(key: &str, message: String) -> Failure {
    Failure::new("E_PROJECT_RUNNING", message).detail(json!({"key":key,"reason":"volume_changed"}))
}

impl EngineClient<'_> {
    pub(super) fn inspect(&self, name: &str) -> Answer<Option<Identity>> {
        let result = self.call(&["volume", "inspect", "--format", FORMAT, name])?;
        if result.code != 0 {
            if result.code == 1 && result.err.to_ascii_lowercase().contains("no such volume") {
                return Ok(None);
            }
            return Err(result.read_error("docker volume inspect"));
        }
        let v=serde_json::from_str::<Identity>(&result.out).ok().filter(|v|v.name==name)
     .ok_or_else(||Failure::new("E_UNEXPECTED","docker volume inspect returned unreadable output for a declared volume; nothing was changed."))?;
        Ok(Some(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_sorts_logical_keys_and_never_selects_external_storage() {
        let Ok(plan) = Plan::parse(
            r#"{"name":"demo","volumes":{"z":null,"a":{"name":"shared"},"c":{"external":{},"name":"ignored"},"d":{"driver_opts":{"type":"nfs"}}}}"#,
        ) else {
            panic!()
        };
        assert_eq!(
            plan.declared
                .iter()
                .map(|v| v.name.as_str())
                .collect::<Vec<_>>(),
            ["shared", "demo_d", "demo_z"]
        );
        assert!(!plan.declared[1].local);
        assert_eq!(plan.external[0].key, "c");
        for key in ["../x", "x/y", "", "a b", "a\\b"] {
            assert!(Plan::parse(&json!({"name":"demo","volumes":{key:{}}}).to_string()).is_err());
        }
    }
}
