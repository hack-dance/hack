//! The launcher and worker separately read the checkout grant and image
//! policy. The worker alone may acquire a VM or images, under admission.
use super::*;
use crate::{
    config::images,
    native::boot::{Creation, PoolBoot},
    process::Task,
};
use hack_config_compiler::model::Mount;
use hack_runtime_core::project::native::ImagePins;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const CREATE: &str = "The native runtime has no VM yet; creating and starting it for this project. The first start takes longer.";
const BOOT: &str = "The native runtime is not running; starting it for this project.";
const RECOVER: &str = "The native runtime's provider had exited while its record still said running; it was recovered with data kept, and this command continues.";
const IMAGE_LIMIT: Duration = Duration::from_secs(600);
const VM_LIMIT: Duration = Duration::from_secs(300);
const PIN_BYTES: usize = 256 * 1024;

// Only a confirmed pool refusal before any image request is actionable.
// An absent reply remains ambiguous and must not trigger another start.
pub(super) type Attempt<T> = Option<Result<T, native::admission::Refused>>;

pub(super) fn refused(
    peer: &mut UnixStream,
    held: Admission,
    refusal: native::admission::Refused,
) -> Option<()> {
    held.release()?;
    let by = Instant::now() + Duration::from_secs(1);
    let data = refusal.encode()?;
    peer.write_all(b"F").ok()?;
    frame::write_by(peer, &data, native::admission::LIMIT, by).ok()
}

fn refusal(peer: &mut UnixStream, by: Instant) -> Option<native::admission::Refused> {
    let by = by.min(Instant::now() + Duration::from_secs(1));
    let bytes = frame::read_by(peer, by, native::admission::LIMIT).ok()?;
    native::admission::Refused::decode(&bytes)
}

#[derive(Serialize, PartialEq, Eq)]
pub(super) struct Dependencies {
    create: Vec<String>,
    #[serde(skip_serializing_if = "PoolBoot::is_empty")]
    boot: PoolBoot,
    images: images::Acquisitions,
}

fn create_args(root: &Path, source: bool, choice: Creation) -> Option<Vec<String>> {
    let Creation {
        shared,
        approved,
        base,
    } = choice;
    let mut args: Vec<String> = ["runtime", "up", "--profile", "development"]
        .map(str::to_owned)
        .into();
    if source && shared {
        args.extend(["--project-share", root.to_str()?, "--unfiltered-source"].map(str::to_owned));
    }
    args.extend(
        [
            "--minimum-bridge-sockets",
            "16",
            "--minimum-dependency-sockets",
            "8",
        ]
        .map(str::to_owned),
    );
    if approved.is_empty() {
        args.push("--internet".into());
    }
    for host in approved {
        args.extend(["--allow-host".into(), host]);
    }
    args.extend(base);
    args.push("--json".into());
    Some(args)
}

impl Dependencies {
    pub(super) fn read(
        project: &Project,
        draft: &environment::Draft,
        cmd: &Invocation,
    ) -> Option<Self> {
        let plan = &draft.plan.plan;
        let machine = native::machine::record(&project.root, &plan.name)?.unwrap_or(Value::Null);
        let source = plan
            .services
            .values()
            .chain(plan.jobs.values())
            .any(|member| {
                member
                    .mounts
                    .iter()
                    .any(|m| matches!(m, Mount::Source { .. }))
            });
        let create = create_args(&project.root, source, Creation::read(&machine)?)?;
        let mut images = images::acquisitions(plan)?;
        for (flag, value) in [("refresh-images", "refresh"), ("offline", "offline")] {
            if cmd.flag(flag) {
                images
                    .flags
                    .extend(["--image-tag-mode".into(), value.into()]);
            }
        }
        Some(Self {
            create,
            boot: PoolBoot::read().ok()?,
            images,
        })
    }

    pub(super) fn identity(&self) -> Option<[u8; 32]> {
        Some(Sha256::digest(serde_json::to_vec(self).ok()?).into())
    }
    fn resolve(&self, mut ensure: impl FnMut(&str) -> Option<Value>) -> Option<ImagePins> {
        let mut pins = ImagePins::new();
        let mut seen = BTreeMap::<&str, String>::new();
        for (reference, canonical) in &self.images.references {
            let id = if let Some(id) = seen.get(canonical.as_str()) {
                id.clone()
            } else {
                let image = ensure(reference)?;
                let id = image["image_id"].as_str()?;
                if !images::content_id(id) || image["platform"] != "linux/arm64" {
                    return None;
                }
                seen.insert(canonical, id.into());
                id.to_owned()
            };
            pins.insert(reference.clone(), id);
        }
        Some(pins)
    }
    fn matches(&self, pins: &ImagePins) -> bool {
        let mut ids = BTreeMap::new();
        pins.keys().eq(self.images.references.keys())
            && pins.iter().all(|(reference, id)| {
                let canonical = &self.images.references[reference];
                images::content_id(id) && ids.insert(canonical, id).is_none_or(|prev| prev == id)
            })
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Phase {
    Running,
    New,
    Stopped,
    Exited,
}
fn phase(name: &str, alive: Option<bool>) -> Option<Phase> {
    match (name, alive) {
        ("running", Some(true)) => Some(Phase::Running),
        (_, Some(true)) => None,
        ("uninitialized", _) => Some(Phase::New),
        (
            "stopped"
            | "stopped-before-engine"
            | "stopped-after-engine-failure"
            | "recovered-unclean"
            | "failed-boot-stopped",
            _,
        ) => Some(Phase::Stopped),
        ("process-exited", Some(false)) => Some(Phase::Exited),
        _ => None,
    }
}

impl Context<'_> {
    fn query(&self) -> Option<Phase> {
        let home = self.candidate.checkout.clone();
        let exe = self.candidate.executable.clone();
        bounded_read(self.signal, Duration::from_secs(30), move || {
            let mut candidate = Candidate::discover_installed(&home).ok()?;
            candidate.executable = exe;
            let status = provider::status(&candidate).ok()?;
            phase(&status.phase, status.process_alive)
        })?
    }

    fn request(
        &self,
        args: &[String],
        limit: Duration,
        valid: &impl Fn() -> Option<()>,
    ) -> Attempt<Value> {
        let mut cmd =
            native::runtime_command(&self.candidate.executable, &self.candidate.checkout, args)
                .ok()?;
        cmd.current_dir(&self.project.root);
        self.policy.boot.apply(&mut cmd, args);
        valid()?;
        let output = Task::capture(&mut cmd, &[], self.signal, limit).ok()?;
        valid()?;
        request_result(args, &output)
    }

    /// VM boot and image downloads have their own bounds. Never relax
    /// the delivery deadline of a prepared value while waiting for them.
    pub(super) fn acquire(
        &self,
        peer: &mut UnixStream,
        held: &Admission,
        binary: &RuntimeFile,
    ) -> Attempt<(ImagePins, Instant)> {
        let guard = peer.try_clone().ok()?;
        let valid = || {
            self.check_policy(binary)?;
            held.check()?;
            waiting(&guard).then_some(())
        };
        valid()?;
        let remaining = self.deadline.checked_duration_since(Instant::now())?;
        peer.write_all(b"S").ok()?;
        provider::cancel_memory_return_for_start(self.candidate);
        let phase = self.query()?;
        if phase != Phase::Running {
            let create = phase == Phase::New;
            peer.write_all(if create { b"C" } else { b"B" }).ok()?;
            if phase == Phase::Exited {
                if self.query()? != Phase::Exited {
                    return None;
                }
                let recovered = self
                    .request(
                        &["runtime", "recover", "--json"].map(str::to_owned),
                        Duration::from_secs(120),
                        &valid,
                    )?
                    .ok()?;
                if self::phase(
                    recovered["phase"].as_str()?,
                    recovered["process_alive"].as_bool(),
                )? != Phase::Stopped
                {
                    return None;
                }
                peer.write_all(b"E").ok()?;
            }
            let up = ["runtime", "up", "--json"].map(str::to_owned);
            if let Err(refused) = self.request(
                if create { &self.policy.create } else { &up },
                VM_LIMIT,
                &valid,
            )? {
                return Some(Err(refused));
            }
            if self.query()? != Phase::Running {
                return None;
            }
        }
        let pins = self.policy.resolve(|reference| {
            peer.write_all(b"I").ok()?;
            let mut args = Vec::from(
                [
                    "runtime",
                    "ensure-image",
                    "--reference",
                    reference,
                    "--json",
                ]
                .map(str::to_owned),
            );
            args.extend(self.policy.images.flags.iter().cloned());
            self.request(&args, IMAGE_LIMIT, &valid)?.ok()
        })?;
        valid()?;
        let deadline = Instant::now() + remaining;
        peer.write_all(b"D").ok()?;
        frame::write_by(peer, &serde_json::to_vec(&pins).ok()?, PIN_BYTES, deadline).ok()?;
        Some(Ok((pins, deadline)))
    }

    pub(super) fn resolutions(&self, peer: &mut UnixStream) -> Attempt<(ImagePins, Instant)> {
        let remaining = match progress(
            peer,
            self.deadline,
            self.signal,
            self.policy.images.references.len(),
            |notice| {
                (output::stream::line(io::stderr(), notice, self.signal).ok()? == ExitCode::SUCCESS)
                    .then_some(())
            },
        )? {
            Ok(remaining) => remaining,
            Err(refused) => return Some(Err(refused)),
        };
        let deadline = Instant::now() + remaining;
        let pins: ImagePins =
            serde_json::from_slice(&frame::read_by(peer, deadline, PIN_BYTES).ok()?).ok()?;
        self.policy.matches(&pins).then_some(Ok((pins, deadline)))
    }
}

fn request_result(args: &[String], output: &std::process::Output) -> Attempt<Value> {
    if !output.status.success() {
        if !matches!(args, [group, action, ..] if group=="runtime" && action=="up") {
            return None;
        }
        return Some(Err(native::admission::Refused::from_boot(output)?));
    }
    Some(Ok(serde_json::from_slice(&output.stdout).ok()?))
}

/// After S, only B (booting an existing VM) can report recovery. Neither
/// creating a new VM nor fetching an image can produce that notice.
fn progress(
    peer: &mut UnixStream,
    deadline: Instant,
    signal: &AtomicUsize,
    image_limit: usize,
    mut announce: impl FnMut(&str) -> Option<()>,
) -> Attempt<Duration> {
    receive(peer, b'S', deadline, signal)?;
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let mut boot = None;
    let mut recovered = false;
    let mut requests = 0;
    let mut by = Instant::now() + Duration::from_secs(40);
    loop {
        let notice = match next(peer, by, signal)? {
            b'D' => break,
            b'F' if boot.is_some() && requests == 0 => return Some(Err(refusal(peer, by)?)),
            b'I' if requests < image_limit => {
                requests += 1;
                by = Instant::now() + IMAGE_LIMIT + Duration::from_secs(15);
                continue;
            }
            byte @ (b'C' | b'B') if boot.is_none() && requests == 0 => {
                boot = Some(byte);
                by = Instant::now() + VM_LIMIT + Duration::from_secs(225);
                if byte == b'C' { CREATE } else { BOOT }
            }
            b'E' if boot == Some(b'B') && !recovered && requests == 0 => {
                recovered = true;
                RECOVER
            }
            _ => return None,
        };
        announce(notice)?;
    }
    Some(Ok(remaining))
}

#[cfg(test)]
mod protocol;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn args(shared: bool, doc: Value, vars: &[(&str, &str)]) -> Option<Vec<String>> {
        let choice = Creation::resolve(&doc, |name| {
            Some(
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, value)| (*value).to_owned()),
            )
        })?;
        create_args(Path::new("/project"), shared, choice)
    }
    #[test]
    fn only_a_selected_source_and_an_explicit_checkout_grant_add_a_share() {
        let doc = json!({"sharedSource":true,"allowHosts":["b.example.org","a.example.org"],
            "preparedBase":{"mode":"prefer","store":"/private/bases"}});
        let expected = [
            "runtime",
            "up",
            "--profile",
            "development",
            "--project-share",
            "/project",
            "--unfiltered-source",
            "--minimum-bridge-sockets",
            "16",
            "--minimum-dependency-sockets",
            "8",
            "--allow-host",
            "a.example.org",
            "--allow-host",
            "b.example.org",
            "--prepared-base",
            "prefer",
            "--prepared-base-store",
            "/private/bases",
            "--json",
        ];
        assert_eq!(args(true, doc.clone(), &[]).unwrap(), expected);
        for variant in [
            args(false, doc.clone(), &[]),
            args(true, doc.clone(), &[("HACK_NATIVE_SHARED_SOURCE", "0")]),
            args(true, Value::Null, &[]),
        ] {
            assert!(
                !variant.unwrap().iter().any(|v| v == "--project-share"
                    || v == "--unfiltered-source"
                    || v == "/project")
            );
        }
        let override_env = args(
            true,
            doc,
            &[
                ("HACK_NATIVE_ALLOW_HOSTS", "only.example.org"),
                ("HACK_NATIVE_PREPARED_BASE", "off"),
            ],
        )
        .unwrap();
        assert!(
            override_env
                .ends_with(&["--allow-host", "only.example.org", "--json"].map(str::to_owned))
        );
        assert!(
            !override_env
                .iter()
                .any(|v| v == "--internet" || v == "--prepared-base" || v == "b.example.org")
        );
        let normal = args(false, Value::Null, &[]).unwrap();
        assert!(normal.ends_with(&["--internet", "--json"].map(str::to_owned)));
    }

    #[test]
    fn an_invalid_host_or_base_never_becomes_default_internet_or_default_disk() {
        for value in [
            json!({"sharedSource":1}),
            json!({"allowHosts":["192.0.2.3"]}),
            json!({"allowHosts":[null]}),
            json!({"allowHosts":["one.example.org","one.example.org"]}),
            json!({"allowHosts":["x.local"]}),
            json!({"preparedBase":{"mode":"off","store":"/base"}}),
            json!({"preparedBase":{"mode":"prefer","store":null}}),
            json!({"preparedBase":{"mode":"require","other":"value"}}),
        ] {
            assert!(
                args(
                    true,
                    value,
                    &[
                        ("HACK_NATIVE_ALLOW_HOSTS", "a.example.org"),
                        ("HACK_NATIVE_PREPARED_BASE", "off")
                    ]
                )
                .is_none()
            );
        }
        for value in [
            "",
            "LOCALHOST",
            "*.example.org",
            "a.example.org,",
            "a.example.org, a.example.org",
        ] {
            assert!(args(false, Value::Null, &[("HACK_NATIVE_ALLOW_HOSTS", value)]).is_none());
        }
        assert!(
            args(
                false,
                Value::Null,
                &[("HACK_NATIVE_PREPARED_BASE_STORE", "/private/bases")]
            )
            .is_none()
        );
        assert!(
            args(
                false,
                Value::Null,
                &[
                    ("HACK_NATIVE_PREPARED_BASE", "require"),
                    ("HACK_NATIVE_PREPARED_BASE_STORE", "relative")
                ]
            )
            .is_none()
        );
    }

    #[test]
    fn transitions_and_ambiguous_vm_states_do_not_authorize_a_boot() {
        for phase_name in ["starting", "stopping", "unknown", "running", ""] {
            assert_eq!(phase(phase_name, Some(false)), None);
        }
        for phase_name in ["stopped", "uninitialized", "process-exited"] {
            assert_eq!(phase(phase_name, Some(true)), None);
        }
        assert_eq!(phase("running", Some(true)), Some(Phase::Running));
        assert_eq!(phase("process-exited", Some(false)), Some(Phase::Exited));
        assert_eq!(phase("stopped", None), Some(Phase::Stopped));
        assert_eq!(phase("uninitialized", Some(false)), Some(Phase::New));
    }

    #[test]
    fn canonical_aliases_are_pulled_once_and_resolve_to_one_native_content_id() {
        let name = "docker.io/library/alpine:3.21";
        let policy = Dependencies {
            create: vec![],
            boot: PoolBoot::default(),
            images: images::Acquisitions {
                flags: vec![],
                references: BTreeMap::from([
                    ("alpine:3.21".into(), name.into()),
                    (name.into(), name.into()),
                    ("redis:7".into(), "docker.io/library/redis:7".into()),
                ]),
            },
        };
        let id = format!("sha256:{}", "a".repeat(64));
        let mut calls = vec![];
        let mut pins = policy
            .resolve(|image| {
                calls.push(image.to_owned());
                Some(json!({"image_id":id,"platform":"linux/arm64"}))
            })
            .unwrap();
        assert_eq!(calls, ["alpine:3.21", "redis:7"]);
        assert!(policy.matches(&pins));
        pins.insert(name.into(), format!("sha256:{}", "b".repeat(64)));
        assert!(!policy.matches(&pins));
        pins.remove(name);
        assert!(!policy.matches(&pins));
        pins.insert("other:1".into(), id.clone());
        assert!(!policy.matches(&pins));
        for invalid in [
            json!({"image_id":"alpine:3.21","platform":"linux/arm64"}),
            json!({"image_id":id,"platform":"linux/amd64"}),
            json!({"image_id":id}),
            json!(null),
        ] {
            let mut attempts = 0;
            assert!(
                policy
                    .resolve(|_| {
                        attempts += 1;
                        Some(invalid.clone())
                    })
                    .is_none()
            );
            assert_eq!(attempts, 1);
        }
    }
}
