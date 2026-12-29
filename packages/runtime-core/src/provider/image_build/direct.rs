//! Build admitted services in a disposable, offline VM. A running
//! project can only reuse the exact outputs selected before its first boot.
mod worker;

use super::{
    BuildBase, BuildRequest, Inputs, Policy, acquire_bases, context, fingerprint, hex64, image_id,
    select_build_base, sha256_hex,
};
use crate::{
    Candidate, CandidateError,
    provider::{
        direct_vmm::DirectVmmRuntime, image_policy::ImagePolicy, setup::oci_builder, state,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};

pub(in crate::provider) const PLACEHOLDER: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn invalid() -> CandidateError {
    CandidateError::new(
        "direct_build_changed",
        "Cannot verify the Direct VM build inputs or saved image. Stop the project with hack down before changing its build.",
    )
}

fn hash(value: &impl Serialize) -> Result<String, CandidateError> {
    Ok(sha256_hex(
        &serde_json::to_vec(value).map_err(|_| invalid())?,
    ))
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::provider) struct Spec {
    context: String,
    dockerfile: String,
    target: Option<String>,
    args: BTreeMap<String, String>,
    policy: Policy,
}

impl Spec {
    #[cfg(feature = "native-config-plan")]
    pub(in crate::provider) fn authored(
        build: &crate::project::native::builds::DirectBuild,
        policy: Policy,
    ) -> Self {
        Self {
            context: build.source.context.clone(),
            dockerfile: build.source.dockerfile.clone(),
            target: build.source.target.clone(),
            args: BTreeMap::new(),
            policy: if build.force { Policy::Rebuild } else { policy },
        }
    }

    fn capture(&self, project: &Path, branch: Option<&str>) -> Result<Inputs, CandidateError> {
        if !self.args.is_empty()
            || Path::new(&self.context).is_absolute()
            || Path::new(&self.dockerfile).is_absolute()
        {
            return Err(invalid());
        }
        fingerprint(
            BuildRequest {
                version: 1,
                project_root: project.into(),
                branch: branch.map(str::to_owned),
                context: self.context.clone(),
                dockerfile: self.dockerfile.clone(),
                target: self.target.clone(),
                args: BTreeMap::new(),
                policy: self.policy,
                timeout_seconds: None,
                image_policy_args: Vec::new(),
                image_tag_mode: Default::default(),
                command_base_pins: BTreeMap::new(),
                share_command_base_pins: false,
            },
            None,
            context::Bounds::DIRECT,
        )
    }
}

#[derive(Default)]
pub(in crate::provider) struct Builds {
    project: PathBuf,
    branch: Option<String>,
    // Keep just the key during selection, not every file of every context.
    requests: BTreeMap<String, (Spec, String)>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    key: String,
    bases: String,
    config: String,
    manifest: String,
}

impl Receipt {
    fn read(file: &Path, key: &str) -> Result<Option<Self>, CandidateError> {
        match file.symlink_metadata() {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(invalid()),
        }
        let receipt: Self = state::read_bounded(file, 1024)?;
        if receipt.key != key
            || !hex64(&receipt.bases)
            || !image_id(&receipt.config)
            || !image_id(&receipt.manifest)
            || receipt.config == PLACEHOLDER
        {
            return Err(invalid());
        }
        Ok(Some(receipt))
    }

    fn reuse(&self, mode: Policy, bases: Option<&str>) -> bool {
        mode == Policy::Missing && bases.is_none_or(|current| current == self.bases)
    }
}

/// A build key can outlive its project and be reused by another checkout.
pub(in crate::provider) fn retain_outputs(
    candidate: &Candidate,
    pins: &mut std::collections::BTreeSet<String>,
) -> Result<(), CandidateError> {
    let root = candidate.state_root.join("artifacts/direct-builds");
    crate::reject_aliased_state(&root)?;
    if !root.try_exists().map_err(state::io)? {
        return Ok(());
    }
    state::check_private_directory(&root)?;
    for entry in std::fs::read_dir(root).map_err(state::io)? {
        let entry = entry.map_err(state::io)?;
        let key = entry.file_name().into_string().map_err(|_| invalid())?;
        if !hex64(&key) {
            return Err(invalid());
        }
        state::check_private_directory(&entry.path())?;
        if entry
            .path()
            .join("image.pending")
            .try_exists()
            .map_err(state::io)?
        {
            return Err(invalid());
        }
        if let Some(receipt) = Receipt::read(&entry.path().join("image.json"), &key)? {
            pins.insert(receipt.config);
        }
    }
    Ok(())
}

#[derive(Default)]
pub(in crate::provider) struct Resolved {
    selected: BTreeMap<String, Receipt>,
}

impl Resolved {
    pub(in crate::provider) fn image(&self, service: &str) -> Option<&str> {
        self.selected.get(service).map(|v| v.config.as_str())
    }

    pub(in crate::provider) fn execution(
        &self,
        original: String,
    ) -> Result<String, CandidateError> {
        if self.selected.is_empty() {
            return Ok(original);
        }
        hash(&("direct-oci-execution-v1", original, &self.selected))
    }
}

impl Builds {
    pub(in crate::provider) fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }

    pub(in crate::provider) fn admit(
        project: &Path,
        branch: Option<&str>,
        specs: Option<&BTreeMap<String, Spec>>,
    ) -> Result<Option<Self>, CandidateError> {
        let Some(specs) = specs else {
            return Ok(Some(Self::default()));
        };
        let mut requests = BTreeMap::new();
        for (name, spec) in specs {
            if !spec.args.is_empty() {
                return Ok(None);
            }
            // Only the tighter Direct size limit is an engine selection.
            // Keep all path, parser and traversal refusals, and let the
            // pool enforce its own byte bound for a new project.
            let inputs = match spec.capture(project, branch) {
                Err(e) if e.code == "direct_build_context_limit" => return Ok(None),
                result => result?,
            };
            if inputs.images.len() > 32 {
                return Ok(None);
            }
            requests.insert(name.clone(), (spec.clone(), inputs.key));
        }
        Ok(Some(Self {
            project: project.into(),
            branch: branch.map(str::to_owned),
            requests,
        }))
    }

    fn current(&self, spec: &Spec, expected: &str) -> Result<Inputs, CandidateError> {
        let now = spec.capture(&self.project, self.branch.as_deref())?;
        if now.key != expected {
            return Err(invalid());
        }
        Ok(now)
    }

    pub(in crate::provider) fn verify(&self) -> Result<(), CandidateError> {
        for (spec, key) in self.requests.values() {
            self.current(spec, key)?;
        }
        Ok(())
    }

    pub(in crate::provider) fn resolve(
        &self,
        candidate: &Candidate,
        runtime: &DirectVmmRuntime,
        policy: &ImagePolicy,
        live: bool,
        deadline: Instant,
    ) -> Result<Resolved, CandidateError> {
        let mut result = Resolved::default();
        if self.requests.is_empty() {
            return Ok(result);
        }
        let mut batch = Batch {
            candidate,
            runtime,
            policy: policy.clone(),
            live,
            deadline,
            pins: BTreeMap::new(),
            archive: oci_builder::pin()?.archive_sha256,
        };
        batch.policy.build_deadline = Some(deadline);
        let mut outputs = BTreeMap::new();
        for (name, (spec, expected)) in &self.requests {
            if Instant::now() >= deadline {
                return Err(super::late_stop(false));
            }
            let input = self.current(spec, expected)?;
            let key = hash(&("direct-oci-build-v1", &batch.archive, expected))?;
            let output = match outputs.entry(key.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(batch.resolve(&key, &input)?)
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    if entry.get().0 != spec.policy {
                        return Err(invalid());
                    }
                    entry.into_mut()
                }
            };
            result.selected.insert(name.clone(), output.1.clone());
        }
        Ok(result)
    }
}

struct Batch<'a> {
    candidate: &'a Candidate,
    runtime: &'a DirectVmmRuntime,
    policy: ImagePolicy,
    live: bool,
    deadline: Instant,
    pins: BTreeMap<String, String>,
    archive: String,
}

impl Batch<'_> {
    fn bases(&mut self, input: &Inputs) -> Result<BTreeMap<String, BuildBase>, CandidateError> {
        let selected = acquire_bases(
            input,
            &self.pins,
            self.policy.clone(),
            |reference, policy| select_build_base(self.candidate, reference, policy, None),
            self.deadline,
        )?;
        self.pins.extend(selected.selections);
        Ok(selected.selected)
    }

    fn resolve(&mut self, key: &str, input: &Inputs) -> Result<(Policy, Receipt), CandidateError> {
        let directory = self
            .candidate
            .state_root
            .join("artifacts/direct-builds")
            .join(key);
        let file = directory.join("image.json");
        // A live operation cannot pull a newer base, rebuild, or replace its
        // receipt. The persisted execution also binds the original outputs.
        if self.live {
            state::check_private_directory(&directory).map_err(|_| invalid())?;
            let prior = Receipt::read(&file, key)?
                .filter(|p| p.reuse(input.policy, None))
                .ok_or_else(invalid)?;
            return Ok((input.policy, prior));
        }
        state::private_directory(&directory)?;
        let _lock = state::Lock::acquire_until(&directory, self.deadline)?;
        let bases = self.bases(input)?;
        let digest = hash(&bases)?;
        if let Some(prior) = Receipt::read(&file, key)?
            && prior.reuse(input.policy, Some(&digest))
            && crate::provider::direct_project::images::projection_present(
                self.candidate,
                self.runtime.image_store(),
                &prior.config,
            )?
        {
            return Ok((input.policy, prior));
        }
        let (config, manifest) = worker::build(self, input, &bases, &directory)?;
        let receipt = Receipt {
            key: key.into(),
            bases: digest,
            config,
            manifest,
        };
        state::write(&file, &receipt)?;
        Ok((input.policy, receipt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{direct_vmm::ImageStoreCli, vm_backend::HackVmmBackend};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        time::Duration,
    };

    fn request() -> Spec {
        Spec {
            context: "api".into(),
            dockerfile: "Dockerfile".into(),
            target: None,
            args: BTreeMap::new(),
            policy: Policy::Missing,
        }
    }

    #[test]
    fn selected_source_must_stay_fresh_and_live_reuse_never_fetches_or_rebuilds() {
        let root = crate::private_test_root(
            &std::env::temp_dir().canonicalize().unwrap(),
            "direct-build",
        );
        let project = root.join("project");
        let api = project.join("api");
        state::private_directory(&api).unwrap();
        let candidate = Candidate::discover(&root).unwrap();
        fs::write(
            api.join("Dockerfile"),
            "FROM alpine:3.20\nCOPY source /source\n",
        )
        .unwrap();
        fs::write(api.join(".dockerignore"), "ignore-me\n").unwrap();
        fs::write(api.join("source"), "hello").unwrap();
        let specs = BTreeMap::from([("api".into(), request()), ("other".into(), request())]);
        let builds = Builds::admit(&project, None, Some(&specs))
            .unwrap()
            .unwrap();
        fs::write(api.join("ignore-me"), "ignored").unwrap();
        builds.verify().unwrap();
        assert!(!candidate.state_root.exists());
        let spec = request();
        let inputs = spec.capture(&project, None).unwrap();
        let key = hash(&(
            "direct-oci-build-v1",
            oci_builder::pin().unwrap().archive_sha256,
            &inputs.key,
        ))
        .unwrap();
        let dir = candidate
            .state_root
            .join("artifacts/direct-builds")
            .join(&key);
        let path = dir.join("image.json");
        // The live path only reads the selection. Neither tool can actually run.
        let stub = root.join("unusable-vmm");
        fs::write(&stub, b"").unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = DirectVmmRuntime::from_parts(
            HackVmmBackend::from_paths(stub, None).unwrap(),
            ImageStoreCli::from_binary(root.join("absent")),
        );
        let resolve = |selected: &Builds| {
            selected.resolve(
                &candidate,
                &runtime,
                &ImagePolicy::default(),
                true,
                Instant::now() + Duration::from_secs(3),
            )
        };
        assert!(resolve(&builds).is_err());
        assert!(!dir.exists());
        state::private_directory(&dir).unwrap();
        let mut receipt = Receipt {
            key: key.clone(),
            bases: "b".repeat(64),
            config: format!("sha256:{}", "a".repeat(64)),
            manifest: format!("sha256:{}", "d".repeat(64)),
        };
        state::write(&path, &receipt).unwrap();
        let result = resolve(&builds).unwrap();
        assert_eq!(result.image("api"), Some(receipt.config.as_str()));
        assert_eq!(result.image("other"), result.image("api"));
        assert!(receipt.reuse(Policy::Missing, Some(&receipt.bases)));
        assert!(!receipt.reuse(Policy::Missing, Some(&"e".repeat(64))));
        assert!(!receipt.reuse(Policy::Rebuild, None));
        let execution = result.execution("initial".into()).unwrap();
        let mut rebuild = request();
        rebuild.policy = Policy::Rebuild;
        let alternate = BTreeMap::from([("api".into(), rebuild)]);
        let forced = Builds::admit(&project, None, Some(&alternate))
            .unwrap()
            .unwrap();
        assert!(resolve(&forced).is_err());
        assert_eq!(
            resolve(&builds)
                .unwrap()
                .execution("initial".into())
                .unwrap(),
            execution
        );
        receipt.manifest = format!("sha256:{}", "f".repeat(64));
        state::write(&path, &receipt).unwrap();
        assert_ne!(
            resolve(&builds)
                .unwrap()
                .execution("initial".into())
                .unwrap(),
            execution
        );
        fs::write(api.join("source"), "world").unwrap();
        assert!(builds.verify().is_err());
        assert!(resolve(&builds).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn build_receipt_never_accepts_a_placeholder_foreign_key_or_unsafe_file() {
        let root = crate::private_test_root(
            &std::env::temp_dir().canonicalize().unwrap(),
            "direct-receipt",
        );
        let file = root.join("image.json");
        let key = "1".repeat(64);
        let mut record = Receipt {
            key: key.clone(),
            bases: "2".repeat(64),
            config: PLACEHOLDER.into(),
            manifest: format!("sha256:{}", "3".repeat(64)),
        };
        assert!(Receipt::read(&file, &key).unwrap().is_none());
        state::write(&file, &record).unwrap();
        assert!(Receipt::read(&file, &key).is_err());
        record.config = format!("sha256:{}", "4".repeat(64));
        state::write(&file, &record).unwrap();
        assert!(Receipt::read(&file, &key).unwrap().is_some());
        assert!(Receipt::read(&file, &"5".repeat(64)).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Receipt::read(&file, &key).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let alias = root.join("alias");
        symlink(&file, &alias).unwrap();
        assert!(Receipt::read(&alias, &key).is_err());
        fs::hard_link(&file, root.join("extra")).unwrap();
        assert!(Receipt::read(&file, &key).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
