//! Explicit native consumption. The provider lease covers admission through the last observation.
use super::*;
use crate::provider::{environment::PendingEnvironment, managed_environment, native_environment};
use std::{cell::Cell, path::Path, time::Instant};

#[cfg(any(target_os = "macos", test))]
mod exec;
#[cfg(any(target_os = "macos", test))]
pub(super) use exec::ExecSelection;
#[cfg(target_os = "macos")]
pub(super) use exec::ServiceExec;
#[cfg(target_os = "macos")]
pub(super) use exec::execute as service_exec;
#[cfg(target_os = "macos")]
pub(super) use exec::interactive as interactive_exec;
#[cfg(target_os = "macos")]
pub(super) use exec::{OWNER_COMMAND_NOT_STARTED, owner_pre_effect_code};
#[cfg(any(target_os = "macos", test))]
mod run;
#[cfg(target_os = "macos")]
pub(super) use run::OWNER_RUN_ENVIRONMENT_UNSUPPORTED;
#[cfg(target_os = "macos")]
pub(super) use run::RunSelection;
#[cfg(target_os = "macos")]
pub(super) use run::ServiceRun;
#[cfg(target_os = "macos")]
pub(super) use run::execute as service_run;
/// Bytes of an exec's or one-off's stdout and stderr past the per-stream output
/// cap, read to the end and dropped (HACK-2759). The kept bytes are the beginning.
/// `lost` is an output whose end the engine socket lost past the kept range: the
/// output is incomplete by an unknown amount, so both counts are zero.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Dropped {
    pub stdout: u64,
    pub stderr: u64,
    pub lost: bool,
}
#[cfg(any(target_os = "macos", test))]
impl Dropped {
    pub(super) fn any(self) -> bool {
        self.lost || self.stdout + self.stderr > 0
    }
}
/// Exit code, bounded stdout/stderr and dropped bytes of one service exec.
#[cfg(any(target_os = "macos", test))]
type ExecCompletion = (i32, Vec<u8>, Vec<u8>, Dropped);
/// A finite exec's wrapped command and the fresh values its launcher reads from
/// that exec's stdin (HACK-2944). Values never enter argv.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(feature = "environment-launcher"), allow(dead_code))]
pub(super) struct PrivateCommand<'a> {
    pub argv: &'a [String],
    pub workdir: Option<&'a str>,
    pub values: &'a BTreeMap<String, String>,
    pub values_deadline: Instant,
}
/// Engine identity, exit code, bounded stdout/stderr and dropped bytes of one reaped one-off.
#[cfg(any(target_os = "macos", test))]
type OneOffCompletion = (String, i32, Vec<u8>, Vec<u8>, Dropped);
/// A one-off's fresh values, which its launcher reads from the one-off's own
/// attached stdin within their delivery deadline (HACK-2948). The values never
/// enter its create config.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(feature = "environment-launcher"), allow(dead_code))]
pub(super) struct PrivateValues<'a> {
    pub values: &'a BTreeMap<String, String>,
    pub deadline: Instant,
}

/// The process a private-delivery member's launcher wraps (HACK-2948): its
/// explicit entrypoint and command, as `image_process::apply_private` made them
/// before `launcher::attach` merged both into one entrypoint. The owner that
/// started the run keeps them in memory for its one-offs; nothing stores them,
/// and a one-off requires the live member to match them exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WrappedProcess {
    entrypoint: Vec<String>,
    cmd: Vec<String>,
}
/// [`WrappedProcess`] by service, for the services started with private delivery.
pub(super) type WrappedProcesses = BTreeMap<String, WrappedProcess>;
impl WrappedProcess {
    fn of(config: &Value) -> Result<Self, CandidateError> {
        let strings = |value: &Value| -> Result<Vec<String>, CandidateError> {
            match value {
                Value::Null => Ok(Vec::new()),
                Value::Array(items) => items
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned).ok_or_else(refused))
                    .collect(),
                _ => Err(refused()),
            }
        };
        Ok(Self {
            entrypoint: strings(&config["Entrypoint"])?,
            cmd: strings(&config["Cmd"])?,
        })
    }
    /// The process of each private service's materialized create config, after
    /// `image_process::apply_private` and before `launcher::attach`.
    fn of_private(
        private: &BTreeSet<String>,
        configs: &BTreeMap<String, Value>,
    ) -> Result<WrappedProcesses, CandidateError> {
        private
            .iter()
            .map(|name| {
                Ok((
                    name.clone(),
                    Self::of(configs.get(name).ok_or_else(refused)?)?,
                ))
            })
            .collect()
    }
    /// Whether the inspected member runs exactly this process behind the
    /// launcher's start entry, as `launcher::attach` writes it.
    #[cfg(any(target_os = "macos", test))]
    fn wraps(&self, observed: &Value) -> bool {
        let expected: Vec<Value> = run::LAUNCHER_TARGETS
            .iter()
            .map(|s| Value::from(*s))
            .chain(
                self.entrypoint
                    .iter()
                    .chain(&self.cmd)
                    .map(|s| Value::from(s.as_str())),
            )
            .collect();
        let cmd = &observed["Config"]["Cmd"];
        observed["Config"]["Entrypoint"].as_array() == Some(&expected)
            && (cmd.is_null() || cmd.as_array().is_some_and(Vec::is_empty))
    }
}

/// Status has no mutation, guest-program or storage-witness capability.
trait ReadBackend {
    fn get(&self, path: &str) -> Result<Value, CandidateError>;
}
impl<B: Backend> ReadBackend for B {
    fn get(&self, path: &str) -> Result<Value, CandidateError> {
        self.request(Method::GET, path, None)
    }
}

trait Backend {
    #[cfg(any(target_os = "macos", test))]
    fn exec(
        &self,
        _id: &str,
        _selected: &ExecSelection,
        _deadline: Instant,
        _fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        Err(refused())
    }
    /// [`Backend::exec`] of an already wrapped command whose values go only to
    /// that exec's own stdin, within their delivery deadline.
    #[cfg(any(target_os = "macos", test))]
    fn exec_private(
        &self,
        _id: &str,
        _command: &PrivateCommand<'_>,
        _deadline: Instant,
        _fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        Err(refused())
    }
    /// Create, start, await, read and remove one named one-off container; the
    /// result carries its engine identity, exit code and bounded binary streams.
    #[cfg(any(target_os = "macos", test))]
    fn one_off(
        &self,
        _name: &str,
        _config: &Value,
        _deadline: Instant,
        _fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        Err(refused())
    }
    /// [`Backend::one_off`] of a stdin-launcher config whose values go only to
    /// that one-off's own attached stdin, within their delivery deadline.
    #[cfg(any(target_os = "macos", test))]
    fn one_off_private(
        &self,
        _name: &str,
        _config: &Value,
        _values: &PrivateValues<'_>,
        _deadline: Instant,
        _fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        Err(refused())
    }
    #[cfg(any(target_os = "macos", test))]
    fn logs(&self, _id: &str, _tail: u16) -> Result<(String, String, bool), CandidateError> {
        Err(refused())
    }
    fn verify_source(&self, receipt: &Receipt, _active: bool) -> Result<(), CandidateError> {
        if receipt.source.is_some() {
            return Err(refused());
        }
        Ok(())
    }
    fn verify_source_until(
        &self,
        receipt: &Receipt,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        managed_environment::remaining_until(deadline)?;
        self.verify_source(receipt, true)?;
        managed_environment::remaining_until(deadline)?;
        Ok(())
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError>;
    fn stage(
        &mut self,
        _pending: PendingEnvironment,
        _binding: native_environment::Binding,
        _config: &mut Value,
    ) -> Result<(), CandidateError> {
        Err(refused())
    }
    fn verify_private(&self, _service: &str) -> Result<(), CandidateError> {
        Ok(())
    }
    fn verify_data(
        &self,
        receipt: &Receipt,
        _deadline: Instant,
        _fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        if receipt.data.is_empty() {
            Ok(())
        } else {
            Err(refused())
        }
    }
    fn stop(
        &self,
        _selected: &[(String, u64)],
        _admitted: &BTreeMap<&str, &str>,
    ) -> Result<(), CandidateError> {
        Err(refused())
    }
    fn stop_timed(
        &self,
        selected: &[(String, u64)],
        admitted: &BTreeMap<&str, &str>,
    ) -> Result<BTreeMap<String, crate::provider::engine::StopTiming>, CandidateError> {
        self.stop(selected, admitted).map(|()| BTreeMap::new())
    }
}
/// Recovery authority must survive every bounded engine call, including failed
/// observations. Losing it stops this attempt before another engine operation.
struct GuardedBackend<'a, B> {
    backend: &'a B,
    guard: Option<&'a dyn Fn() -> Result<(), CandidateError>>,
}
impl<B: Backend> Backend for GuardedBackend<'_, B> {
    #[cfg(any(target_os = "macos", test))]
    fn exec(
        &self,
        id: &str,
        selected: &ExecSelection,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        let check = || {
            check_startup(self.guard)?;
            fresh()
        };
        check()?;
        let result = self.backend.exec(id, selected, deadline, &check);
        check()?;
        result
    }
    #[cfg(any(target_os = "macos", test))]
    fn exec_private(
        &self,
        id: &str,
        command: &PrivateCommand<'_>,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        let check = || {
            check_startup(self.guard)?;
            fresh()
        };
        check()?;
        let result = self.backend.exec_private(id, command, deadline, &check);
        check()?;
        result
    }
    #[cfg(any(target_os = "macos", test))]
    fn one_off(
        &self,
        name: &str,
        config: &Value,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        let check = || {
            check_startup(self.guard)?;
            fresh()
        };
        check()?;
        let result = self.backend.one_off(name, config, deadline, &check);
        check()?;
        result
    }
    #[cfg(any(target_os = "macos", test))]
    fn one_off_private(
        &self,
        name: &str,
        config: &Value,
        values: &PrivateValues<'_>,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        let check = || {
            check_startup(self.guard)?;
            fresh()
        };
        check()?;
        let result = self
            .backend
            .one_off_private(name, config, values, deadline, &check);
        check()?;
        result
    }
    #[cfg(any(target_os = "macos", test))]
    fn logs(&self, id: &str, tail: u16) -> Result<(String, String, bool), CandidateError> {
        check_startup(self.guard)?;
        let result = self.backend.logs(id, tail);
        check_startup(self.guard)?;
        result
    }
    fn verify_source(&self, receipt: &Receipt, active: bool) -> Result<(), CandidateError> {
        check_startup(self.guard)?;
        let result = self.backend.verify_source(receipt, active);
        check_startup(self.guard)?;
        result
    }
    fn verify_source_until(
        &self,
        receipt: &Receipt,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        check_startup(self.guard)?;
        let result = self.backend.verify_source_until(receipt, deadline);
        check_startup(self.guard)?;
        result
    }
    fn verify_data(
        &self,
        receipt: &Receipt,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        let guard = || {
            check_startup(self.guard)?;
            fresh()
        };
        let result = self.backend.verify_data(receipt, deadline, &guard);
        guard()?;
        result
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        check_startup(self.guard)?;
        let result = self.backend.request(method, path, body);
        check_startup(self.guard)?;
        result
    }
    fn stop(
        &self,
        selected: &[(String, u64)],
        admitted: &BTreeMap<&str, &str>,
    ) -> Result<(), CandidateError> {
        check_startup(self.guard)?;
        let result = self.backend.stop(selected, admitted);
        check_startup(self.guard)?;
        result
    }
    fn stop_timed(
        &self,
        selected: &[(String, u64)],
        admitted: &BTreeMap<&str, &str>,
    ) -> Result<BTreeMap<String, crate::provider::engine::StopTiming>, CandidateError> {
        check_startup(self.guard)?;
        let result = self.backend.stop_timed(selected, admitted);
        check_startup(self.guard)?;
        result
    }
}
impl Backend for Engine<'_> {
    #[cfg(any(target_os = "macos", test))]
    fn logs(&self, id: &str, tail: u16) -> Result<(String, String, bool), CandidateError> {
        self.logs_tail(id, tail)
    }
    fn verify_data(
        &self,
        receipt: &Receipt,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        verify_data_using_engine(self, receipt, deadline, fresh)
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        Engine::request(self, method, path, body)
    }
}
struct OwnedBackend<'a> {
    engine: Engine<'a>,
    launcher: Option<String>,
    leases: BTreeMap<String, crate::provider::environment::EnvironmentLease>,
}
impl Backend for OwnedBackend<'_> {
    #[cfg(any(target_os = "macos", test))]
    fn exec(
        &self,
        id: &str,
        selected: &ExecSelection,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        self.engine
            .service_exec_until(
                id,
                &selected.argv,
                selected.workdir.as_deref(),
                deadline,
                fresh,
            )
            .map(|v| {
                let dropped = Dropped {
                    stdout: v.stdout_dropped,
                    stderr: v.stderr_dropped,
                    lost: v.tail_lost,
                };
                (v.exit_code, v.stdout, v.stderr, dropped)
            })
    }
    #[cfg(all(target_os = "macos", feature = "environment-launcher"))]
    fn exec_private(
        &self,
        id: &str,
        command: &PrivateCommand<'_>,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        // The selection is checked before each step until the values are released
        // and, by the guarded caller, after the response.
        self.engine
            .service_exec_private(
                id,
                command.argv,
                command.workdir,
                deadline,
                command.values_deadline,
                command.values,
                fresh,
            )
            .map(|v| {
                let dropped = Dropped {
                    stdout: v.stdout_dropped,
                    stderr: v.stderr_dropped,
                    lost: v.tail_lost,
                };
                (v.exit_code, v.stdout, v.stderr, dropped)
            })
    }
    #[cfg(any(target_os = "macos", test))]
    fn one_off(
        &self,
        name: &str,
        config: &Value,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        self.engine
            .service_one_off_until(name, config, deadline, fresh)
            .map(|v| {
                let dropped = Dropped {
                    stdout: v.stdout_dropped,
                    stderr: v.stderr_dropped,
                    lost: v.tail_lost,
                };
                (v.container, v.exit_code, v.stdout, v.stderr, dropped)
            })
    }
    #[cfg(all(target_os = "macos", feature = "environment-launcher"))]
    fn one_off_private(
        &self,
        name: &str,
        config: &Value,
        values: &PrivateValues<'_>,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        // The selection is checked before each step until the values are released
        // and, by the guarded caller, after the response.
        self.engine
            .service_one_off_private_until(
                name,
                config,
                deadline,
                values.deadline,
                values.values,
                fresh,
            )
            .map(|v| {
                let dropped = Dropped {
                    stdout: v.stdout_dropped,
                    stderr: v.stderr_dropped,
                    lost: v.tail_lost,
                };
                (v.container, v.exit_code, v.stdout, v.stderr, dropped)
            })
    }
    #[cfg(any(target_os = "macos", test))]
    fn logs(&self, id: &str, tail: u16) -> Result<(String, String, bool), CandidateError> {
        self.engine.logs_tail(id, tail)
    }
    fn verify_source(&self, receipt: &Receipt, active: bool) -> Result<(), CandidateError> {
        if let Some(binding) = &receipt.source {
            source::verify(&self.engine, binding, active)?;
        }
        Ok(())
    }
    fn verify_source_until(
        &self,
        receipt: &Receipt,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        if let Some(binding) = &receipt.source {
            source::verify_until(&self.engine, binding, deadline)?;
        }
        managed_environment::remaining_until(deadline)?;
        Ok(())
    }
    fn verify_data(
        &self,
        receipt: &Receipt,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        verify_data_using_engine(&self.engine, receipt, deadline, fresh)
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        self.engine.request(method, path, body)
    }
    fn stage(
        &mut self,
        pending: PendingEnvironment,
        binding: native_environment::Binding,
        config: &mut Value,
    ) -> Result<(), CandidateError> {
        let service = pending.service().to_owned();
        let (uid, gid) = launcher::identity(config)?;
        let lease = pending
            .with_identity(uid, gid)
            .stage_native(self.engine.guest(), binding)?;
        let path = lease.verified_path_with_guest(self.engine.guest(), &service)?;
        self.leases.insert(service, lease);
        launcher::attach(config, &path, self.launcher.as_deref().ok_or_else(refused)?)
    }
    fn verify_private(&self, service: &str) -> Result<(), CandidateError> {
        if let Some(lease) = self.leases.get(service) {
            lease.verified_path_with_guest(self.engine.guest(), service)?;
        }
        Ok(())
    }
    fn stop(
        &self,
        selected: &[(String, u64)],
        admitted: &BTreeMap<&str, &str>,
    ) -> Result<(), CandidateError> {
        self.stop_timed(selected, admitted).map(|_| ())
    }
    fn stop_timed(
        &self,
        selected: &[(String, u64)],
        admitted: &BTreeMap<&str, &str>,
    ) -> Result<BTreeMap<String, crate::provider::engine::StopTiming>, CandidateError> {
        self.engine
            .stop_containers_timed(selected)
            .map_err(|failure| super::super::shutdown::stop_error(failure, admitted))
    }
}

fn verify_prior_data_retirement(
    prior: &Receipt,
    selected: &BTreeMap<String, persistent_data::engine::Reference>,
) -> Result<(), CandidateError> {
    if prior.data.values().any(|reference| {
        selected
            .values()
            .any(|current| current.name() == reference.name())
            && (prior.phase != Phase::Removed || !reference.enrolled())
    }) {
        return Err(refused());
    }
    Ok(())
}

/// Every earlier run of this pool owner, in any boot, that names one of `selected`'s
/// volumes has retired it ([`verify_prior_data_retirement`]). A run of an ended boot
/// (HACK-2715) that still names one keeps it until its own recovery; one that names none
/// of them does not block this start, as it did when only the current boot was readable.
fn prior_data_retired(
    candidate: &Candidate,
    owner: &str,
    boot: &str,
    selected: &BTreeMap<String, persistent_data::engine::Reference>,
) -> Result<(), CandidateError> {
    for run in storage_inventory::runs(&candidate.state_root.join("run/native-graphs"))? {
        let (prior, _, _) = journal::load_any_boot(candidate, &run, owner, boot)?;
        verify_prior_data_retirement(&prior, selected)?;
    }
    Ok(())
}

fn verify_data_using_engine(
    engine: &Engine<'_>,
    receipt: &Receipt,
    deadline: Instant,
    fresh: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if receipt.data.is_empty() {
        return fresh();
    }
    // A lease owns one verifier run. Its exact saved helper can read another
    // owner's data, but never enroll it: every reference still passes owner2,
    // current root/xattr and guest identity checks independently.
    require_data_tool(receipt)?;
    let candidate = engine.guest().candidate();
    let admission = persistent_data::tool::ReceiptAdmission::capture(candidate, receipt)?;
    let fresh = || {
        fresh()?;
        admission.verify()
    };
    let run = engine
        .tool_lifetime()
        .bound_run()?
        .unwrap_or_else(|| receipt.review.scope().run.into());
    let (saved, root) = journal::load(candidate, &run, &receipt.owner, &receipt.boot)?;
    if run == receipt.review.scope().run {
        saved.check_binding(receipt)?;
    }
    let tool = persistent_data::tool::lifecycle::reopen(
        persistent_data::tool::lifecycle::ReopenOptions {
            candidate,
            engine,
            receipt: &saved,
            root: &root,
            deadline,
            fresh: &fresh,
        },
    )?;
    for reference in receipt
        .data
        .values()
        .filter(|reference| reference.enrolled())
    {
        persistent_data::engine::witnessed::verify(
            candidate, engine, &tool, reference, deadline, &fresh,
        )?;
    }
    fresh()
}

fn require_data_tool(receipt: &Receipt) -> Result<(), CandidateError> {
    let tool = receipt.data_tool.as_ref().ok_or_else(refused)?;
    tool.validate()?;
    if !receipt.persistent()
        || receipt.data.is_empty()
        || tool.root.is_none()
        || tool.helper.is_none()
    {
        return Err(refused());
    }
    Ok(())
}

fn reserved_data_admission(current: &Receipt, receipt: &Receipt) -> Result<(), CandidateError> {
    require_data_tool(receipt)?;
    if serde_json::to_vec(current).map_err(|_| refused())?
        != serde_json::to_vec(receipt).map_err(|_| refused())?
        || receipt.phase != Phase::Preparing
        || receipt
            .resources
            .values()
            .any(|resource| resource.id.is_some() || resource.phase != "reserved")
    {
        return Err(refused());
    }
    Ok(())
}

// A new verifier may be installed only after every prior run has known saved
// state. The later reservation pass still proves live workloads and content;
// this read-only pass cannot grant capacity or skip a pending helper call.
fn storage_attempt_preflight(
    candidate: &Candidate,
    owner: &str,
    boot: &str,
) -> Result<Option<PathBuf>, CandidateError> {
    let runs = storage_inventory::runs(&candidate.state_root.join("run/native-graphs"))?;
    let archive = archive_at_limit(candidate, owner, &runs)?;
    for run in runs {
        // A run of an ended boot of this owner (HACK-2715) has saved state nothing can
        // change any more: its guest stopped, and a pending helper call still refuses
        // (`require_idle`). It is never waited on; its volumes stay protected by the
        // prior-data check in `run_guarded`, which refuses a new consumer of any of them.
        let (receipt, root, which) = journal::load_any_boot(candidate, &run, owner, boot)?;
        persistent_data::tool::require_idle(&root)?;
        if which == journal::ReceiptBoot::Ended {
            continue;
        }
        if !matches!(receipt.phase, Phase::ReadyObserved | Phase::Removed) {
            return Err(refused());
        }
        if !receipt.data.is_empty() {
            require_data_tool(&receipt)?;
        }
    }
    Ok(archive)
}

pub(super) fn ownership(
    receipt: &Receipt,
    resource: &Resource,
    value: &Value,
) -> Result<(), CandidateError> {
    let expected = labels(&receipt.owner, &receipt.review, resource);
    let id = value["Id"]
        .as_str()
        .filter(|id| hex(id, 64))
        .ok_or_else(refused)?;
    if resource
        .id
        .as_deref()
        .is_some_and(|expected| expected != id)
        || value["Name"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/')
            != resource.name
        || (resource.kind == Kind::Container
            && value["Image"].as_str() != resource.image.as_deref())
        || (resource.kind == Kind::Network
            && (value["Driver"] != "bridge" || value["Internal"] != !resource.outbound))
    {
        return Err(refused());
    }
    // Labels are checked separately from user process configuration and never authorize adoption.
    let observed_labels = if resource.kind == Kind::Container {
        &value["Config"]["Labels"]
    } else {
        &value["Labels"]
    };
    if !expected
        .as_object()
        .expect("native labels")
        .iter()
        .all(|(key, expected)| observed_labels.get(key) == Some(expected))
    {
        return Err(refused());
    }
    if resource.kind == Kind::Container
        && let Some(binding) = &receipt.source
    {
        binding.verify_container(&resource.key, value)?;
    }
    Ok(())
}

fn inspected<B: ReadBackend>(
    backend: &B,
    receipt: &Receipt,
    resource: &Resource,
) -> Result<Option<Value>, CandidateError> {
    let value = match backend.get(&format!(
        "/v1.53/{}/{}{}",
        resource.kind.collection(),
        resource.id.as_deref().unwrap_or(&resource.name),
        if resource.kind == Kind::Container {
            "/json"
        } else {
            ""
        }
    )) {
        Ok(value) => value,
        Err(error) if error.code == "engine_not_found" => return Ok(None),
        Err(error) => return Err(error),
    };
    ownership(receipt, resource, &value)?;
    Ok(Some(value))
}

fn verify_config(
    receipt: &Receipt,
    service: &str,
    expected: &Value,
    environment: &image_environment::Expected,
    actual: &Value,
) -> Result<(), CandidateError> {
    image_environment::verify(environment, &actual["Config"]["Env"])?;
    for (key, value) in expected.as_object().ok_or_else(refused)? {
        if key == "Env" {
            continue;
        }
        if key == "NetworkingConfig" {
            continue;
        }
        let observed = if key == "HostConfig" {
            &actual["HostConfig"]
        } else {
            &actual["Config"][key]
        };
        let compatible;
        let value = if key == "Healthcheck" {
            compatible = crate::provider::graph::startup_compatible(value, observed);
            &compatible
        } else {
            value
        };
        if mismatch(value, observed, key).is_some() {
            return Err(refused());
        }
    }
    verify_attachment(receipt, service, actual)
}
fn verify_attachment(
    receipt: &Receipt,
    service: &str,
    actual: &Value,
) -> Result<(), CandidateError> {
    verify_data_mounts(receipt, service, actual)?;
    let resource = receipt
        .resources
        .get(&format!("container:{service}"))
        .ok_or_else(refused)?;
    let selected = resource.networks.as_ref().ok_or_else(refused)?;
    let attachments = actual["NetworkSettings"]["Networks"]
        .as_object()
        .ok_or_else(refused)?;
    if attachments.len() != selected.len() {
        return Err(refused());
    }
    for logical in selected {
        let network = receipt
            .resources
            .get(&format!("network:{logical}"))
            .ok_or_else(refused)?;
        let attached = attachments.get(&network.name).ok_or_else(refused)?;
        let observed_id = attached["NetworkID"].as_str();
        let extras = receipt.topology.as_ref().map_or(&[][..], |topology| {
            topology.attachments[service][logical].as_slice()
        });
        let aliases = attached["Aliases"].as_array().ok_or_else(refused)?;
        if network.id.is_none()
            || (observed_id != network.id.as_deref()
                && !(actual["State"]["Running"] != true && observed_id == Some("")))
            || !std::iter::once(service)
                .chain(extras.iter().map(String::as_str))
                .all(|name| aliases.iter().any(|alias| alias == name))
        {
            return Err(refused());
        }
        if receipt.topology.is_some() {
            let expected = std::iter::once(service)
                .chain(extras.iter().map(String::as_str))
                .collect::<BTreeSet<_>>();
            let observed = aliases
                .iter()
                .map(|alias| alias.as_str().ok_or_else(refused))
                .collect::<Result<Vec<_>, _>>()?;
            let short = resource.id.as_deref().and_then(|id| id.get(..12));
            if observed.iter().collect::<BTreeSet<_>>().len() != observed.len()
                || observed.iter().any(|alias| {
                    !expected.contains(alias) && *alias != resource.name && Some(*alias) != short
                })
            {
                return Err(refused());
            }
        }
    }
    Ok(())
}

fn verify_data_mounts(
    receipt: &Receipt,
    service: &str,
    actual: &Value,
) -> Result<(), CandidateError> {
    if receipt.data.is_empty() {
        return Ok(());
    }
    let expected = receipt
        .data_mounts
        .get(service)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mounts = actual["Mounts"].as_array().ok_or_else(refused)?;
    if mounts.len() != expected.len() {
        return Err(refused());
    }
    for selected in expected {
        let reference = receipt
            .data
            .get(&selected.storage)
            .filter(|reference| reference.enrolled())
            .ok_or_else(refused)?;
        let matching = mounts
            .iter()
            .filter(|mount| mount["Destination"] == selected.target)
            .collect::<Vec<_>>();
        if matching.len() != 1 {
            return Err(refused());
        }
        let mount = matching[0];
        if mount["Type"] != "volume"
            || mount["Name"] != reference.name()
            || mount["Source"] != reference.mountpoint()
            || mount["Driver"] != "local"
            || mount["RW"].as_bool() != Some(!selected.read_only)
        {
            return Err(refused());
        }
    }
    Ok(())
}

// A network receipt grants no authority over an unknown endpoint. Recheck all
// members before container effects and require a running container's exact endpoint.
fn project_network<B: ReadBackend>(
    backend: &B,
    receipt: &Receipt,
    logical: &str,
    container: Option<&Value>,
) -> Result<Value, CandidateError> {
    let resource = receipt
        .resources
        .get(&format!("network:{logical}"))
        .ok_or_else(refused)?;
    if resource.id.is_none() || !["created", "remove-intent"].contains(&resource.phase.as_str()) {
        return Err(refused());
    }
    let network = inspected(backend, receipt, resource)?.ok_or_else(refused)?;
    network_members(receipt, logical, &network, container)?;
    Ok(network)
}
fn network_members(
    receipt: &Receipt,
    logical: &str,
    network: &Value,
    container: Option<&Value>,
) -> Result<(), CandidateError> {
    let resource = receipt
        .resources
        .get(&format!("network:{logical}"))
        .ok_or_else(refused)?;
    let members = network["Containers"].as_object().ok_or_else(refused)?;
    for (id, member) in members {
        let owned = receipt
            .resources
            .values()
            .find(|r| {
                r.kind == Kind::Container
                    && r.id.as_deref() == Some(id.as_str())
                    && r.networks
                        .as_ref()
                        .is_some_and(|networks| networks.iter().any(|name| name == logical))
            })
            .ok_or_else(refused)?;
        if member["Name"].as_str() != Some(owned.name.as_str()) {
            return Err(refused());
        }
    }
    if let Some(container) = container.filter(|value| value["State"]["Running"] == true) {
        let id = container["Id"].as_str().ok_or_else(refused)?;
        let selected = receipt
            .resources
            .values()
            .find(|r| r.kind == Kind::Container && r.id.as_deref() == Some(id))
            .ok_or_else(refused)?;
        if !selected
            .networks
            .as_ref()
            .is_some_and(|networks| networks.iter().any(|name| name == logical))
        {
            if members.contains_key(id)
                || container["NetworkSettings"]["Networks"]
                    .get(&resource.name)
                    .is_some()
            {
                return Err(refused());
            }
            return Ok(());
        }
        let attachment = &container["NetworkSettings"]["Networks"][&resource.name];
        let endpoint = attachment["EndpointID"]
            .as_str()
            .filter(|id| hex(id, 64))
            .ok_or_else(refused)?;
        let ip = attachment["IPAddress"].as_str().ok_or_else(refused)?;
        let address = ip.parse::<std::net::Ipv4Addr>().map_err(|_| refused())?;
        let member = members.get(id).ok_or_else(refused)?;
        if address.is_unspecified()
            || address.is_loopback()
            || address.is_multicast()
            || member["EndpointID"].as_str() != Some(endpoint)
            || member["IPv4Address"]
                .as_str()
                .and_then(|value| value.split_once('/'))
                .map(|(ip, _)| ip)
                != Some(ip)
        {
            return Err(refused());
        }
    }
    Ok(())
}
fn network_keys(receipt: &Receipt) -> Vec<String> {
    receipt.topology.as_ref().map_or_else(
        || vec!["default".to_owned()],
        |topology| topology.networks.keys().cloned().collect(),
    )
}
fn project_networks<B: ReadBackend>(
    backend: &B,
    receipt: &Receipt,
    container: Option<&Value>,
) -> Result<(), CandidateError> {
    for logical in network_keys(receipt) {
        project_network(backend, receipt, &logical, container)?;
    }
    Ok(())
}

struct Session<'a, B> {
    candidate: &'a Candidate,
    startup_guard: Option<&'a dyn Fn() -> Result<(), CandidateError>>,
    selected: selection::Selected,
    backend: B,
    root: PathBuf,
    receipt: Receipt,
    configs: BTreeMap<String, Value>,
    expected_environment: BTreeMap<String, image_environment::Expected>,
    environments: BTreeMap<String, PendingEnvironment>,
}
impl<B: Backend> Session<'_, B> {
    fn save(&self) -> Result<(), CandidateError> {
        journal::save(&self.root, &self.receipt)
    }
    fn reserve(&mut self, service: &str, phase: &str) -> Result<(), CandidateError> {
        self.receipt
            .resources
            .get_mut(&format!("container:{service}"))
            .ok_or_else(refused)?
            .phase = phase.into();
        self.save()
    }
    fn prepare_network(&mut self, logical: &str) -> Result<(), CandidateError> {
        self.check_cancelled()?;
        let key = format!("network:{logical}");
        let resource = self
            .receipt
            .resources
            .get(&key)
            .ok_or_else(refused)?
            .clone();
        if resource.phase != "reserved"
            || resource.id.is_some()
            || inspected(&self.backend, &self.receipt, &resource)?.is_some()
        {
            return Err(refused());
        }
        self.receipt
            .resources
            .get_mut(&key)
            .ok_or_else(refused)?
            .phase = "create-intent".into();
        self.save()?;
        self.check_cancelled()?;
        let created = self.backend.request(Method::POST, "/v1.53/networks/create", Some(&json!({"Name":resource.name,"Driver":"bridge","Internal":!resource.outbound,"Labels":labels(&self.receipt.owner, &self.receipt.review, &resource)})))?;
        let id = created["Id"]
            .as_str()
            .filter(|id| hex(id, 64))
            .ok_or_else(refused)?
            .to_owned();
        let network = self.receipt.resources.get_mut(&key).ok_or_else(refused)?;
        network.id = Some(id);
        network.phase = "created".into();
        self.save()?;
        if !project_network(&self.backend, &self.receipt, logical, None)?["Containers"]
            .as_object()
            .is_some_and(|members| members.is_empty())
        {
            return Err(refused());
        }
        Ok(())
    }
}
impl<B: Backend> Driver for Session<'_, B> {
    fn check_cancelled(&self) -> Result<(), CandidateError> {
        check_startup(self.startup_guard)?;
        self.selected.assert_fresh(self.candidate)?;
        self.backend.verify_source(&self.receipt, true)?;
        // Guest source checks can wait. They cannot renew the original authored
        // selection/cancellation/deadline at the create or ready boundary.
        check_startup(self.startup_guard)?;
        self.selected.assert_fresh(self.candidate)?;
        self.backend
            .verify_data(&self.receipt, self.selected.remaining()?, &|| {
                check_startup(self.startup_guard)?;
                self.selected.assert_fresh(self.candidate)
            })?;
        check_startup(self.startup_guard)?;
        self.selected.assert_fresh(self.candidate)
    }
    fn record(&mut self, event: Event<'_>) -> Result<(), CandidateError> {
        match event {
            Event::StartIntent { service } => {
                for logical in network_keys(&self.receipt) {
                    if self.receipt.resources[&format!("network:{logical}")].phase == "reserved" {
                        self.prepare_network(&logical)?;
                    } else {
                        project_network(&self.backend, &self.receipt, &logical, None)?;
                    }
                }
                if self
                    .receipt
                    .resources
                    .get(&format!("container:{service}"))
                    .is_none_or(|resource| resource.phase != "reserved" || resource.id.is_some())
                {
                    return Err(refused());
                }
                self.reserve(service, "create-intent")
            }
            Event::Started { service } => self.reserve(service, "started"),
            Event::StartUncertain { service } => self.reserve(service, "uncertain"),
            Event::Observed {
                service,
                observation,
            } if observation.failed() => {
                self.receipt.failed(service, observation);
                self.save()
            }
            // Native-authored graphs keep their own phases; "all started" has no
            // reader here.
            Event::Observed { .. } | Event::ServiceReady { .. } | Event::AllStarted => Ok(()),
            Event::Ready => {
                self.check_cancelled()?;
                self.receipt.phase = Phase::ReadyObserved;
                self.save()
            }
        }
    }
    fn start(&mut self, service: &str) -> Result<(), CandidateError> {
        self.check_cancelled()?;
        project_networks(&self.backend, &self.receipt, None)?;
        let key = format!("container:{service}");
        let resource = self.receipt.resources[&key].clone();
        if resource.phase != "create-intent"
            || resource.id.is_some()
            || inspected(&self.backend, &self.receipt, &resource)?.is_some()
        {
            return Err(refused());
        }
        if let Some(pending) = self.environments.remove(service) {
            self.check_cancelled()?;
            self.backend.stage(
                pending,
                native_environment::Binding::new(&self.receipt.review, &resource),
                self.configs.get_mut(service).ok_or_else(refused)?,
            )?;
        }
        self.check_cancelled()?;
        self.backend.verify_private(service)?;
        let created = self.backend.request(
            Method::POST,
            &format!("/v1.53/containers/create?name={}", resource.name),
            Some(&self.configs[service]),
        )?;
        let id = created["Id"]
            .as_str()
            .filter(|id| hex(id, 64))
            .ok_or_else(refused)?
            .to_owned();
        self.receipt.resources.get_mut(&key).ok_or_else(refused)?.id = Some(id.clone());
        self.reserve(service, "created")?;
        self.check_cancelled()?;
        let value = inspected(&self.backend, &self.receipt, &self.receipt.resources[&key])?
            .ok_or_else(refused)?;
        verify_config(
            &self.receipt,
            service,
            &self.configs[service],
            &self.expected_environment[service],
            &value,
        )?;
        self.reserve(service, "start-intent")?;
        self.check_cancelled()?;
        self.backend.verify_private(service)?;
        project_networks(&self.backend, &self.receipt, None)?;
        crate::timings::measure(crate::timings::Step::ContainerStart, None, |_| {
            self.backend
                .request(Method::POST, &format!("/v1.53/containers/{id}/start"), None)
        })?;
        self.check_cancelled()?;
        Ok(())
    }
    fn observe(&mut self, service: &str) -> Result<Observation, CandidateError> {
        self.check_cancelled()?;
        self.backend.verify_private(service)?;
        let resource = &self.receipt.resources[&format!("container:{service}")];
        let value = inspected(&self.backend, &self.receipt, resource)?.ok_or_else(refused)?;
        verify_config(
            &self.receipt,
            service,
            &self.configs[service],
            &self.expected_environment[service],
            &value,
        )?;
        project_networks(&self.backend, &self.receipt, Some(&value))?;
        self.check_cancelled()?;
        observation(&value)
    }
}

/// Fresh native attempt only. This does not select a default backend or acquire credentials.
pub fn run(
    candidate: &Candidate,
    prepared: selection::Prepared,
) -> Result<Receipt, CandidateError> {
    run_with_storage_tool(candidate, prepared, None)
}
/// Explicit caller-pinned helper selection. Absence preserves the pre-provider
/// storage refusal; an artifact is never discovered, downloaded or rebuilt here.
pub fn run_with_storage_tool(
    candidate: &Candidate,
    prepared: selection::Prepared,
    storage_tool: Option<&StorageTool>,
) -> Result<Receipt, CandidateError> {
    #[cfg(target_os = "macos")]
    {
        let run = prepared.input().review().scope().run.to_owned();
        let guard = super::foreground::DirectGuard::acquire(candidate, &run)?;
        run_guarded(
            candidate,
            prepared,
            Some(&|| guard.verify()),
            None,
            storage_tool,
            None,
        )
    }
    #[cfg(not(target_os = "macos"))]
    run_guarded(candidate, prepared, None, None, storage_tool, None)
}

fn check_startup(
    guard: Option<&dyn Fn() -> Result<(), CandidateError>>,
) -> Result<(), CandidateError> {
    guard.map_or(Ok(()), |check| check())
}

// The foreground owner retains this guard throughout startup. It fences the exact
// publication and cancellation, without interrupting or replaying in-flight effects.
// `wrapped`, when given, receives the process each private-delivery service's
// launcher wraps, for the owner's later one-offs (HACK-2948); it is never stored.
pub(super) fn run_guarded(
    candidate: &Candidate,
    prepared: selection::Prepared,
    startup_guard: Option<&dyn Fn() -> Result<(), CandidateError>>,
    admitted: Option<&Cell<bool>>,
    storage_tool: Option<&StorageTool>,
    wrapped: Option<&std::cell::RefCell<WrappedProcesses>>,
) -> Result<Receipt, CandidateError> {
    check_startup(startup_guard)?;
    let (selected, input) = prepared.into_parts(candidate)?;
    let run = input.review().scope().run;
    if !journal::directory_absent(candidate, &super::archive::directory(candidate, run)?)? {
        return Err(refused());
    }
    // Metadata is not continuity proof. Storage requires an explicitly pinned
    // verifier before provider admission; no discovery or fallback is performed.
    if !input.inputs().storage.is_empty() && storage_tool.is_none() {
        return Err(error(
            "native_graph_storage_unqualified",
            "Native persistent storage requires a qualified root continuity witness; no provider or data effects were authorized.",
        ));
    }
    if let Some(tool) = storage_tool {
        tool.verify()?;
    }
    let deadline = selected.remaining()?;
    #[cfg(target_os = "macos")]
    let engine = Engine::connect_until(candidate, deadline, || {
        check_startup(startup_guard).is_err()
    })?
    .with_admission_deadline(deadline);
    #[cfg(not(target_os = "macos"))]
    let engine = Engine::connect(candidate)?;
    if engine.guest().profile() != crate::provider::Profile::Development {
        return Err(refused());
    }
    check_startup(startup_guard)?;
    selected.assert_fresh(candidate)?;
    let storage_archive = if input.inputs().storage.is_empty() {
        None
    } else {
        storage_attempt_preflight(
            candidate,
            engine.guest().incarnation(),
            engine.guest().boot_id(),
        )?
    };
    let source = selected
        .project_source
        .as_ref()
        .map(|source| source::prepare(&engine, source))
        .transpose()?;
    check_startup(startup_guard)?;
    selected.assert_fresh(candidate)?;
    let mut config = configuration_with_source(&input, engine.guest().incarnation(), source)?;
    config.data = persistent_data::engine::select_witnessed(
        candidate,
        &engine,
        config.review.scope().namespace,
        &config.storage,
        deadline,
        &|| {
            check_startup(startup_guard)?;
            selected.assert_fresh(candidate)
        },
    )?;
    // A new compute attempt may reuse data only after all earlier admitted consumers
    // have completed exact retirement. Exited/uncertain containers still count.
    if !config.data.is_empty() {
        prior_data_retired(
            candidate,
            engine.guest().incarnation(),
            engine.guest().boot_id(),
            &config.data,
        )?;
    }
    for (service, mounts) in &config.data_mounts {
        config.configs.get_mut(service).ok_or_else(refused)?["HostConfig"]["Mounts"] = json!(mounts.iter().map(|mount| {
            Ok(json!({"Type":"volume","Source":config.data.get(&mount.storage).ok_or_else(refused)?.name(),"Target":mount.target,"ReadOnly":mount.read_only,"VolumeOptions":{"NoCopy":true}}))
        }).collect::<Result<Vec<_>, CandidateError>>()?);
    }
    check_network_intent(&engine, &config.resources)?;
    let private = input.private_services();
    // Stop observations require a whole-second bounded timeout even when authored intent omits it.
    for value in config.configs.values_mut() {
        value
            .as_object_mut()
            .ok_or_else(refused)?
            .entry("StopTimeout")
            .or_insert(json!(10));
    }
    crate::provider::source_job::check_reservations(&engine)?;
    if config.data.is_empty() {
        admission::check(candidate, &engine, None, &config.configs)?;
    }
    if !private.is_empty() {
        crate::provider::environment::preflight_capacity(engine.guest(), private.len())?;
    }
    if !config.data.is_empty() && !private.is_empty() {
        // Delivery bind + persistent mount intersection needs its own saved physical
        // mount membership proof. Refuse before any stable-volume or container effect.
        return Err(refused());
    }
    let expected = if config.data.is_empty() {
        verify_images(
            &engine,
            &config.resources,
            &mut config.configs,
            &private,
            &BTreeSet::new(),
            None,
        )?
    } else {
        for service in config.data_mounts.keys() {
            storage_process_policy(&config.configs[service])?;
        }
        verify_native_images(&engine, &config.resources, &mut config.configs, &private)?
    };
    for name in &private {
        launcher::validate(&config.configs[name])
            .map_err(super::super::process_refusals::Refused::into_error)?;
    }
    if let Some(wrapped) = wrapped {
        // The explicit process `launcher::attach` will merge into one entrypoint.
        *wrapped.borrow_mut() = WrappedProcess::of_private(&private, &config.configs)?;
    }
    check_startup(startup_guard)?;
    selected.assert_fresh(candidate)?;
    let mut receipt = Receipt::preparing(
        &config,
        engine.guest().incarnation(),
        engine.guest().boot_id(),
    )?;
    if let Some(source) = storage_archive {
        super::archive::make_room(candidate, source)?;
    }
    let root = journal::reserve(candidate, &receipt)?;
    if let Some(admitted) = admitted {
        admitted.set(true);
    }
    // Retain a native reservation before launcher publication, staging or container creation.
    let execution = (|| {
        check_startup(startup_guard)?;
        selected.assert_fresh(candidate)?;
        if !receipt.data.is_empty() {
            let artifact = storage_tool.ok_or_else(refused)?;
            let fresh = || {
                check_startup(startup_guard)?;
                selected.assert_fresh(candidate)?;
                artifact.verify()
            };
            artifact.install(persistent_data::tool::InstallOptions {
                candidate,
                engine: &engine,
                receipt: &mut receipt,
                root: &root,
                artifact: artifact.path(),
                digest: artifact.digest(),
                deadline,
                fresh: &fresh,
            })?;
            // The current run's verifier is now durable, allowing complete
            // reservation continuity proofs before volume or workload creation.
            admission::check_native_reserved(candidate, &engine, &receipt, &config.configs)?;
            fresh()?;
        }
        for logical in receipt.data.keys().cloned().collect::<Vec<_>>() {
            let fresh = || {
                check_startup(startup_guard)?;
                selected.assert_fresh(candidate)?;
                storage_tool.ok_or_else(refused)?.verify()
            };
            let tool = persistent_data::tool::lifecycle::reopen(
                persistent_data::tool::lifecycle::ReopenOptions {
                    candidate,
                    engine: &engine,
                    receipt: &receipt,
                    root: &root,
                    deadline,
                    fresh: &fresh,
                },
            )?;
            let reference = receipt.data.get_mut(&logical).ok_or_else(refused)?;
            persistent_data::engine::witnessed::enroll(
                candidate, &engine, &tool, reference, deadline, &fresh,
            )?;
            journal::save(&root, &receipt)?;
        }
        let launcher = if private.is_empty() {
            None
        } else {
            Some(launcher::publish(&engine)?)
        };
        let (_, environments) = input.into_parts()?;
        let graph = config.graph;
        let mut session = Session {
            candidate,
            startup_guard,
            selected,
            backend: OwnedBackend {
                engine,
                launcher,
                leases: BTreeMap::new(),
            },
            root: root.clone(),
            receipt: receipt.clone(),
            configs: config.configs,
            expected_environment: expected,
            environments,
        };
        let result = network_keys(&session.receipt)
            .into_iter()
            .try_for_each(|logical| session.prepare_network(&logical))
            .and_then(|()| {
                execution::run(
                    &graph,
                    &mut session,
                    deadline.saturating_duration_since(Instant::now()),
                )
            });
        if let Err(error) = result {
            session.receipt.phase = Phase::FailedRetained;
            session.save()?;
            return Err(error);
        }
        Ok(session.receipt)
    })();
    if execution.is_err() {
        // Do not overwrite a newer durable uncertain/start intent with the original reservation.
        let (mut retained, _) = journal::load(
            candidate,
            receipt.review.scope().run,
            &receipt.owner,
            &receipt.boot,
        )?;
        retained.phase = Phase::FailedRetained;
        journal::save(&root, &retained)?;
    }
    execution
}

/// The exact current member is inspected before and after a finite Engine log read.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(any(target_os = "macos", test))]
pub(super) struct ServiceLogs {
    pub receipt: Receipt,
    pub service: String,
    pub container: String,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}
#[cfg(target_os = "macos")]
pub(super) fn logs(
    candidate: &Candidate,
    expected: &Receipt,
    service: &str,
    tail: u16,
    guard: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<ServiceLogs, CandidateError> {
    guard()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let engine = Engine::connect_cleanup_until(candidate, deadline)?;
    let (receipt, _) = journal::load(
        candidate,
        expected.review.scope().run,
        engine.guest().incarnation(),
        engine.guest().boot_id(),
    )?;
    receipt.check_binding(expected)?;
    let backend = OwnedBackend {
        engine,
        launcher: None,
        leases: BTreeMap::new(),
    };
    let backend = GuardedBackend {
        backend: &backend,
        guard: Some(guard),
    };
    let result = logs_with(&backend, receipt, service, tail, deadline)?;
    journal::read_control(candidate, &expected.review)?.check_binding(expected)?;
    guard()?;
    managed_environment::remaining_until(deadline)?;
    Ok(result)
}
#[cfg(any(target_os = "macos", test))]
fn logs_with<B: Backend>(
    backend: &B,
    receipt: Receipt,
    service: &str,
    tail: u16,
    deadline: Instant,
) -> Result<ServiceLogs, CandidateError> {
    managed_environment::remaining_until(deadline)?;
    if receipt.phase != Phase::ReadyObserved || !(1..=1000).contains(&tail) {
        return Err(refused());
    }
    let resource = receipt
        .resources
        .get(&format!("container:{service}"))
        .ok_or_else(refused)?;
    if resource.kind != Kind::Container || !receipt.readiness.contains_key(service) {
        return Err(refused());
    }
    let container = resource.id.clone().ok_or_else(refused)?;
    snapshot_until(backend, receipt.clone(), Some(deadline))?;
    let before = inspected(backend, &receipt, resource)?.ok_or_else(refused)?;
    let generation = before["State"]["StartedAt"]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 64)
        .ok_or_else(refused)?
        .to_owned();
    let (stdout, stderr, truncated) = backend.logs(&container, tail)?;
    let after = inspected(backend, &receipt, resource)?.ok_or_else(refused)?;
    if after["State"]["StartedAt"] != generation {
        return Err(refused());
    }
    snapshot_until(backend, receipt.clone(), Some(deadline))?;
    managed_environment::remaining_until(deadline)?;
    Ok(ServiceLogs {
        receipt,
        service: service.into(),
        container,
        stdout,
        stderr,
        truncated,
    })
}

/// Read-only same-incarnation inspection. A historical ready phase is not current health.
///
/// A run whose journal is exactly absent and whose foreground owner is not
/// published refuses `native_graph_unreserved` before any guest access. Absence
/// is a point-in-time observation: only a caller that separately proved its
/// consumer settled may treat it as "never reserved". Every other journal state
/// keeps the ordinary receipt validation below.
pub fn inspect(candidate: &Candidate, run: &str) -> Result<Snapshot, CandidateError> {
    #[cfg(target_os = "macos")]
    if super::archive::inspection_directory(candidate, run)?.is_none() {
        super::foreground::require_unpublished(candidate, run)?;
        if super::archive::inspection_directory(candidate, run)?.is_none() {
            return Err(journal::unreserved());
        }
    }
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, _) = super::archive::load_inspection(
        candidate,
        run,
        engine.guest().incarnation(),
        engine.guest().boot_id(),
    )?;
    let backend = OwnedBackend {
        engine,
        launcher: None,
        leases: BTreeMap::new(),
    };
    snapshot(&backend, receipt)
}
/// Whether a native journal, live or archived, is kept under this run id.
#[cfg(target_os = "macos")]
pub(in crate::provider::graph) fn recorded(
    candidate: &Candidate,
    run: &str,
) -> Result<bool, CandidateError> {
    Ok(super::archive::inspection_directory(candidate, run)?.is_some())
}

/// The proof a prior-boot shared HTTPS archive needs from a native-format run
/// (HACK-2908): its journal is `removed`, written by this pool owner on the
/// boot that ended (`old_boot`, not the connected one), for exactly this
/// namespace and review; its owner is unpublished; no write is staged; and
/// every network and container it named is absent in the connected boot. The
/// caller holds the provider lease through `engine`.
#[cfg(target_os = "macos")]
pub(in crate::provider::graph) fn verify_removed_ended_boot(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
    owner: &str,
    namespace: &str,
    plan: &str,
    old_boot: &str,
) -> Result<(), CandidateError> {
    super::foreground::require_unpublished(candidate, run)?;
    let current = engine.guest().boot_id();
    let (receipt, root) =
        super::archive::load_inspection(candidate, run, engine.guest().incarnation(), current)?;
    let scope = receipt.review.scope();
    let staged = !fs::symlink_metadata(root.join("state.pending"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    if receipt.phase != Phase::Removed
        || receipt.owner != owner
        || old_boot.is_empty()
        || receipt.boot != old_boot
        || old_boot == current
        || scope.run != run
        || scope.namespace != namespace
        || receipt.review.review_id() != plan
        || staged
    {
        return Err(refused());
    }
    if service_observations(engine, &receipt)?
        .values()
        .any(Option::is_some)
    {
        return Err(refused());
    }
    Ok(())
}
#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub receipt: Receipt,
    pub observations: BTreeMap<String, Option<Observation>>,
}
fn snapshot<B: Backend>(backend: &B, receipt: Receipt) -> Result<Snapshot, CandidateError> {
    snapshot_until(backend, receipt, None)
}
fn snapshot_until<B: Backend>(
    backend: &B,
    receipt: Receipt,
    deadline: Option<Instant>,
) -> Result<Snapshot, CandidateError> {
    snapshot_checked_until(backend, receipt, deadline, true)
}

/// [`snapshot_until`] without the persistent-data witness, for the recheck
/// around each engine transport of a command in a running member (HACK-2752).
/// The witness reopens the guest data tool and reads each enrolled volume's
/// retained witness through it, twice per snapshot. A finite exec took eleven
/// snapshots (one before and one after each of its three transports, plus the
/// outer checks), 22 witness reads, so a storage-backed service's exec spent
/// about 16 s of its fixed 30 s budget on a real VM proving the same volumes
/// again. A transport into the
/// running member cannot change its mounts: those are fixed by the member's
/// start generation, which every recheck still compares. The command proves the
/// witness with a full snapshot before its first transport and again after its
/// last response, before any output is released.
#[cfg(any(target_os = "macos", test))]
fn snapshot_unwitnessed_until<B: Backend>(
    backend: &B,
    receipt: Receipt,
    deadline: Option<Instant>,
) -> Result<Snapshot, CandidateError> {
    snapshot_checked_until(backend, receipt, deadline, false)
}

fn snapshot_checked_until<B: Backend>(
    backend: &B,
    receipt: Receipt,
    deadline: Option<Instant>,
    witness: bool,
) -> Result<Snapshot, CandidateError> {
    let verify_source = || match deadline {
        Some(deadline) => backend.verify_source_until(&receipt, deadline),
        None => backend.verify_source(&receipt, receipt.phase != Phase::Removed),
    };
    let data_deadline = deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(40));
    let verify_data = || {
        if witness {
            backend.verify_data(&receipt, data_deadline, &|| Ok(()))
        } else {
            Ok(())
        }
    };
    verify_source()?;
    verify_data()?;
    let observations = service_observations(backend, &receipt)?;
    verify_source()?;
    verify_data()?;
    Ok(Snapshot {
        receipt,
        observations,
    })
}

fn service_observations(
    backend: &impl ReadBackend,
    receipt: &Receipt,
) -> Result<BTreeMap<String, Option<Observation>>, CandidateError> {
    let mut observations = BTreeMap::new();
    if receipt.phase == Phase::Removed {
        for logical in network_keys(receipt) {
            if inspected(
                backend,
                receipt,
                &receipt.resources[&format!("network:{logical}")],
            )?
            .is_some()
            {
                return Err(refused());
            }
        }
    } else {
        project_networks(backend, receipt, None)?;
    }
    for resource in receipt
        .resources
        .values()
        .filter(|r| r.kind == Kind::Container)
    {
        let observed = inspected(backend, receipt, resource)?;
        if let Some(value) = &observed {
            verify_attachment(receipt, &resource.key, value)?;
            project_networks(backend, receipt, Some(value))?;
        }
        observations.insert(
            resource.key.clone(),
            observed.as_ref().map(observation).transpose()?,
        );
    }
    Ok(observations)
}

/// Point-in-time service status. Source and storage continuity remain checked
/// by locked inspection and mutation, never inferred from service health here.
#[cfg(target_os = "macos")]
pub(super) fn status(candidate: &Candidate, run: &str) -> Result<Snapshot, CandidateError> {
    crate::timings::measure(crate::timings::Step::ProjectStatus, None, |_| {
        status_observed(candidate, run)
    })
}

#[cfg(target_os = "macos")]
fn status_observed(candidate: &Candidate, run: &str) -> Result<Snapshot, CandidateError> {
    use crate::provider::engine::inspection::Inspection;
    struct StatusBackend<'a>(crate::provider::engine::Observer<'a>);
    impl ReadBackend for StatusBackend<'_> {
        fn get(&self, path: &str) -> Result<Value, CandidateError> {
            self.0.get(path)
        }
    }
    let backend = StatusBackend(crate::provider::engine::Observer::connect(candidate)?);
    let root = journal::directory(candidate, run)?;
    super::super::status::stable(&root, || {
        let (receipt, _) = journal::load(
            candidate,
            run,
            backend.0.incarnation(),
            backend.0.boot_id()?,
        )?;
        let observations = service_observations(&backend, &receipt)?;
        backend.0.verify()?;
        Ok(Snapshot {
            receipt,
            observations,
        })
    })
}

/// Bounded same-incarnation cleanup; no restart, cross-boot restore, force or volume pruning.
pub fn cleanup(candidate: &Candidate, run: &str) -> Result<Receipt, CandidateError> {
    #[cfg(target_os = "macos")]
    {
        let guard = super::foreground::DirectGuard::acquire(candidate, run)?;
        cleanup_guarded(candidate, run, None, Some(&|| guard.verify()))
    }
    #[cfg(not(target_os = "macos"))]
    cleanup_guarded(candidate, run, None, None)
}
pub(super) fn cleanup_guarded(
    candidate: &Candidate,
    run: &str,
    expected: Option<&Receipt>,
    guard: Option<&dyn Fn() -> Result<(), CandidateError>>,
) -> Result<Receipt, CandidateError> {
    // Bound to its receipt, this is the run's own owner stopping it: another
    // project's start waiting on the lease names that stop (HACK-2724).
    let _stop = expected.map(|_| crate::provider::state::RecordProjectStop::begin());
    cleanup_inner(candidate, run, expected, guard, false, None, None).map(|(receipt, _)| receipt)
}
/// The explicit dead-owner recovery's cleanup. It also accepts a run of an ended boot
/// of this pool (HACK-2715): after `runtime down --force`, a crash or a host reboot the
/// run's containers stay, stopped, in the engine's persisted state, and this boot's
/// engine removes each exact owned instance as the same-boot cleanup does (a stopped
/// instance needs no stop request). Only [`journal::ended_boot_recoverable`] receipts
/// qualify; the run's own owner's cleanup ([`cleanup_guarded`] with its bound receipt)
/// follows the same rule. Also returns whether the receipt belonged to the current boot.
#[cfg(target_os = "macos")]
pub(super) fn cleanup_recovery(
    candidate: &Candidate,
    run: &str,
    expected: &Receipt,
    guard: &dyn Fn() -> Result<(), CandidateError>,
    environment_retired: bool,
    inventory: &native_environment::Inventory,
    finish: &dyn Fn(&Snapshot) -> Result<(), CandidateError>,
) -> Result<(Receipt, bool), CandidateError> {
    cleanup_inner(
        candidate,
        run,
        Some(expected),
        Some(guard),
        environment_retired,
        Some(inventory),
        Some(finish),
    )
    .map(|(receipt, which)| (receipt, which == journal::ReceiptBoot::Current))
}
type CleanupFinish<'a> = dyn Fn(&Snapshot) -> Result<(), CandidateError> + 'a;
/// The journal a cleanup acts on, against the connected engine's owner and boot, before
/// any effect (the cross-boot gate of [`cleanup_inner`]).
///
/// A cleanup bound to the run's receipt (`expected`) may act on a run of an ended boot
/// that [`journal::ended_boot_recoverable`] admits: the run's own live owner stopping it
/// (`hack down` after `runtime down --force`: a native-authored owner outlives the pool,
/// HACK-2715, seen on a real VM), or the explicit dead-owner recovery (`recovery`). The
/// unbound `graph native cleanup` stays same-boot. The recovery admits a start caught
/// mid-way only from an ended boot; if the engine says the run is of this boot after
/// all, its effects may still be in flight, so it refuses here.
fn cleanup_journal(
    candidate: &Candidate,
    run: &str,
    owner: &str,
    boot: &str,
    expected: Option<&Receipt>,
    recovery: bool,
) -> Result<(Receipt, PathBuf, journal::ReceiptBoot), CandidateError> {
    let (receipt, root, which) =
        journal::load_for_recovery(candidate, run, owner, boot, expected.is_some())?;
    if let Some(expected) = expected {
        receipt.check_binding(expected)?;
        #[cfg(any(target_os = "macos", test))]
        if recovery && which == journal::ReceiptBoot::Current {
            expected.require_recovery_settled()?;
        }
    }
    #[cfg(not(any(target_os = "macos", test)))]
    let _ = recovery;
    Ok((receipt, root, which))
}
fn cleanup_inner(
    candidate: &Candidate,
    run: &str,
    expected: Option<&Receipt>,
    guard: Option<&dyn Fn() -> Result<(), CandidateError>>,
    environment_retired: bool,
    inventory: Option<&native_environment::Inventory>,
    finish: Option<&CleanupFinish<'_>>,
) -> Result<(Receipt, journal::ReceiptBoot), CandidateError> {
    check_startup(guard)?;
    // A cleanup bound to the run's receipt (its own owner, or the recovery) waits for
    // a briefly held lease instead of giving up (HACK-2715 review round 2, seen on a
    // real VM: an owner's stop right after a pool start did not confirm). A stopped
    // pool still refuses at once, before any wait.
    let engine = if expected.is_some() {
        Engine::connect_owned_cleanup(candidate)?
    } else {
        Engine::connect_cleanup(candidate)?
    };
    check_startup(guard)?;
    let (mut receipt, root, which) = cleanup_journal(
        candidate,
        run,
        engine.guest().incarnation(),
        engine.guest().boot_id(),
        expected,
        finish.is_some(),
    )?;
    check_startup(guard)?;
    let backend = OwnedBackend {
        engine,
        launcher: None,
        leases: BTreeMap::new(),
    };
    #[cfg(target_os = "macos")]
    if let Some(inventory) = inventory {
        native_environment::verify_inventory(
            candidate,
            backend.engine.guest(),
            &receipt,
            inventory,
            environment_retired,
            guard,
        )?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = inventory;
    // HACK-2908: a routed run retires its host publication, then its guest
    // relay and bridge slot, before any of its containers stop, in the order
    // the Compose-format graph uses. Under this same provider lease, for the
    // run's own owner and for the dead-owner recovery alike. Only the slot
    // that names this run's routed service and its recorded container is
    // released; a routed service that never got a container holds none.
    if let Some((service, container)) = receipt.resources.values().find_map(|resource| {
        resource
            .routing
            .as_ref()
            .and(resource.id.as_deref())
            .map(|id| (resource.key.as_str(), id))
    }) {
        super::super::bridges::release_native_route(
            candidate,
            &backend.engine,
            run,
            service,
            container,
        )?;
        check_startup(guard)?;
    }
    cleanup_using_guarded(&backend, &mut receipt, &root, guard)?;
    check_startup(guard)?;
    if !environment_retired {
        native_environment::retire_graph(candidate, backend.engine.guest(), &receipt, guard)?;
    }
    check_startup(guard)?;
    if let Some(finish) = finish {
        // Keep the cleanup provider lease through fresh absence and publication
        // retirement; no second startup or cleanup connection supplies authority.
        native_environment::verify_retired_graph(
            candidate,
            backend.engine.guest(),
            &receipt,
            guard,
        )?;
        #[cfg(target_os = "macos")]
        if let Some(inventory) = inventory {
            native_environment::verify_inventory(
                candidate,
                backend.engine.guest(),
                &receipt,
                inventory,
                true,
                guard,
            )?;
        }
        let guarded = GuardedBackend {
            backend: &backend,
            guard,
        };
        let observed = snapshot(&guarded, receipt.clone())?;
        check_startup(guard)?;
        finish(&observed)?;
        check_startup(guard)?;
    }
    #[cfg(target_os = "macos")]
    crate::provider::interactive_session::after_cleanup(candidate, receipt.review.scope().run);
    Ok((receipt, which))
}
#[cfg(test)]
fn cleanup_using<B: Backend>(
    backend: &B,
    receipt: &mut Receipt,
    root: &Path,
) -> Result<(), CandidateError> {
    cleanup_using_guarded(backend, receipt, root, None)
}
fn cleanup_using_guarded<B: Backend>(
    backend: &B,
    receipt: &mut Receipt,
    root: &Path,
    guard: Option<&dyn Fn() -> Result<(), CandidateError>>,
) -> Result<(), CandidateError> {
    check_startup(guard)?;
    let guarded = GuardedBackend { backend, guard };
    let backend = &guarded;
    backend.verify_source(receipt, false)?;
    backend.verify_data(receipt, Instant::now() + Duration::from_secs(40), &|| {
        check_startup(guard)
    })?;
    // Recorded one-off containers share a member's network namespace and are
    // reaped before any canonical member is stopped or removed.
    #[cfg(any(target_os = "macos", test))]
    run::reap(backend, receipt, root)?;
    check_startup(guard)?;
    // A committed cleanup phase is retry authority for this same inventory, never
    // permission to move the receipt back to startup or stop an already retired run.
    let stopped = matches!(
        receipt.phase,
        Phase::Stopped | Phase::RemovalIntent | Phase::Removed
    );
    let removing = matches!(receipt.phase, Phase::RemovalIntent | Phase::Removed);
    let removed = receipt.phase == Phase::Removed;
    let mut prepared = BTreeMap::new();
    let networks = network_keys(receipt)
        .into_iter()
        .map(|logical| {
            let resource = receipt
                .resources
                .get(&format!("network:{logical}"))
                .ok_or_else(refused)?
                .clone();
            let present = inspected(backend, receipt, &resource)?.is_some();
            if present {
                if resource.id.is_none() || removed || resource.phase == "removed" {
                    return Err(refused());
                }
                project_network(backend, receipt, &logical, None)?;
            }
            Ok((logical, resource, present))
        })
        .collect::<Result<Vec<_>, CandidateError>>()?;
    if receipt.topology.is_some()
        && (networks.iter().any(|(_, resource, present)| {
            !present
                && !matches!(
                    resource.phase.as_str(),
                    "removed" | "reserved" | "remove-intent"
                )
        }) || (networks
            .iter()
            .any(|(_, resource, present)| !present && resource.phase == "reserved")
            && receipt
                .resources
                .values()
                .any(|resource| resource.kind == Kind::Container && resource.id.is_some())))
    {
        // A never-created bridge is safe only before any container creation;
        // an uncertain create cannot be converted into absence authority.
        return Err(refused());
    }
    // All ownership and stop-state preflights complete before the first stop effect.
    for (key, resource) in receipt
        .resources
        .iter()
        .filter(|(_, r)| r.kind == Kind::Container)
    {
        if let Some(value) = inspected(backend, receipt, resource)? {
            if resource.id.is_none() || removed || resource.phase == "removed" {
                return Err(refused());
            }
            if networks.iter().all(|(_, _, present)| *present) {
                verify_attachment(receipt, &resource.key, &value)?;
                project_networks(backend, receipt, Some(&value))?;
            }
            let selected = super::super::shutdown::prepare(resource, &value)?;
            if stopped && selected.running {
                return Err(refused());
            }
            prepared.insert(key.clone(), selected);
        }
    }
    if receipt.topology.is_some()
        && !prepared.is_empty()
        && networks.iter().any(|(_, _, present)| !present)
    {
        return Err(refused());
    }
    check_startup(guard)?;
    backend.verify_source(receipt, false)?;
    if removed {
        return Ok(());
    }
    if !stopped {
        check_startup(guard)?;
        receipt.phase = Phase::StopIntent;
        journal::save(root, receipt)?;
    }
    let stops = prepared
        .values()
        .filter(|p| p.running)
        .map(|p| (p.id.clone(), u64::from(p.grace_seconds)))
        .collect::<Vec<_>>();
    check_startup(guard)?;
    let admitted = prepared
        .iter()
        .filter(|(_, prepared)| prepared.running)
        .map(|(key, prepared)| (prepared.id.as_str(), receipt.resources[key].key.as_str()))
        .collect::<BTreeMap<_, _>>();
    let timings = if !stopped {
        backend.verify_source(receipt, false)?;
        backend.verify_data(receipt, Instant::now() + Duration::from_secs(40), &|| {
            check_startup(guard)
        })?;
        backend.stop_timed(&stops, &admitted)?
    } else {
        BTreeMap::new()
    };
    backend.verify_source(receipt, false)?;
    for (key, prepared) in &prepared {
        let resource = &receipt.resources[key];
        let value = inspected(backend, receipt, resource)?.ok_or_else(refused)?;
        let mut terminal = super::super::shutdown::terminal(resource, &value, prepared.running)?;
        if terminal.id != prepared.id {
            return Err(refused());
        }
        terminal.kill_timeout_ms = super::super::shutdown::detect_kill_timeout_ms(
            prepared.grace_seconds,
            terminal.exit_code,
            terminal.oom_killed,
            timings.get(&prepared.id).copied(),
        );
        super::super::shutdown::record_terminal(&mut receipt.terminal, key.clone(), terminal);
    }
    if !stopped {
        receipt.phase = Phase::Stopped;
    }
    // A resumed removal still durably records each fresh terminal observation
    // before deletion, without moving its already committed phase backward.
    check_startup(guard)?;
    journal::save(root, receipt)?;
    if !removing {
        check_startup(guard)?;
        receipt.phase = Phase::RemovalIntent;
        journal::save(root, receipt)?;
    }
    for key in prepared.keys() {
        check_startup(guard)?;
        backend.verify_source(receipt, false)?;
        let resource = &receipt.resources[key];
        let value = inspected(backend, receipt, resource)?.ok_or_else(refused)?;
        super::super::shutdown::terminal(resource, &value, false)?;
        check_startup(guard)?;
        backend.verify_source(receipt, false)?;
        backend.verify_data(receipt, Instant::now() + Duration::from_secs(40), &|| {
            check_startup(guard)
        })?;
        backend.request(
            Method::DELETE,
            &format!(
                "/v1.53/containers/{}",
                resource.id.as_deref().ok_or_else(refused)?
            ),
            None,
        )?;
        if inspected(backend, receipt, resource)?.is_some() {
            return Err(refused());
        }
        check_startup(guard)?;
        receipt.resources.get_mut(key).ok_or_else(refused)?.phase = "removed".into();
        journal::save(root, receipt)?;
    }
    for resource in receipt.resources.values_mut() {
        if resource.kind == Kind::Container {
            resource.phase = "removed".into();
        }
    }
    for (logical, network, _) in &networks {
        if inspected(backend, receipt, network)?.is_some() {
            let actual = project_network(backend, receipt, logical, None)?;
            if !actual["Containers"]
                .as_object()
                .is_some_and(|members| members.is_empty())
            {
                return Err(refused());
            }
            check_startup(guard)?;
            receipt
                .resources
                .get_mut(&format!("network:{logical}"))
                .ok_or_else(refused)?
                .phase = "remove-intent".into();
            journal::save(root, receipt)?;
            check_startup(guard)?;
            backend.verify_source(receipt, false)?;
            backend.verify_data(receipt, Instant::now() + Duration::from_secs(40), &|| {
                check_startup(guard)
            })?;
            backend.request(
                Method::DELETE,
                &format!(
                    "/v1.53/networks/{}",
                    network.id.as_deref().ok_or_else(refused)?
                ),
                None,
            )?;
            if inspected(backend, receipt, network)?.is_some() {
                return Err(refused());
            }
        }
        check_startup(guard)?;
        receipt
            .resources
            .get_mut(&format!("network:{logical}"))
            .ok_or_else(refused)?
            .phase = "removed".into();
        if receipt.topology.is_some() {
            // Each bridge's absence must be durable before the next delete.
            journal::save(root, receipt)?;
        }
    }
    receipt.phase = Phase::Removed;
    backend.verify_source(receipt, false)?;
    backend.verify_data(receipt, Instant::now() + Duration::from_secs(40), &|| {
        check_startup(guard)
    })?;
    journal::save(root, receipt)
}

fn verify_native_images(
    engine: &Engine<'_>,
    resources: &BTreeMap<String, Resource>,
    configs: &mut BTreeMap<String, Value>,
    private: &BTreeSet<String>,
) -> Result<BTreeMap<String, image_environment::Expected>, CandidateError> {
    let mut expected = BTreeMap::new();
    for resource in resources
        .values()
        .filter(|resource| resource.kind == Kind::Container)
    {
        let image = engine
            .request(
                Method::GET,
                &format!(
                    "/v1.53/images/{}/json",
                    resource.image.as_deref().ok_or_else(refused)?
                ),
                None,
            )
            .map_err(|failure| crate::provider::graph::image_not_loaded(&resource.key, failure))?;
        let config = configs.get_mut(&resource.key).ok_or_else(refused)?;
        if image["Id"].as_str() != resource.image.as_deref()
            || !crate::provider::graph::admitted_architecture(engine, resource, &image)
        {
            return Err(refused());
        }
        if config["HostConfig"]["Mounts"]
            .as_array()
            .is_some_and(|mounts| !mounts.is_empty())
        {
            // The initial SQLite corpus uses an explicit Bun program as root;
            // an image entrypoint cannot introduce an unqualified chown handoff.
            storage_process_policy(config)?;
            if !matches!(
                image["Config"]["User"].as_str(),
                None | Some("" | "0" | "0:0")
            ) || !(image["Config"]["User"].is_null() || image["Config"]["User"].is_string())
            {
                return Err(refused());
            }
            config["User"] = json!("0:0");
        }
        if !image["Config"]["Volumes"].is_null() {
            let volumes = image["Config"]["Volumes"].as_object().ok_or_else(refused)?;
            let mounts = config["HostConfig"]["Mounts"]
                .as_array()
                .ok_or_else(refused)?;
            // Every image-declared volume must be overridden by exactly one admitted
            // persistent mount; anonymous engine allocation is never allowed.
            for (target, options) in volumes {
                if !options.as_object().is_some_and(|object| object.is_empty())
                    || mounts
                        .iter()
                        .filter(|mount| {
                            mount["Type"] == "volume"
                                && mount["Target"] == *target
                                && mount["VolumeOptions"]["NoCopy"] == true
                        })
                        .count()
                        != 1
                {
                    return Err(refused());
                }
            }
        }
        if private.contains(&resource.key) {
            image_process::apply_private(config, &image["Config"])
                .map_err(super::super::process_refusals::Refused::into_error)?;
        }
        expected.insert(
            resource.key.clone(),
            image_environment::compose(&image["Config"]["Env"], &config["Env"])?,
        );
    }
    Ok(expected)
}

fn storage_process_policy(config: &Value) -> Result<(), CandidateError> {
    if config["Entrypoint"] != json!([])
        || config["Cmd"]
            .as_array()
            .and_then(|args| args.first())
            .and_then(Value::as_str)
            != Some("/usr/local/bin/bun")
        || config["HostConfig"]["CapDrop"] != json!(["ALL"])
        || config["HostConfig"]["SecurityOpt"] != json!(["no-new-privileges"])
        || !(config["User"].is_null() || config["User"] == "0:0")
    {
        return Err(error(
            "native_graph_storage_process_unqualified",
            "Persistent startup currently requires the explicit unchanged-owner Bun/SQLite process policy; image entrypoints and PostgreSQL ownership handoff are unqualified.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

pub(in crate::provider::graph) fn reservations(
    candidate: &Candidate,
    engine: &Engine<'_>,
    new_attempt: bool,
    add: impl FnMut(&Value) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    reservations_except(candidate, engine, new_attempt, None, add)
}
pub(in crate::provider::graph) fn reservations_except(
    candidate: &Candidate,
    engine: &Engine<'_>,
    new_attempt: bool,
    except: Option<&Receipt>,
    add: impl FnMut(&Value) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if let Some(receipt) = except {
        let (current, _) = journal::load(
            candidate,
            receipt.review.scope().run,
            &receipt.owner,
            &receipt.boot,
        )?;
        reserved_data_admission(&current, receipt)?;
    }
    let mut verified_data = BTreeSet::new();
    reservations_using_except(
        candidate,
        engine.guest().incarnation(),
        engine.guest().boot_id(),
        new_attempt,
        except.map(|receipt| receipt.review.scope().run),
        |receipt, resource| {
            // An ended boot's run only reserves its present containers; its data is
            // bound to that boot and is re-proved by the run's own recovery.
            if receipt.boot == engine.guest().boot_id()
                && verified_data.insert(receipt.review.scope().run.to_owned())
            {
                engine.verify_data(
                    receipt,
                    Instant::now() + Duration::from_secs(40),
                    &|| Ok(()),
                )?;
            }
            inspected(engine, receipt, resource)
        },
        add,
    )
}
#[cfg(test)]
fn reservations_using(
    candidate: &Candidate,
    owner: &str,
    boot: &str,
    new_attempt: bool,
    inspect: impl FnMut(&Receipt, &Resource) -> Result<Option<Value>, CandidateError>,
    add: impl FnMut(&Value) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    reservations_using_except(candidate, owner, boot, new_attempt, None, inspect, add)
}
fn archive_at_limit(
    candidate: &Candidate,
    owner: &str,
    runs: &[String],
) -> Result<Option<PathBuf>, CandidateError> {
    (runs.len() == storage_inventory::RUN_LIMIT)
        .then(|| super::archive::select(candidate, owner, runs))
        .transpose()
}

fn reservations_using_except(
    candidate: &Candidate,
    owner: &str,
    boot: &str,
    new_attempt: bool,
    except: Option<&str>,
    mut inspect: impl FnMut(&Receipt, &Resource) -> Result<Option<Value>, CandidateError>,
    mut add: impl FnMut(&Value) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let runs = storage_inventory::runs(&candidate.state_root.join("run/native-graphs"))?;
    let archive = if new_attempt {
        archive_at_limit(candidate, owner, &runs)?
    } else {
        None
    };
    for run in &runs {
        if except == Some(run.as_str()) {
            continue;
        }
        let (receipt, root, which) = journal::load_any_boot(candidate, run, owner, boot)?;
        persistent_data::tool::require_idle(&root)?;
        if receipt.phase == Phase::Removed {
            continue;
        }
        if which == journal::ReceiptBoot::Ended {
            ended_boot_reservations(&receipt, &mut inspect, &mut add)?;
            continue;
        }
        if receipt.phase != Phase::ReadyObserved {
            return Err(refused());
        }
        let networks = network_keys(&receipt)
            .into_iter()
            .map(|logical| {
                let network = inspect(&receipt, &receipt.resources[&format!("network:{logical}")])?
                    .ok_or_else(refused)?;
                network_members(&receipt, &logical, &network, None)?;
                Ok((logical, network))
            })
            .collect::<Result<Vec<_>, CandidateError>>()?;
        for resource in receipt
            .resources
            .values()
            .filter(|r| r.kind == Kind::Container)
        {
            let value = inspect(&receipt, resource)?.ok_or_else(refused)?;
            verify_attachment(&receipt, &resource.key, &value)?;
            for (logical, network) in &networks {
                network_members(&receipt, logical, network, Some(&value))?;
            }
            add(&value)?;
        }
    }
    if let Some(source) = archive {
        super::archive::make_room(candidate, source)?;
    }
    Ok(())
}

/// What a native run of an ended pool boot reserves for another start (HACK-2715).
///
/// After `runtime down --force`, a crash or a host reboot, a run whose owner has not
/// recovered it keeps its receipt from the boot that ended. Refusing it, as every
/// same-boot rule must, blocked every other project's start in the new boot, so the
/// Compose project that recovers first could not come up again. Its containers can no
/// longer run their effects (the guest that owned them stopped, and the engine has no
/// restart policy for native containers), but the engine keeps them, stopped, on the
/// pool's disk until the run's own recovery removes them. Like an exited Compose
/// container (`admission::check_using`), each one that is still present reserves its
/// limits; one already gone reserves nothing. Its network members and data are not
/// rechecked: they reserve no capacity, and the run's recovery re-proves them.
///
/// A start caught mid-way (`preparing`) may hold a container whose create was never
/// recorded. In the current boot that create could still land, so a same-boot start in
/// progress refuses. The ended boot's guest is gone, so nothing more can land: each
/// member not yet removed is looked up by its recorded id or, without one, by its exact
/// name, with ownership checked as always, and what is present reserves its limits.
/// Such a run does not block another project's start (HACK-2715 review), unless a
/// member found by its exact name fails that ownership check, its journal cannot be
/// loaded (a `state.pending` left by a crash mid-save), or it has a pending helper
/// call: admission then refuses, as it does for any such run (review round 2).
fn ended_boot_reservations(
    receipt: &Receipt,
    inspect: &mut impl FnMut(&Receipt, &Resource) -> Result<Option<Value>, CandidateError>,
    add: &mut impl FnMut(&Value) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    for resource in receipt.resources.values().filter(|resource| {
        resource.kind == Kind::Container
            && resource.phase != "removed"
            && (resource.id.is_some() || resource.phase != "reserved")
    }) {
        if let Some(value) = inspect(receipt, resource)? {
            add(&value)?;
        }
    }
    Ok(())
}
