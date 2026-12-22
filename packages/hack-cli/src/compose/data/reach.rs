//! A Docker volume can have writers that never mounted it by name.
//! Compare daemon-side paths, including ancestor and child binds. A
//! different string is not proof of separate storage: ask the same
//! daemon to resolve every remaining bind or alias in a read-only helper.
use super::{
    archive,
    helpers::Session,
    volumes::{self, Identity},
    *,
};
use std::{collections::BTreeSet, path::Path};

pub(super) struct Target<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub path: &'a str,
}
fn normalize(path: &str) -> PathBuf {
    let mut result = PathBuf::from("/");
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                result.pop();
            }
            _ => result.push(part),
        }
    }
    result
}
fn overlaps(source: &str, target: &str) -> bool {
    if target.is_empty() || source.is_empty() {
        return false;
    }
    let a = normalize(source);
    let b = normalize(target);
    a.starts_with(&b) || b.starts_with(&a)
}
fn bindable(path: &str) -> bool {
    Path::new(path).is_absolute() && !path.contains([',', '"', '\0', '\r', '\n'])
}
#[derive(Default)]
struct Reach {
    keys: BTreeSet<String>,
    prove: BTreeSet<String>,
    unknown: bool,
}
impl Reach {
    fn path(&mut self, source: &str, targets: &[Target], prove: bool) {
        if !Path::new(source).is_absolute() {
            self.unknown = true;
            return;
        }
        let mut found = false;
        for target in targets {
            if overlaps(source, target.path) {
                self.keys.insert(target.key.into());
                found = true;
            }
        }
        if prove && !found {
            self.prove.insert(source.into());
        }
    }
    fn other(&mut self, other: Option<&Identity>, targets: &[Target]) {
        let Some(v) = other.filter(|v| v.driver == "local") else {
            self.unknown = true;
            return;
        };
        if v.plain() {
            self.path(&v.mountpoint, targets, false);
            return;
        }
        let bind = v.options["o"]
            .as_str()
            .is_some_and(|s| s.split(',').any(|v| matches!(v.trim(), "bind" | "rbind")));
        if bind && let Some(device) = v.options["device"].as_str() {
            self.path(device, targets, true);
        } else if bind || v.options["type"] != "tmpfs" {
            self.unknown = true;
        }
    }
    fn classify(mounts: &[Value], other: &BTreeMap<String, Identity>, targets: &[Target]) -> Self {
        let mut seen = Self::default();
        for mount in mounts {
            if let Some(path) = mount["Source"].as_str().filter(|s| !s.is_empty()) {
                seen.path(path, targets, mount["Type"] == "bind");
            } else if mount["Type"] == "bind" {
                seen.unknown = true;
            }
            if mount["Type"] == "volume" {
                let Some(name) = mount["Name"].as_str() else {
                    seen.unknown = true;
                    continue;
                };
                if let Some(target) = targets.iter().find(|t| t.name == name) {
                    seen.keys.insert(target.key.into());
                } else {
                    seen.other(other.get(name), targets);
                }
            }
        }
        seen
    }
}
type Proof = BTreeMap<String, Vec<String>>;
fn proof(text: &str, paths: &[String], owned: &[&Target]) -> Option<Proof> {
    let data: Value = serde_json::from_str(text).ok()?;
    let results = data["results"].as_object()?;
    let roots = data["roots"].as_object()?;
    let mut output = Proof::new();
    for (i, path) in paths.iter().enumerate() {
        let key = i.to_string();
        let root = roots.get(&key)?.as_str().filter(|s| hex(s, 64))?;
        let mut matched = vec![];
        for value in results.get(&key)?.as_array()? {
            let index = value.as_str()?;
            let n = index.parse::<usize>().ok()?;
            if n.to_string() != index {
                return None;
            }
            matched.push(owned.get(n)?.key.to_owned());
        }
        if !matched.is_empty() || root == archive::hash(path) {
            output.insert(path.clone(), matched);
        }
    }
    Some(output)
}
#[derive(Default)]
struct Check {
    mounts: Vec<(String, String)>,
    missing: Vec<String>,
    unknown: Vec<String>,
}
impl Check {
    fn complete(&self, purpose: &str, ended: bool, consequence: &str) -> Answer<()> {
        if !self.missing.is_empty() {
            let names = self.missing.join(", ");
            let (message, reason) = if ended {
                (
                    format!(
                        "A container ({names}) started during the {purpose} and could not be checked (it was already gone or could not be inspected), so Hack cannot prove it did not use the project's volumes; {consequence} If nothing else should be using them, retry."
                    ),
                    "unchecked_start",
                )
            } else {
                (
                    format!(
                        "A running container ({names}) could not be checked (it was gone or could not be inspected), so Hack cannot prove it does not use the project's volumes; {consequence} If nothing else should be using them, retry."
                    ),
                    "unchecked_running",
                )
            };
            return Err(Failure::new("E_PROJECT_RUNNING", message)
                .detail(json!({"unchecked":self.missing,"reason":reason})));
        }
        if !self.unknown.is_empty() {
            return Err(Failure::new("E_PROJECT_RUNNING",format!("A container ({}) mounts a volume whose storage Hack cannot prove is separate from the project's volumes (another volume driver, or local options such as a bind, device or network mount it cannot classify), so it may be writing to them; {consequence} Stop it, or check what its volumes store into, then retry.",self.unknown.join(", "))).detail(json!({"unchecked":self.unknown,"reason":"unchecked_volume_backing"})));
        }
        Ok(())
    }
}

impl Session<'_> {
    fn prove(&mut self, paths: &[String], targets: &[Target]) -> Answer<Proof> {
        let owned = targets
            .iter()
            .filter(|t| !t.path.is_empty())
            .collect::<Vec<_>>();
        if paths.is_empty() || owned.is_empty() {
            return Ok(paths.iter().cloned().map(|p| (p, Vec::new())).collect());
        }
        let mut mounts = vec![];
        for (i, source) in paths.iter().enumerate() {
            if !bindable(source) {
                return Ok(Proof::new());
            }
            mounts.push(format!("type=bind,src={source},dst=/c/{i},readonly"));
        }
        for (i, t) in owned.iter().enumerate() {
            if !bindable(t.path) {
                return Ok(Proof::new());
            }
            mounts.push(format!("type=bind,src={},dst=/o/{i},readonly", t.path));
        }
        let mut args = vec!["--env", "BUN_RUNTIME_TRANSPILER_CACHE_PATH=0"];
        for mount in &mounts {
            args.extend(["--mount", mount.as_str()]);
        }
        let p = protocol();
        args.extend(["--entrypoint", "bun", &p.image, "-e", &p.backing]);
        let previous = self.live_count();
        let result = self.tracked("-proof", &args, |session, id| {
            let reply = session
                .client
                .step(&["start", "--attach", id], session.step)?;
            if reply.code != 0 {
                return Ok(None);
            }
            Ok(proof(&reply.out, paths, &owned))
        });
        match result {
            Ok(map) => Ok(map.unwrap_or_default()),
            Err(_) if self.live_count() == previous && self.settled() => Ok(Proof::new()),
            Err(e) => Err(e),
        }
    }
    fn inspect_running(&mut self, targets: &[Target], ids: Vec<String>) -> Answer<Check> {
        let mut report = Check::default();
        let ids = ids
            .into_iter()
            .filter(|id| !self.created.contains(id))
            .collect::<BTreeSet<_>>();
        if ids.is_empty() {
            return Ok(report);
        }
        if ids.iter().any(|id| !hex(id, 64)) {
            return Err(Failure::changed());
        }
        let mut args = vec![
            "container",
            "inspect",
            "--format",
            "{{.Id}} {{json .Mounts}}",
        ];
        args.extend(ids.iter().map(String::as_str));
        let reply = self.client.call(&args)?;
        if reply.code != 0 && reply.out.trim().is_empty() && reply.unreachable() {
            return Err(reply.read_error("docker container inspect"));
        }
        let mut rows = BTreeMap::new();
        let mut others = BTreeSet::new();
        for line in reply.out.lines() {
            if let Some((id, data)) = line.split_once(' ')
                && ids.contains(id)
                && let Ok(mounts) = serde_json::from_str::<Vec<Value>>(data)
            {
                for m in &mounts {
                    if m["Type"] == "volume"
                        && let Some(name) = m["Name"].as_str()
                        && volumes::name(name)
                        && !targets.iter().any(|t| t.name == name)
                    {
                        others.insert(name.to_string());
                    }
                }
                rows.insert(id.to_owned(), mounts);
            }
        }
        let mut backing = BTreeMap::new();
        if !others.is_empty() {
            let mut args = vec!["volume", "inspect", "--format", volumes::FORMAT];
            args.extend(others.iter().map(String::as_str));
            for line in self.client.call(&args)?.out.lines() {
                if let Ok(v) = serde_json::from_str::<Identity>(line) {
                    backing.insert(v.name.clone(), v);
                }
            }
        }
        let mut checks = BTreeMap::new();
        let mut paths = BTreeSet::new();
        for id in ids {
            let short = id[..12].to_string();
            let Some(mounts) = rows.get(&id) else {
                report.missing.push(short);
                continue;
            };
            let reach = Reach::classify(mounts, &backing, targets);
            if reach.keys.is_empty() {
                paths.extend(reach.prove.iter().cloned());
            }
            checks.insert(id, reach);
        }
        let paths = paths.into_iter().collect::<Vec<_>>();
        let proof = self.prove(&paths, targets)?;
        for (id, mut reach) in checks {
            if reach.keys.is_empty() {
                for path in reach.prove {
                    if let Some(keys) = proof.get(&path) {
                        reach.keys.extend(keys.iter().cloned());
                    } else {
                        reach.unknown = true;
                    }
                }
            }
            let short = id[..12].to_string();
            if reach.unknown && reach.keys.is_empty() {
                report.unknown.push(short.clone());
            }
            for key in reach.keys {
                report.mounts.push((key, short.clone()));
            }
        }
        Ok(report)
    }
    fn ps(&self, args: &[&str]) -> Answer<Vec<String>> {
        let result = self.client.call(args)?;
        if result.code != 0 {
            return Err(result.read_error("docker ps"));
        }
        Ok(result
            .out
            .lines()
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect())
    }
    pub fn idle(&mut self, project: &str, targets: &[Target], lead: &str) -> Answer<()> {
        let mut running = BTreeSet::new();
        let filters = std::iter::once(format!("label={}={project}", volumes::PROJECT))
            .chain(targets.iter().map(|t| format!("volume={}", t.name)));
        for filter in filters {
            for id in self.ps(&["ps", "--filter", &filter, "--format", "{{.ID}}"])? {
                if !(hex(&id, 12) || hex(&id, 64)) {
                    return Err(Failure::changed());
                }
                running.insert(id);
            }
        }
        let list = self.ps(&["ps", "--quiet", "--no-trunc"])?;
        let reach = self.inspect_running(targets, list)?;
        running.extend(reach.mounts.iter().map(|(_, id)| id.clone()));
        if !running.is_empty() {
            return Err(Failure::new(
                "E_PROJECT_RUNNING",
                format!(
                    "{lead} Stop it with `{}`, then retry. Hack never stops containers for an {}.",
                    selection_line(self.client, None),
                    self.purpose
                ),
            )
            .detail(json!({"running":running})));
        }
        reach.complete(
            self.purpose,
            false,
            if self.purpose == "export" {
                "nothing was published."
            } else {
                "nothing was marked complete."
            },
        )
    }
    pub fn finish(&mut self, targets: &[Target], created: &[String], note: &str) -> Answer<()> {
        let events = self.events()?;
        let reach = self.inspect_running(targets, events.starts)?;
        let mut mounts = Vec::new();
        let mut seen = HashSet::new();
        let mut ids = BTreeSet::new();
        let by_name = |name: &str| {
            targets
                .iter()
                .find(|t| t.name == name)
                .map(|t| t.key.to_string())
        };
        let direct = events
            .mounts
            .into_iter()
            .filter_map(|(name, id)| Some((by_name(&name)?, id)));
        for (key, id) in direct.chain(reach.mounts.iter().cloned()) {
            if seen.insert((key.clone(), id.clone())) {
                ids.insert(id.clone());
                mounts.push(json!({"volume":key,"container":id}));
            }
        }
        if !mounts.is_empty() {
            let ids = ids.into_iter().collect::<Vec<_>>().join(", ");
            return Err(Failure::new("E_PROJECT_RUNNING",format!("Another container ({ids}) mounted a volume during the {}, so the result may be inconsistent: {note} Make sure nothing uses the project's volumes (`{}`), then retry.",self.purpose,selection_line(self.client,None))).detail(json!({"mounts":mounts})));
        }
        reach.complete(self.purpose, true, &format!("{}.", self.incomplete()))?;
        let mut own = created.iter().collect::<HashSet<_>>();
        let mut changes = BTreeSet::new();
        for (name, create) in events.changes {
            if create && own.remove(&name) {
                continue;
            }
            if let Some(key) = by_name(&name) {
                changes.insert(key);
            }
        }
        if let Some(first) = changes.first() {
            let keys = changes.iter().cloned().collect::<Vec<_>>().join(", ");
            return Err(volumes::changed(
                first,
                format!(
                    "The volume for {keys} was removed or created again while it was in use (Docker reported it), so what was read may not be its data; {note} Make sure nothing removes or recreates the project's volumes, then retry."
                ),
            ));
        }
        self.current()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlap_uses_path_components_on_the_engine() {
        for s in ["/", "/v", "//v/db/", "/v/db/pg", "/v/a/../db"] {
            assert!(overlaps(s, "/v/db"));
        }
        for s in ["", "/v/db-old", "/var/data"] {
            assert!(!overlaps(s, "/v/db"));
        }
    }
    #[test]
    fn different_backing_requires_proof_of_the_requested_root() {
        let target = Target {
            key: "db",
            name: "owned",
            path: "/v/db",
        };
        let paths = ["/storage".to_owned()];
        let mut value = json!({"roots":{"0":archive::hash("/other")},"results":{"0":[]}});
        let owned = [&target];
        assert!(
            proof(&value.to_string(), &paths, &owned)
                .unwrap()
                .is_empty()
        );
        value["roots"]["0"] = json!(archive::hash("/storage"));
        assert!(
            proof(&value.to_string(), &paths, &owned)
                .unwrap()
                .contains_key("/storage")
        );
        value["results"]["0"] = json!(["00"]);
        assert!(proof(&value.to_string(), &paths, &owned).is_none());
    }
}
