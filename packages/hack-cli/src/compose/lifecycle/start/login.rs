//! Verify the resolved model, then inspect its actual local images and
//! volumes. Never turn an unattended start into a build, a pull or a bind
//! of a host path selected by Compose interpolation.
use super::{Command, Duration, Error, Instant, Plan, Task, Value, conflict, json};
use crate::projects::autostart::Login;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::Output,
};
use zeroize::Zeroizing;

pub(in crate::compose::lifecycle) fn manual_start() -> Error {
    Error::Prerequisite{
        code:"E_PERMISSION",
        message:"This project requires an explicit manual start. Run hack up manually; no further unattended startup effects ran. Values omitted.".into(),
        detail:Some(json!({"reason":"compose_inputs_require_manual_start"})),
    }
}

pub(in crate::compose::lifecycle) fn refusal(reason: &'static str) -> Error {
    let (code, message) = match reason {
        "paused" | "global_paused" | "target_changed" => (
            "E_CANCELLED",
            "Autostart was cancelled by changed machine intent; no further startup effects ran.",
        ),
        "image_requires_manual_start" => (
            "E_PERMISSION",
            "Autostart requires prepared local images. Run hack up manually before retrying.",
        ),
        "compose_inputs_require_manual_start" => (
            "E_PERMISSION",
            "Autostart cannot prove that the resolved project uses only ordinary engine storage. Run hack up manually.",
        ),
        "native_unsupported" | "pending_env_migration" => (
            "E_CONFIG_INVALID",
            "This project requires a manual start. Run hack up manually.",
        ),
        _ => (
            "E_PERMISSION",
            "Automatic startup could not verify its inputs. Review the checkout and service configuration before starting manually.",
        ),
    };
    Error::Prerequisite {
        code,
        message: message.into(),
        detail: Some(json!({"reason":reason})),
    }
}
fn unsafe_source() -> Error {
    refusal("compose_inputs_require_manual_start")
}
fn unavailable() -> Error {
    Error::compose("Could not inspect local images and volumes. Check Docker before trying again.")
}

fn empty(value: &Value) -> bool {
    value.is_null() || value.as_object().is_some_and(|m| m.is_empty())
}
fn image(name: &str) -> Result<String, Error> {
    if name.len() > 512
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/:@+[]-".contains(&b))
    {
        return Err(unavailable());
    }
    if name.contains('@') || name.rsplit('/').next().is_some_and(|s| s.contains(':')) {
        Ok(name.to_owned())
    } else {
        Ok(format!("{name}:latest"))
    }
}

#[derive(Default)]
pub(super) struct Sources {
    images: BTreeSet<String>,
    volumes: BTreeMap<String, String>,
    binds: BTreeSet<(PathBuf, String)>,
}
impl Sources {
    fn read(model: &Value, project: &str) -> Result<Self, Error> {
        if model["name"] != project || !empty(&model["configs"]) || !empty(&model["secrets"]) {
            return Err(unsafe_source());
        }
        let services = model["services"]
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(unavailable)?;
        let mut result = Self::default();
        for svc in services.values() {
            if [
                "build",
                "provider",
                "configs",
                "secrets",
                "volumes_from",
                "label_file",
                "credential_spec",
            ]
            .iter()
            .any(|k| svc.get(k).is_some())
            {
                return Err(unsafe_source());
            }
            result
                .images
                .insert(image(svc["image"].as_str().ok_or_else(unavailable)?)?);
            if let Some(list) = svc.get("volumes") {
                for mount in list.as_array().ok_or_else(unsafe_source)? {
                    result.mount(mount, project, &model["volumes"])?;
                }
            }
            if result.images.len() > 256 || result.volumes.len() > 256 || result.binds.len() > 2 {
                return Err(unavailable());
            }
        }
        Ok(result)
    }
    fn mount(&mut self, item: &Value, project: &str, definitions: &Value) -> Result<(), Error> {
        match item["type"].as_str() {
            Some("tmpfs") if item.get("source").is_none() => Ok(()),
            Some("volume") if item.get("source").is_none() => Ok(()),
            Some("volume") => {
                let key = item["source"].as_str().ok_or_else(unsafe_source)?;
                let def = &definitions[key];
                let name = format!("{project}_{key}");
                if def["name"] != name
                    || name.len() > 256
                    || !name
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    || def.get("driver").is_some_and(|v| v != "local")
                    || def.get("external").is_some_and(|v| v != false)
                    || !empty(&def["driver_opts"])
                {
                    return Err(unsafe_source());
                }
                self.volumes.insert(name, key.to_owned());
                Ok(())
            }
            Some("bind")
                if item["read_only"] == true
                    && item.get("volume").is_none()
                    && item.get("bind").is_none_or(|b| {
                        b.as_object()
                            .is_some_and(|m| m.keys().all(|k| k == "create_host_path"))
                    }) =>
            {
                let source = PathBuf::from(item["source"].as_str().ok_or_else(unsafe_source)?);
                let target = item["target"]
                    .as_str()
                    .ok_or_else(unsafe_source)?
                    .to_owned();
                self.binds.insert((source, target));
                Ok(())
            }
            _ => Err(unsafe_source()),
        }
    }
}

fn inspect(plan: &Plan<'_>, command: &mut Command, deadline: Instant) -> Result<Output, Error> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(unavailable)?;
    Task::capture_bounded(
        command,
        &[],
        plan.scope.signal,
        remaining,
        1024 * 1024,
        64 * 1024,
    )
    .map_err(|_| unavailable())
}
fn missing(out: &Output, message: &str) -> bool {
    out.status.code() == Some(1)
        && out.stdout.iter().all(u8::is_ascii_whitespace)
        && std::str::from_utf8(&out.stderr).is_ok_and(|s| s.trim() == message)
}
fn present(name: &str, out: &Output) -> Result<(), Error> {
    if missing(
        out,
        &format!("Error response from daemon: No such image: {name}"),
    ) {
        return Err(refusal("image_requires_manual_start"));
    }
    if !out.status.success() {
        return Err(unavailable());
    }
    let hash = std::str::from_utf8(&out.stdout)
        .ok()
        .and_then(|s| s.trim_end().strip_prefix("sha256:"))
        .ok_or_else(unavailable)?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(unavailable());
    }
    Ok(())
}
const VOLUME: &str = r#"{"Name":{{json .Name}},"Driver":{{json .Driver}},"Options":{{json .Options}},"Labels":{{json .Labels}}}"#;
fn local(project: &str, name: &str, key: &str, out: &Output) -> Result<(), Error> {
    if missing(
        out,
        &format!("Error response from daemon: get {name}: no such volume"),
    ) || missing(
        out,
        &format!("Error response from daemon: No such volume: {name}"),
    ) {
        return Ok(());
    }
    if !out.status.success() {
        return Err(unavailable());
    }
    let data: Value = serde_json::from_slice(&out.stdout).map_err(|_| unavailable())?;
    if data["Name"] != name || data.get("Options").is_none() || !data["Driver"].is_string() {
        return Err(unavailable());
    }
    if data["Driver"] != "local"
        || !empty(&data["Options"])
        || data["Labels"]["com.docker.compose.project"] != project
        || data["Labels"]["com.docker.compose.volume"] != key
    {
        return Err(unsafe_source());
    }
    Ok(())
}

impl Plan<'_> {
    pub(super) fn check_login(&self, login: &Login) -> Result<(), Error> {
        login.validate(self.scope.signal).map_err(refusal)?;
        self.unchanged().ok_or_else(conflict)
    }
    pub(super) fn prepare_login(&self) -> Result<Option<Sources>, Error> {
        let Some(login) = self.scope.login else {
            return Ok(None);
        };
        self.check_login(login)?;
        let deadline = Instant::now() + self.budgets.images;
        let mut cmd = self.compose(&self.paths, &["config", "--format", "json"])?;
        let result = inspect(self, &mut cmd, deadline)?;
        let bytes = Zeroizing::new(result.stdout);
        if !result.status.success() {
            return Err(unavailable());
        }
        let model: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        let inputs = Sources::read(&model, self.scope.project)?;
        for name in &inputs.images {
            let mut cmd = self
                .scope
                .docker(&["image", "inspect", "--format", "{{.Id}}", name], &[])?;
            present(name, &inspect(self, &mut cmd, deadline)?)?;
        }
        self.storage(&inputs, self.budgets.images)?;
        Ok(Some(inputs))
    }
    pub(super) fn storage(&self, inputs: &Sources, budget: Duration) -> Result<(), Error> {
        let login = self.scope.login.ok_or_else(conflict)?;
        self.check_login(login)?;
        let deadline = Instant::now() + budget;
        for (source, target) in &inputs.binds {
            if !login.tls(source, target, self.scope.signal) {
                return Err(unsafe_source());
            }
        }
        for (name, key) in &inputs.volumes {
            let mut cmd = self
                .scope
                .docker(&["volume", "inspect", "--format", VOLUME, name], &[])?;
            local(
                self.scope.project,
                name,
                key,
                &inspect(self, &mut cmd, deadline)?,
            )?;
        }
        self.verify()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    fn out(value: Value) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: serde_json::to_vec(&value).unwrap(),
            stderr: vec![],
        }
    }
    #[test]
    fn named_storage_needs_local_driver_and_current_compose_labels() {
        let key = "data";
        let name = "app_data";
        let mut model = json!({"name":"app","volumes":{"data":{"name":name}},"services":{"db":{"image":"registry.invalid:8000/app","volumes":[{"type":"volume","source":"data","target":"/tmp"}]}}});
        let plan = Sources::read(&model, "app").unwrap();
        assert!(plan.images.contains("registry.invalid:8000/app:latest"));
        assert_eq!(plan.volumes[name], key);
        let mut observed = json!({"Name":name,"Driver":"local","Options":null,"Labels":{"com.docker.compose.project":"app","com.docker.compose.volume":"data"}});
        assert!(local("app", name, key, &out(observed.clone())).is_ok());
        observed["Labels"]["com.docker.compose.project"] = json!("elsewhere");
        assert!(local("app", name, key, &out(observed)).is_err());
        model["volumes"]["data"]["driver_opts"] = json!({"type":"none"});
        assert!(Sources::read(&model, "app").is_err());
        model["services"]["db"]["volumes"] =
            json!([{"type":"bind","source":"/usr","target":"/target","read_only":false}]);
        assert!(Sources::read(&model, "app").is_err());
    }
    #[test]
    fn distinguish_missing_images_from_unknown_engine_errors() {
        assert_eq!(image("v/app:rc").unwrap(), "v/app:rc");
        assert!(image("--help").is_err());
        assert!(image("[::1]:8000/app").is_err());
        let mut o = out(Value::Null);
        o.stdout = format!("sha256:{}\n", "e".repeat(64)).into();
        assert!(present("v/app:rc", &o).is_ok());
        o.status = std::process::ExitStatus::from_raw(256);
        o.stdout.clear();
        o.stderr = b"Error response from daemon: No such image: v/app:rc\n".to_vec();
        assert!(
            matches!(present("v/app:rc",&o),Err(Error::Prerequisite{detail:Some(v),..}) if v["reason"]=="image_requires_manual_start")
        );
        assert!(matches!(present("other", &o), Err(Error::Closed(_, _))));
    }
}
