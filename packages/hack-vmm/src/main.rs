//! `hack-vmm` CLI for version reporting, `libkrun` ABI inspection, `VmConfig`
//! validation, pure-Rust initramfs building, minimal rootfs staging, and
//! microVM boot/dry-run/live probe orchestration.

use hack_vmm::{
    CRATE_VERSION, VmmError,
    config::{VmConfig, evaluate_boot_readiness},
    initramfs::{AgentInitramfsSpec, build_agent_initramfs},
    krun::DlopenKrunApi,
    live_boot::{
        BenchStackOptions, DEFAULT_BOOT_TIMEOUT, DEFAULT_CONTAINER_MAX_OUTPUT_BYTES,
        DEFAULT_CONTAINER_WORKDIR, DEFAULT_CONTROL_VSOCK_PORT, DEFAULT_EROFS_DEVICE,
        DEFAULT_SHUTDOWN_TIMEOUT, DEFAULT_STACK_EXEC_PROBES, DEFAULT_STACK_GUEST_PORT,
        DEFAULT_STACK_HTTP_REQUESTS, DEFAULT_STACK_VSOCK_PORT, ErofsVerifySpec, LiveBootOptions,
        LiveBootRunner, LiveContainerOptions, run_vmm_worker, stage_minimal_rootfs,
    },
    machine::{
        BootAgent, DEFAULT_MACHINE_START_TIMEOUT, DEFAULT_MACHINE_STOP_TIMEOUT,
        DEFAULT_OVERLAY_GIB, DEFAULT_STORAGE_GIB, ExposeSocketArg, MachineCreateRequest,
        MachineDeleteOptions, MachineStartOptions, MachineStopOptions, MachineUpdateOptions,
        MountSocketArg, NetworkMode, VolumeArg, create_machine, delete_machine,
        parse_expose_socket_arg, parse_label_arg, parse_mount_socket_arg, parse_volume_arg,
        run_machine_worker, start_machine, status_machine, stop_machine, update_machine,
    },
    preflight::discover_libkrun,
    stack_runner::{
        DEFAULT_STACK_DOWN_TIMEOUT, DEFAULT_STACK_EXEC_MAX_OUTPUT_BYTES,
        DEFAULT_STACK_EXEC_TIMEOUT_MS, DEFAULT_STACK_LOGS_MAX_BYTES, DEFAULT_STACK_LOGS_TAIL_LINES,
        DEFAULT_STACK_LOGS_TIMEOUT_MS, DEFAULT_STACK_UP_TIMEOUT, StackDownOptions,
        StackExecOptions, StackLogsOptions, StackRestartOptions, StackServiceToggleOptions,
        StackUpOptions, run_port_proxy, run_port_proxy_with_ready_fd, run_stack_worker, stack_down,
        stack_exec, stack_freeze, stack_logs, stack_ps, stack_restart, stack_thaw, stack_up,
    },
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

/// Upper bound on config files read by `validate-config` and `boot` (1 MiB).
const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version {
        json: bool,
    },
    HostCheck {
        json: bool,
    },
    InspectAbi {
        libkrun: PathBuf,
    },
    ValidateConfig {
        config: PathBuf,
    },
    BuildInitramfs {
        agent: PathBuf,
        out: PathBuf,
        gzip: bool,
        owner_token: Option<String>,
        json: bool,
    },
    StageRootfs {
        agent: PathBuf,
        out_dir: PathBuf,
        owner_token: Option<String>,
        json: bool,
    },
    Boot {
        config: PathBuf,
        libkrun: PathBuf,
        dry_run: bool,
        probe_and_exit: bool,
        verify_erofs: Option<ErofsVerifySpec>,
        console_log: Option<PathBuf>,
        timeout_ms: Option<u64>,
        json: bool,
    },
    RunContainer {
        config: PathBuf,
        libkrun: PathBuf,
        erofs_devices: Vec<String>,
        argv: Vec<String>,
        env: Vec<String>,
        workdir: String,
        memory_max_bytes: Option<u64>,
        warm_repeat: u32,
        trim_memory: bool,
        console_log: Option<PathBuf>,
        timeout_ms: Option<u64>,
        max_output_bytes: u32,
        json: bool,
    },
    BenchStack {
        config: PathBuf,
        libkrun: PathBuf,
        erofs_devices: Vec<String>,
        vsock_port: u32,
        guest_port: u16,
        http_requests: u32,
        exec_probes: u32,
        memory_max_mib: u32,
        trim_memory: bool,
        console_log: Option<PathBuf>,
        timeout_ms: Option<u64>,
        json: bool,
    },
    Machine {
        subcommand: MachineCommand,
        json: bool,
    },
    Stack {
        subcommand: StackCommand,
        json: bool,
    },
    InternalVmmWorker {
        config: PathBuf,
        libkrun: PathBuf,
        console_log: Option<PathBuf>,
    },
    InternalVmmMachineWorker {
        machine_dir: PathBuf,
        libkrun: PathBuf,
    },
    InternalVmmStackWorker {
        state_dir: PathBuf,
        libkrun: PathBuf,
    },
    InternalVmmPortProxy {
        spec: PathBuf,
        ready: PortProxyReadyTarget,
        release_fd: Option<i32>,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum PortProxyReadyTarget {
    File(PathBuf),
    Fd(i32),
}

#[derive(Debug, PartialEq, Eq)]
enum MachineCommand {
    Create(Box<MachineCreateRequest>),
    Start(MachineStartOptions),
    Stop(MachineStopOptions),
    Delete(MachineDeleteOptions),
    Update(MachineUpdateOptions),
    Status { root: PathBuf, name: String },
}

#[derive(Debug, PartialEq, Eq)]
enum StackCommand {
    Up(StackUpOptions),
    Ps {
        state_dir: PathBuf,
    },
    Exec(StackExecOptions),
    PrivateExec(StackExecOptions),
    Logs(StackLogsOptions),
    Freeze(StackServiceToggleOptions),
    Thaw(StackServiceToggleOptions),
    Restart {
        options: StackRestartOptions,
        manifest_stdin: bool,
    },
    Down(StackDownOptions),
}

#[derive(Debug, Serialize)]
struct VersionOutput {
    name: &'static str,
    version: &'static str,
    protocol_version: u16,
}

#[derive(Debug, Serialize)]
struct ValidationSummary {
    valid: bool,
    config_path: String,
    initial_vcpus: u8,
    max_vcpus: u8,
    initial_memory_mib: u32,
    max_memory_mib: u32,
    disks: usize,
    shares: usize,
    vsock_bridges: usize,
    share_umask_octal: String,
}

fn parse_boot_flags<I>(
    subcommand: &str,
    default_probe_and_exit: bool,
    mut iter: I,
) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut config: Option<PathBuf> = None;
    let mut libkrun: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut probe_and_exit = default_probe_and_exit;
    let mut verify_erofs_args: Option<(String, String)> = None;
    let mut erofs_device = DEFAULT_EROFS_DEVICE.to_owned();
    let mut console_log: Option<PathBuf> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut json = false;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--config" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--config'".to_owned())?;
                config = Some(PathBuf::from(val));
            }
            "--libkrun" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                libkrun = Some(PathBuf::from(val));
            }
            "--dry-run" => {
                if default_probe_and_exit {
                    return Err("'--dry-run' is not supported for 'probe-boot'".to_owned());
                }
                dry_run = true;
            }
            "--probe-and-exit" => probe_and_exit = true,
            "--verify-erofs" => {
                let mount_point = iter
                    .next()
                    .ok_or_else(|| "missing <mount_point> after '--verify-erofs'".to_owned())?;
                let rel_path = iter.next().ok_or_else(|| {
                    "missing <rel_path> after '--verify-erofs <mount_point>'".to_owned()
                })?;
                verify_erofs_args = Some((mount_point, rel_path));
            }
            "--erofs-device" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing device path after '--erofs-device'".to_owned())?;
                erofs_device = val;
            }
            "--console-log" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--console-log'".to_owned())?;
                console_log = Some(PathBuf::from(val));
            }
            "--timeout-ms" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing milliseconds after '--timeout-ms'".to_owned())?;
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid '--timeout-ms' value: '{val}'"))?;
                if parsed == 0 {
                    return Err("'--timeout-ms' must be greater than zero".to_owned());
                }
                timeout_ms = Some(parsed);
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag for '{subcommand}': {other}")),
        }
    }

    if dry_run && probe_and_exit {
        return Err("'--dry-run' and '--probe-and-exit' are mutually exclusive".to_owned());
    }
    if verify_erofs_args.is_some() && !probe_and_exit {
        return Err("'--verify-erofs' requires '--probe-and-exit' (or 'probe-boot')".to_owned());
    }

    let config =
        config.ok_or_else(|| "required flag '--config <path>' was not provided".to_owned())?;
    let libkrun = discover_libkrun(libkrun)
        .ok_or_else(|| "libkrun not found; use --libkrun <path> or HACK_LIBKRUN_PATH".to_owned())?;
    let verify_erofs = verify_erofs_args.map(|(mount_point, rel_path)| {
        ErofsVerifySpec::new(mount_point, rel_path).with_device(erofs_device)
    });

    Ok(Command::Boot {
        config,
        libkrun,
        dry_run,
        probe_and_exit,
        verify_erofs,
        console_log,
        timeout_ms,
        json,
    })
}

fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let Some(subcommand) = iter.next() else {
        return Ok(Command::Help);
    };

    match subcommand.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "version" => {
            let mut json = false;
            for arg in iter {
                match arg.as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'version': {other}")),
                }
            }
            Ok(Command::Version { json })
        }
        "host-check" => {
            let mut json = false;
            for arg in iter {
                match arg.as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'host-check': {other}")),
                }
            }
            Ok(Command::HostCheck { json })
        }
        "inspect-abi" => {
            let mut libkrun: Option<PathBuf> = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--libkrun" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                        libkrun = Some(PathBuf::from(val));
                    }
                    other => return Err(format!("unknown flag for 'inspect-abi': {other}")),
                }
            }
            let libkrun = discover_libkrun(libkrun).ok_or_else(|| {
                "libkrun not found; use --libkrun <path> or HACK_LIBKRUN_PATH".to_owned()
            })?;
            Ok(Command::InspectAbi { libkrun })
        }
        "validate-config" => {
            let mut config: Option<PathBuf> = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--config" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--config'".to_owned())?;
                        config = Some(PathBuf::from(val));
                    }
                    other => return Err(format!("unknown flag for 'validate-config': {other}")),
                }
            }
            let config = config
                .ok_or_else(|| "required flag '--config <path>' was not provided".to_owned())?;
            Ok(Command::ValidateConfig { config })
        }
        "build-initramfs" => {
            let mut agent: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut gzip = false;
            let mut owner_token: Option<String> = None;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--agent" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--agent'".to_owned())?;
                        agent = Some(PathBuf::from(val));
                    }
                    "--out" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--out'".to_owned())?;
                        out = Some(PathBuf::from(val));
                    }
                    "--gzip" => gzip = true,
                    "--owner-token" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing token after '--owner-token'".to_owned())?;
                        owner_token = Some(val);
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'build-initramfs': {other}")),
                }
            }
            let agent = agent
                .ok_or_else(|| "required flag '--agent <path>' was not provided".to_owned())?;
            let out =
                out.ok_or_else(|| "required flag '--out <path>' was not provided".to_owned())?;
            Ok(Command::BuildInitramfs {
                agent,
                out,
                gzip,
                owner_token,
                json,
            })
        }
        "stage-rootfs" => {
            let mut agent: Option<PathBuf> = None;
            let mut out_dir: Option<PathBuf> = None;
            let mut owner_token: Option<String> = None;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--agent" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--agent'".to_owned())?;
                        agent = Some(PathBuf::from(val));
                    }
                    "--out-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--out-dir'".to_owned())?;
                        out_dir = Some(PathBuf::from(val));
                    }
                    "--owner-token" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing token after '--owner-token'".to_owned())?;
                        owner_token = Some(val);
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stage-rootfs': {other}")),
                }
            }
            let agent = agent
                .ok_or_else(|| "required flag '--agent <path>' was not provided".to_owned())?;
            let out_dir = out_dir
                .ok_or_else(|| "required flag '--out-dir <dir>' was not provided".to_owned())?;
            Ok(Command::StageRootfs {
                agent,
                out_dir,
                owner_token,
                json,
            })
        }
        "boot" => parse_boot_flags("boot", false, iter),
        "probe-boot" => parse_boot_flags("probe-boot", true, iter),
        "run-container" => parse_run_container_flags(iter),
        "bench-stack" => parse_bench_stack_flags(iter),
        "machine" => parse_machine_flags(iter),
        "stack" => parse_stack_flags(iter),
        "--internal-vmm-machine-worker" => {
            let mut machine_dir: Option<PathBuf> = None;
            let mut libkrun: Option<PathBuf> = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--machine-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--machine-dir'".to_owned())?;
                        machine_dir = Some(PathBuf::from(val));
                    }
                    "--libkrun" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                        libkrun = Some(PathBuf::from(val));
                    }
                    other => {
                        return Err(format!(
                            "unknown flag for '--internal-vmm-machine-worker': {other}"
                        ));
                    }
                }
            }
            let machine_dir = machine_dir
                .ok_or_else(|| "required flag '--machine-dir <dir>' was not provided".to_owned())?;
            let libkrun = libkrun
                .ok_or_else(|| "required flag '--libkrun <path>' was not provided".to_owned())?;
            Ok(Command::InternalVmmMachineWorker {
                machine_dir,
                libkrun,
            })
        }
        "--internal-vmm-stack-worker" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut libkrun: Option<PathBuf> = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--libkrun" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                        libkrun = Some(PathBuf::from(val));
                    }
                    other => {
                        return Err(format!(
                            "unknown flag for '--internal-vmm-stack-worker': {other}"
                        ));
                    }
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            let libkrun = libkrun
                .ok_or_else(|| "required flag '--libkrun <path>' was not provided".to_owned())?;
            Ok(Command::InternalVmmStackWorker { state_dir, libkrun })
        }
        "--internal-vmm-port-proxy" => {
            let mut spec: Option<PathBuf> = None;
            let mut ready_file: Option<PathBuf> = None;
            let mut ready_fd: Option<i32> = None;
            let mut release_fd: Option<i32> = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--spec" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--spec'".to_owned())?;
                        spec = Some(PathBuf::from(val));
                    }
                    "--ready" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--ready'".to_owned())?;
                        ready_file = Some(PathBuf::from(val));
                    }
                    "--ready-fd" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing descriptor after '--ready-fd'".to_owned())?;
                        let parsed = val
                            .parse::<i32>()
                            .map_err(|_| format!("invalid '--ready-fd' value: '{val}'"))?;
                        if parsed < 3 {
                            return Err("'--ready-fd' must be >= 3".to_owned());
                        }
                        ready_fd = Some(parsed);
                    }
                    "--release-fd" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing descriptor after '--release-fd'".to_owned())?;
                        let parsed = val
                            .parse::<i32>()
                            .map_err(|_| format!("invalid '--release-fd' value: '{val}'"))?;
                        if parsed < 3 {
                            return Err("'--release-fd' must be >= 3".to_owned());
                        }
                        release_fd = Some(parsed);
                    }
                    other => {
                        return Err(format!(
                            "unknown flag for '--internal-vmm-port-proxy': {other}"
                        ));
                    }
                }
            }
            let spec =
                spec.ok_or_else(|| "required flag '--spec <path>' was not provided".to_owned())?;
            let ready = match (ready_file, ready_fd) {
                (Some(path), None) => PortProxyReadyTarget::File(path),
                (None, Some(fd)) => PortProxyReadyTarget::Fd(fd),
                (Some(_), Some(_)) => {
                    return Err("'--ready' and '--ready-fd' are mutually exclusive".to_owned());
                }
                (None, None) => {
                    return Err(
                        "required flag '--ready <path>' or '--ready-fd <fd>' was not provided"
                            .to_owned(),
                    );
                }
            };
            if let (PortProxyReadyTarget::Fd(rfd), Some(rel_fd)) = (&ready, release_fd)
                && *rfd == rel_fd
            {
                return Err("'--ready-fd' and '--release-fd' must be distinct".to_owned());
            }
            Ok(Command::InternalVmmPortProxy {
                spec,
                ready,
                release_fd,
            })
        }
        "--internal-vmm-worker" => {
            let mut config: Option<PathBuf> = None;
            let mut libkrun: Option<PathBuf> = None;
            let mut console_log: Option<PathBuf> = None;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--config" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--config'".to_owned())?;
                        config = Some(PathBuf::from(val));
                    }
                    "--libkrun" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                        libkrun = Some(PathBuf::from(val));
                    }
                    "--console-log" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--console-log'".to_owned())?;
                        console_log = Some(PathBuf::from(val));
                    }
                    other => {
                        return Err(format!("unknown flag for '--internal-vmm-worker': {other}"));
                    }
                }
            }
            let config = config
                .ok_or_else(|| "required flag '--config <path>' was not provided".to_owned())?;
            let libkrun = libkrun
                .ok_or_else(|| "required flag '--libkrun <path>' was not provided".to_owned())?;
            Ok(Command::InternalVmmWorker {
                config,
                libkrun,
                console_log,
            })
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn parse_run_container_flags<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut config: Option<PathBuf> = None;
    let mut libkrun: Option<PathBuf> = None;
    let mut erofs_devices: Vec<String> = Vec::new();
    let mut env: Vec<String> = Vec::new();
    let mut workdir = DEFAULT_CONTAINER_WORKDIR.to_owned();
    let mut memory_max_bytes: Option<u64> = None;
    let mut warm_repeat: u32 = 0;
    let mut trim_memory = false;
    let mut console_log: Option<PathBuf> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut max_output_bytes: u32 = DEFAULT_CONTAINER_MAX_OUTPUT_BYTES;
    let mut json = false;
    let mut argv: Vec<String> = Vec::new();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--" => {
                argv.extend(iter);
                break;
            }
            "--config" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--config'".to_owned())?;
                config = Some(PathBuf::from(val));
            }
            "--libkrun" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                libkrun = Some(PathBuf::from(val));
            }
            "--erofs-device" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing device path after '--erofs-device'".to_owned())?;
                erofs_devices.push(val);
            }
            "--workdir" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing directory after '--workdir'".to_owned())?;
                workdir = val;
            }
            "--env" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing KEY=VALUE after '--env'".to_owned())?;
                env.push(val);
            }
            "--memory-max-mib" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing MiB count after '--memory-max-mib'".to_owned())?;
                let mib = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid '--memory-max-mib' value: '{val}'"))?;
                if mib == 0 {
                    return Err("'--memory-max-mib' must be greater than zero".to_owned());
                }
                let bytes = mib
                    .checked_mul(1024 * 1024)
                    .ok_or_else(|| format!("'--memory-max-mib' value overflows bytes: '{val}'"))?;
                memory_max_bytes = Some(bytes);
            }
            "--warm-repeat" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing count after '--warm-repeat'".to_owned())?;
                warm_repeat = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid '--warm-repeat' value: '{val}'"))?;
            }
            "--trim-memory" => trim_memory = true,
            "--console-log" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--console-log'".to_owned())?;
                console_log = Some(PathBuf::from(val));
            }
            "--timeout-ms" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing milliseconds after '--timeout-ms'".to_owned())?;
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid '--timeout-ms' value: '{val}'"))?;
                if parsed == 0 || parsed > 600_000 {
                    return Err("'--timeout-ms' must be in 1..=600000".to_owned());
                }
                timeout_ms = Some(parsed);
            }
            "--max-output-bytes" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing byte count after '--max-output-bytes'".to_owned())?;
                let parsed = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid '--max-output-bytes' value: '{val}'"))?;
                if parsed as usize > hack_vm_protocol::MAX_FRAME {
                    return Err(format!(
                        "'--max-output-bytes' must be <= {}",
                        hack_vm_protocol::MAX_FRAME
                    ));
                }
                max_output_bytes = parsed;
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag for 'run-container': {other}")),
        }
    }

    let config =
        config.ok_or_else(|| "required flag '--config <path>' was not provided".to_owned())?;
    let libkrun = discover_libkrun(libkrun)
        .ok_or_else(|| "libkrun not found; use --libkrun <path> or HACK_LIBKRUN_PATH".to_owned())?;
    if erofs_devices.is_empty() {
        return Err(
            "at least one '--erofs-device <dev>' is required for 'run-container'".to_owned(),
        );
    }
    if argv.is_empty() {
        return Err("missing container command after '--'".to_owned());
    }

    Ok(Command::RunContainer {
        config,
        libkrun,
        erofs_devices,
        argv,
        env,
        workdir,
        memory_max_bytes,
        warm_repeat,
        trim_memory,
        console_log,
        timeout_ms,
        max_output_bytes,
        json,
    })
}

fn parse_bench_stack_flags<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut config: Option<PathBuf> = None;
    let mut libkrun: Option<PathBuf> = None;
    let mut erofs_devices: Vec<String> = Vec::new();
    let mut vsock_port = DEFAULT_STACK_VSOCK_PORT;
    let mut guest_port = DEFAULT_STACK_GUEST_PORT;
    let mut http_requests = DEFAULT_STACK_HTTP_REQUESTS;
    let mut exec_probes = DEFAULT_STACK_EXEC_PROBES;
    let mut memory_max_mib: u32 = 0;
    let mut trim_memory = false;
    let mut console_log: Option<PathBuf> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut json = false;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--config" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--config'".to_owned())?;
                config = Some(PathBuf::from(val));
            }
            "--libkrun" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                libkrun = Some(PathBuf::from(val));
            }
            "--erofs-device" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing device path after '--erofs-device'".to_owned())?;
                erofs_devices.push(val);
            }
            "--vsock-port" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing port after '--vsock-port'".to_owned())?;
                let parsed = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid '--vsock-port' value: '{val}'"))?;
                if !(1024..=65_535).contains(&parsed) || parsed == DEFAULT_CONTROL_VSOCK_PORT {
                    return Err("'--vsock-port' must be in 1024..=65535 and not 5000".to_owned());
                }
                vsock_port = parsed;
            }
            "--guest-port" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing port after '--guest-port'".to_owned())?;
                let parsed = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid '--guest-port' value: '{val}'"))?;
                if parsed == 0 {
                    return Err("'--guest-port' must be in 1..=65535".to_owned());
                }
                guest_port = parsed;
            }
            "--http-requests" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing count after '--http-requests'".to_owned())?;
                let parsed = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid '--http-requests' value: '{val}'"))?;
                if parsed == 0 || parsed > 10_000 {
                    return Err("'--http-requests' must be in 1..=10000".to_owned());
                }
                http_requests = parsed;
            }
            "--exec-probes" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing count after '--exec-probes'".to_owned())?;
                let parsed = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid '--exec-probes' value: '{val}'"))?;
                if parsed == 0 || parsed > 1_000 {
                    return Err("'--exec-probes' must be in 1..=1000".to_owned());
                }
                exec_probes = parsed;
            }
            "--memory-max-mib" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing MiB count after '--memory-max-mib'".to_owned())?;
                memory_max_mib = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid '--memory-max-mib' value: '{val}'"))?;
            }
            "--trim-memory" => trim_memory = true,
            "--console-log" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing path after '--console-log'".to_owned())?;
                console_log = Some(PathBuf::from(val));
            }
            "--timeout-ms" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "missing milliseconds after '--timeout-ms'".to_owned())?;
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid '--timeout-ms' value: '{val}'"))?;
                if parsed == 0 || parsed > 600_000 {
                    return Err("'--timeout-ms' must be in 1..=600000".to_owned());
                }
                timeout_ms = Some(parsed);
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag for 'bench-stack': {other}")),
        }
    }

    let config =
        config.ok_or_else(|| "required flag '--config <path>' was not provided".to_owned())?;
    let libkrun = discover_libkrun(libkrun)
        .ok_or_else(|| "libkrun not found; use --libkrun <path> or HACK_LIBKRUN_PATH".to_owned())?;
    if erofs_devices.is_empty() {
        return Err("at least one '--erofs-device <dev>' is required for 'bench-stack'".to_owned());
    }

    Ok(Command::BenchStack {
        config,
        libkrun,
        erofs_devices,
        vsock_port,
        guest_port,
        http_requests,
        exec_probes,
        memory_max_mib,
        trim_memory,
        console_log,
        timeout_ms,
        json,
    })
}

fn parse_bool_flag_value(flag: &str, raw: &str) -> Result<bool, String> {
    match raw {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(format!(
            "invalid boolean value '{other}' for '{flag}'; expected true or false"
        )),
    }
}

fn parse_timeout_ms_flag(val: &str) -> Result<Duration, String> {
    let parsed = val
        .parse::<u64>()
        .map_err(|_| format!("invalid '--timeout-ms' value: '{val}'"))?;
    if parsed == 0 || parsed > 600_000 {
        return Err("'--timeout-ms' must be in 1..=600000".to_owned());
    }
    Ok(Duration::from_millis(parsed))
}

fn parse_machine_flags<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let Some(action) = iter.next() else {
        return Err(
            "missing machine subcommand; expected create, start, stop, delete, update, or status"
                .to_owned(),
        );
    };

    match action.as_str() {
        "create" => {
            let mut root: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut cpus: u8 = 2;
            let mut memory_mib: u32 = 512;
            let mut storage_disk: Option<PathBuf> = None;
            let mut overlay_disk: Option<PathBuf> = None;
            let mut storage_gib: u64 = DEFAULT_STORAGE_GIB;
            let mut overlay_gib: u64 = DEFAULT_OVERLAY_GIB;
            let mut rootfs: Option<PathBuf> = None;
            let mut agent: Option<PathBuf> = None;
            let mut data_dir: Option<PathBuf> = None;
            let mut labels: BTreeMap<String, String> = BTreeMap::new();
            let mut volumes: Vec<VolumeArg> = Vec::new();
            let mut expose_sockets: Vec<ExposeSocketArg> = Vec::new();
            let mut mount_sockets: Vec<MountSocketArg> = Vec::new();
            let mut net_mode = NetworkMode::Isolated;
            let mut allow_hosts: Vec<String> = Vec::new();
            let mut allow_cidrs: Vec<String> = Vec::new();
            let mut rosetta = false;
            let mut json = false;

            let mut peekable = iter.peekable();
            while let Some(arg) = peekable.next() {
                if let Some(val) = arg.strip_prefix("--rosetta=") {
                    rosetta = parse_bool_flag_value("--rosetta", val)?;
                    continue;
                }
                match arg.as_str() {
                    "--root" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing directory after '--root'".to_owned())?;
                        root = Some(PathBuf::from(val));
                    }
                    "--name" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing machine name after '--name'".to_owned())?;
                        name = Some(val);
                    }
                    "--cpus" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing vCPU count after '--cpus'".to_owned())?;
                        cpus = val
                            .parse::<u8>()
                            .map_err(|_| format!("invalid '--cpus' value: '{val}'"))?;
                    }
                    "--mem" | "--memory-mib" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| format!("missing MiB count after '{arg}'"))?;
                        memory_mib = val
                            .parse::<u32>()
                            .map_err(|_| format!("invalid '{arg}' value: '{val}'"))?;
                    }
                    "--storage-disk" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing path after '--storage-disk'".to_owned())?;
                        storage_disk = Some(PathBuf::from(val));
                    }
                    "--overlay-disk" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing path after '--overlay-disk'".to_owned())?;
                        overlay_disk = Some(PathBuf::from(val));
                    }
                    "--storage-gib" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing GiB count after '--storage-gib'".to_owned())?;
                        storage_gib = val
                            .parse::<u64>()
                            .map_err(|_| format!("invalid '--storage-gib' value: '{val}'"))?;
                    }
                    "--overlay-gib" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing GiB count after '--overlay-gib'".to_owned())?;
                        overlay_gib = val
                            .parse::<u64>()
                            .map_err(|_| format!("invalid '--overlay-gib' value: '{val}'"))?;
                    }
                    "--rootfs" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing directory after '--rootfs'".to_owned())?;
                        rootfs = Some(PathBuf::from(val));
                    }
                    "--agent" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing path after '--agent'".to_owned())?;
                        agent = Some(PathBuf::from(val));
                    }
                    "--data-dir" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing directory after '--data-dir'".to_owned())?;
                        data_dir = Some(PathBuf::from(val));
                    }
                    "--label" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing KEY=VALUE after '--label'".to_owned())?;
                        let (k, v) = parse_label_arg(&val).map_err(|e| e.to_string())?;
                        labels.insert(k, v);
                    }
                    "--volume" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing spec after '--volume'".to_owned())?;
                        volumes.push(parse_volume_arg(&val).map_err(|e| e.to_string())?);
                    }
                    "--expose-socket" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing spec after '--expose-socket'".to_owned())?;
                        expose_sockets
                            .push(parse_expose_socket_arg(&val).map_err(|e| e.to_string())?);
                    }
                    "--mount-socket" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing spec after '--mount-socket'".to_owned())?;
                        mount_sockets
                            .push(parse_mount_socket_arg(&val).map_err(|e| e.to_string())?);
                    }
                    "--net-mode" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing mode after '--net-mode'".to_owned())?;
                        net_mode = NetworkMode::parse(&val).map_err(|e| e.to_string())?;
                    }
                    "--allow-host" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing hostname after '--allow-host'".to_owned())?;
                        allow_hosts.push(val);
                    }
                    "--allow-cidr" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing CIDR after '--allow-cidr'".to_owned())?;
                        allow_cidrs.push(val);
                    }
                    "--rosetta" => {
                        if let Some(next_val) = peekable.peek()
                            && matches!(next_val.as_str(), "true" | "false" | "1" | "0")
                        {
                            let raw = peekable.next().unwrap_or_default();
                            rosetta = parse_bool_flag_value("--rosetta", &raw)?;
                        } else {
                            rosetta = true;
                        }
                    }
                    "--no-rosetta" => rosetta = false,
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'machine create': {other}")),
                }
            }

            let root =
                root.ok_or_else(|| "required flag '--root <dir>' was not provided".to_owned())?;
            let name =
                name.ok_or_else(|| "required flag '--name <name>' was not provided".to_owned())?;

            Ok(Command::Machine {
                subcommand: MachineCommand::Create(Box::new(MachineCreateRequest {
                    root,
                    name,
                    cpus,
                    memory_mib,
                    storage_disk,
                    overlay_disk,
                    storage_gib,
                    overlay_gib,
                    rootfs,
                    agent,
                    data_dir,
                    labels,
                    volumes,
                    expose_sockets,
                    mount_sockets,
                    net_mode,
                    allow_hosts,
                    allow_cidrs,
                    rosetta,
                })),
                json,
            })
        }
        "start" => {
            let mut boot_agent = None;
            let mut root: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut libkrun: Option<PathBuf> = None;
            let mut data_dir: Option<PathBuf> = None;
            let mut timeout = DEFAULT_MACHINE_START_TIMEOUT;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--root" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--root'".to_owned())?;
                        root = Some(PathBuf::from(val));
                    }
                    "--name" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing machine name after '--name'".to_owned())?;
                        name = Some(val);
                    }
                    "--libkrun" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                        libkrun = Some(PathBuf::from(val));
                    }
                    "--data-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--data-dir'".to_owned())?;
                        data_dir = Some(PathBuf::from(val));
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        timeout = parse_timeout_ms_flag(&val)?;
                    }
                    "--json" => json = true,
                    "--boot-agent" if boot_agent.is_none() => {
                        boot_agent = Some(BootAgent {
                            path: PathBuf::from(iter.next().ok_or("missing boot agent path")?),
                            sha256: iter.next().ok_or("missing boot agent SHA-256")?,
                            machine_sha256: iter.next().ok_or("missing machine SHA-256")?,
                        });
                    }
                    other => return Err(format!("unknown flag for 'machine start': {other}")),
                }
            }
            let root =
                root.ok_or_else(|| "required flag '--root <dir>' was not provided".to_owned())?;
            let name =
                name.ok_or_else(|| "required flag '--name <name>' was not provided".to_owned())?;
            let libkrun_path = discover_libkrun(libkrun).ok_or_else(|| {
                "libkrun not found; use --libkrun <path> or HACK_LIBKRUN_PATH".to_owned()
            })?;
            Ok(Command::Machine {
                subcommand: MachineCommand::Start(MachineStartOptions {
                    boot_agent,
                    root,
                    name,
                    libkrun_path,
                    data_dir,
                    timeout,
                }),
                json,
            })
        }
        "stop" => {
            let mut root: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut timeout = DEFAULT_MACHINE_STOP_TIMEOUT;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--root" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--root'".to_owned())?;
                        root = Some(PathBuf::from(val));
                    }
                    "--name" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing machine name after '--name'".to_owned())?;
                        name = Some(val);
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        timeout = parse_timeout_ms_flag(&val)?;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'machine stop': {other}")),
                }
            }
            let root =
                root.ok_or_else(|| "required flag '--root <dir>' was not provided".to_owned())?;
            let name =
                name.ok_or_else(|| "required flag '--name <name>' was not provided".to_owned())?;
            Ok(Command::Machine {
                subcommand: MachineCommand::Stop(MachineStopOptions {
                    root,
                    name,
                    timeout,
                }),
                json,
            })
        }
        "delete" => {
            let mut root: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut force = false;
            let mut timeout = DEFAULT_MACHINE_STOP_TIMEOUT;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--root" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--root'".to_owned())?;
                        root = Some(PathBuf::from(val));
                    }
                    "--name" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing machine name after '--name'".to_owned())?;
                        name = Some(val);
                    }
                    "--force" => force = true,
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        timeout = parse_timeout_ms_flag(&val)?;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'machine delete': {other}")),
                }
            }
            let root =
                root.ok_or_else(|| "required flag '--root <dir>' was not provided".to_owned())?;
            let name =
                name.ok_or_else(|| "required flag '--name <name>' was not provided".to_owned())?;
            Ok(Command::Machine {
                subcommand: MachineCommand::Delete(MachineDeleteOptions {
                    root,
                    name,
                    force,
                    timeout,
                }),
                json,
            })
        }
        "update" => {
            let mut root: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut rosetta: Option<bool> = None;
            let mut json = false;
            let mut peekable = iter.peekable();
            while let Some(arg) = peekable.next() {
                if let Some(val) = arg.strip_prefix("--rosetta=") {
                    rosetta = Some(parse_bool_flag_value("--rosetta", val)?);
                    continue;
                }
                match arg.as_str() {
                    "--root" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing directory after '--root'".to_owned())?;
                        root = Some(PathBuf::from(val));
                    }
                    "--name" => {
                        let val = peekable
                            .next()
                            .ok_or_else(|| "missing machine name after '--name'".to_owned())?;
                        name = Some(val);
                    }
                    "--rosetta" => {
                        if let Some(next_val) = peekable.peek()
                            && matches!(next_val.as_str(), "true" | "false" | "1" | "0")
                        {
                            let raw = peekable.next().unwrap_or_default();
                            rosetta = Some(parse_bool_flag_value("--rosetta", &raw)?);
                        } else {
                            rosetta = Some(true);
                        }
                    }
                    "--no-rosetta" => rosetta = Some(false),
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'machine update': {other}")),
                }
            }
            let root =
                root.ok_or_else(|| "required flag '--root <dir>' was not provided".to_owned())?;
            let name =
                name.ok_or_else(|| "required flag '--name <name>' was not provided".to_owned())?;
            Ok(Command::Machine {
                subcommand: MachineCommand::Update(MachineUpdateOptions {
                    root,
                    name,
                    rosetta,
                }),
                json,
            })
        }
        "status" => {
            let mut root: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--root" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--root'".to_owned())?;
                        root = Some(PathBuf::from(val));
                    }
                    "--name" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing machine name after '--name'".to_owned())?;
                        name = Some(val);
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'machine status': {other}")),
                }
            }
            let root =
                root.ok_or_else(|| "required flag '--root <dir>' was not provided".to_owned())?;
            let name =
                name.ok_or_else(|| "required flag '--name <name>' was not provided".to_owned())?;
            Ok(Command::Machine {
                subcommand: MachineCommand::Status { root, name },
                json,
            })
        }
        other => Err(format!(
            "unknown machine subcommand '{other}'; expected create, start, stop, delete, update, or status"
        )),
    }
}

fn parse_stack_flags<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let Some(action) = iter.next() else {
        return Err(
            "missing stack subcommand; expected up, ps, exec, freeze, thaw, or down".to_owned(),
        );
    };

    match action.as_str() {
        "up" => {
            let mut manifest_path: Option<PathBuf> = None;
            let mut state_dir: Option<PathBuf> = None;
            let mut libkrun: Option<PathBuf> = None;
            let mut timeout = DEFAULT_STACK_UP_TIMEOUT;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--manifest" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--manifest'".to_owned())?;
                        manifest_path = Some(PathBuf::from(val));
                    }
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--libkrun" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing path after '--libkrun'".to_owned())?;
                        libkrun = Some(PathBuf::from(val));
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        timeout = parse_timeout_ms_flag(&val)?;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack up': {other}")),
                }
            }
            let manifest_path = manifest_path
                .ok_or_else(|| "required flag '--manifest <path>' was not provided".to_owned())?;
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            let libkrun_path = discover_libkrun(libkrun).ok_or_else(|| {
                "libkrun not found; use --libkrun <path> or HACK_LIBKRUN_PATH".to_owned()
            })?;
            Ok(Command::Stack {
                subcommand: StackCommand::Up(StackUpOptions {
                    manifest_path,
                    state_dir,
                    libkrun_path,
                    timeout,
                }),
                json,
            })
        }
        "ps" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack ps': {other}")),
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            Ok(Command::Stack {
                subcommand: StackCommand::Ps { state_dir },
                json,
            })
        }
        "exec" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut service: Option<String> = None;
            let mut workdir = None;
            let mut private = false;
            let mut separator = false;
            let mut env: Vec<String> = Vec::new();
            let mut timeout_ms = DEFAULT_STACK_EXEC_TIMEOUT_MS;
            let mut max_output_bytes = DEFAULT_STACK_EXEC_MAX_OUTPUT_BYTES;
            let mut json = false;
            let mut argv: Vec<String> = Vec::new();

            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--request-stdin" if !private => private = true,
                    "--" => {
                        separator = true;
                        argv.extend(iter);
                        break;
                    }
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--service" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing service id after '--service'".to_owned())?;
                        service = Some(val);
                    }
                    "--workdir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--workdir'".to_owned())?;
                        workdir = Some(val);
                    }
                    "--env" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing KEY=VALUE after '--env'".to_owned())?;
                        env.push(val);
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        let parsed = val
                            .parse::<u32>()
                            .map_err(|_| format!("invalid '--timeout-ms' value: '{val}'"))?;
                        if parsed == 0 || parsed > 600_000 {
                            return Err("'--timeout-ms' must be in 1..=600000".to_owned());
                        }
                        timeout_ms = parsed;
                    }
                    "--max-output-bytes" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing byte count after '--max-output-bytes'".to_owned()
                        })?;
                        let parsed = val
                            .parse::<u32>()
                            .map_err(|_| format!("invalid '--max-output-bytes' value: '{val}'"))?;
                        if parsed as usize > hack_vm_protocol::MAX_FRAME {
                            return Err(format!(
                                "'--max-output-bytes' must be <= {}",
                                hack_vm_protocol::MAX_FRAME
                            ));
                        }
                        max_output_bytes = parsed;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack exec': {other}")),
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            let service = service
                .ok_or_else(|| "required flag '--service <id>' was not provided".to_owned())?;
            if private && (!json || separator || !env.is_empty() || workdir.is_some()) {
                return Err(
                    "private exec requires --json and accepts command input only on stdin"
                        .to_owned(),
                );
            }
            if !private && argv.is_empty() {
                return Err("missing exec command after '--'".to_owned());
            }
            let options = StackExecOptions {
                state_dir,
                service,
                argv,
                env,
                workdir: workdir.unwrap_or_default(),
                timeout_ms,
                max_output_bytes,
            };
            Ok(Command::Stack {
                subcommand: if private {
                    StackCommand::PrivateExec(options)
                } else {
                    StackCommand::Exec(options)
                },
                json,
            })
        }
        "logs" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut service: Option<String> = None;
            let mut tail_lines = DEFAULT_STACK_LOGS_TAIL_LINES;
            let mut max_bytes = DEFAULT_STACK_LOGS_MAX_BYTES;
            let mut timeout_ms = DEFAULT_STACK_LOGS_TIMEOUT_MS;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--service" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing service id after '--service'".to_owned())?;
                        service = Some(val);
                    }
                    "--tail" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing line count after '--tail'".to_owned())?;
                        tail_lines = val
                            .parse::<u32>()
                            .map_err(|_| format!("invalid '--tail' value: '{val}'"))?;
                    }
                    "--max-bytes" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing byte count after '--max-bytes'".to_owned())?;
                        max_bytes = val
                            .parse::<u32>()
                            .map_err(|_| format!("invalid '--max-bytes' value: '{val}'"))?;
                        if max_bytes == 0 {
                            return Err("'--max-bytes' must be greater than zero".to_owned());
                        }
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        let parsed = val
                            .parse::<u32>()
                            .map_err(|_| format!("invalid '--timeout-ms' value: '{val}'"))?;
                        if parsed == 0 {
                            return Err("'--timeout-ms' must be greater than zero".to_owned());
                        }
                        timeout_ms = parsed;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack logs': {other}")),
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            Ok(Command::Stack {
                subcommand: StackCommand::Logs(StackLogsOptions {
                    state_dir,
                    service,
                    tail_lines,
                    max_bytes,
                    timeout_ms,
                }),
                json,
            })
        }
        "freeze" | "thaw" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut service: Option<String> = None;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--service" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing service id after '--service'".to_owned())?;
                        service = Some(val);
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack {action}': {other}")),
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            let opts = StackServiceToggleOptions { state_dir, service };
            let subcommand = if action == "freeze" {
                StackCommand::Freeze(opts)
            } else {
                StackCommand::Thaw(opts)
            };
            Ok(Command::Stack { subcommand, json })
        }
        "restart" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut service: Option<String> = None;
            let mut timeout = DEFAULT_STACK_UP_TIMEOUT;
            let mut private = false;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--manifest-stdin" if !private => private = true,
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--service" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing service id after '--service'".to_owned())?;
                        service = Some(val);
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        timeout = parse_timeout_ms_flag(&val)?;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack restart': {other}")),
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            let options = StackRestartOptions {
                state_dir,
                service,
                timeout,
            };
            let subcommand = StackCommand::Restart {
                options,
                manifest_stdin: private,
            };
            Ok(Command::Stack { subcommand, json })
        }
        "down" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut timeout = DEFAULT_STACK_DOWN_TIMEOUT;
            let mut json = false;
            while let Some(arg) = iter.next() {
                match arg.as_str() {
                    "--state-dir" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| "missing directory after '--state-dir'".to_owned())?;
                        state_dir = Some(PathBuf::from(val));
                    }
                    "--timeout-ms" => {
                        let val = iter.next().ok_or_else(|| {
                            "missing milliseconds after '--timeout-ms'".to_owned()
                        })?;
                        timeout = parse_timeout_ms_flag(&val)?;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'stack down': {other}")),
                }
            }
            let state_dir = state_dir
                .ok_or_else(|| "required flag '--state-dir <dir>' was not provided".to_owned())?;
            Ok(Command::Stack {
                subcommand: StackCommand::Down(StackDownOptions { state_dir, timeout }),
                json,
            })
        }
        other => Err(format!(
            "unknown stack subcommand '{other}'; expected up, ps, exec, logs, freeze, thaw, restart, or down"
        )),
    }
}

fn read_bounded_file(path: &Path) -> Result<String, VmmError> {
    let file = File::open(path).map_err(|source| VmmError::Io {
        context: "opening config file",
        source,
    })?;
    let mut limited = file.take(MAX_CONFIG_FILE_BYTES + 1);
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|source| VmmError::Io {
            context: "reading config file",
            source,
        })?;
    if bytes.len() as u64 > MAX_CONFIG_FILE_BYTES {
        return Err(VmmError::invalid_input(
            "config",
            format!("config file exceeds {MAX_CONFIG_FILE_BYTES} bytes"),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| VmmError::invalid_input("config", "config file must be valid UTF-8"))
}

fn load_and_validate_config(config_path: &Path) -> Result<VmConfig, VmmError> {
    let raw = read_bounded_file(config_path)?;
    let parsed: VmConfig = serde_json::from_str(&raw).map_err(|err| VmmError::Json {
        context: "parsing VmConfig JSON",
        reason: err.to_string(),
    })?;
    parsed.validate()?;
    Ok(parsed)
}

fn usage() -> &'static str {
    "Usage:\n\
     \x20 hack-vmm version [--json]\n\
     \x20 hack-vmm host-check [--json]\n\
     \x20 hack-vmm inspect-abi [--libkrun <path>]\n\
     \x20 hack-vmm validate-config --config <path>\n\
     \x20 hack-vmm build-initramfs --agent <path> --out <path> [--gzip] [--owner-token <tok>] [--json]\n\
     \x20 hack-vmm stage-rootfs --agent <path> --out-dir <dir> [--owner-token <tok>] [--json]\n\
     \x20 hack-vmm boot --config <path> [--libkrun <path>] [--dry-run] [--probe-and-exit] [--verify-erofs <mount> <rel>] [--erofs-device <dev>] [--console-log <path>] [--timeout-ms <ms>] [--json]\n\
     \x20 hack-vmm probe-boot --config <path> [--libkrun <path>] [--verify-erofs <mount> <rel>] [--erofs-device <dev>] [--console-log <path>] [--timeout-ms <ms>] [--json]\n\
     \x20 hack-vmm run-container --config <path> [--libkrun <path>] --erofs-device <dev>... [--workdir <path>] [--env <K=V>...] [--memory-max-mib <N>] [--warm-repeat <N>] [--trim-memory] [--console-log <path>] [--timeout-ms <ms>] [--max-output-bytes <N>] [--json] -- <cmd...>\n\
     \x20 hack-vmm bench-stack --config <path> [--libkrun <path>] --erofs-device <dev>... [--vsock-port <port>] [--guest-port <port>] [--http-requests <N>] [--exec-probes <N>] [--memory-max-mib <N>] [--trim-memory] [--console-log <path>] [--timeout-ms <ms>] [--json]\n\
     \x20 hack-vmm machine create --root <dir> --name <name> [--cpus <N>] [--mem <MiB>] [--storage-disk <path>] [--overlay-disk <path>] [--storage-gib <N>] [--overlay-gib <N>] [--rootfs <dir>] [--agent <path>] [--data-dir <dir>] [--label <k=v>...] [--volume <host:guest[:ro]>...] [--expose-socket <guest[:host]>...] [--mount-socket <host:guest>...] [--net-mode <mode>] [--allow-host <host>...] [--allow-cidr <cidr>...] [--rosetta] [--json]\n\
     \x20 hack-vmm machine <start|stop|delete|update|status> --root <dir> --name <name> [flags] [--json]\n\
     \x20 hack-vmm stack <up|ps|exec|freeze|thaw|restart|down> --state-dir <dir> [flags] [--json]\n\
     \n\
     When --libkrun is omitted, hack-vmm resolves HACK_LIBKRUN_PATH, loader library paths, then standard directories.\n"
}

fn run_command(cmd: Command) -> Result<(String, ExitCode), VmmError> {
    match cmd {
        Command::Help => Ok((usage().to_owned(), ExitCode::SUCCESS)),
        Command::Version { json } => {
            if json {
                let payload = VersionOutput {
                    name: "hack-vmm",
                    version: CRATE_VERSION,
                    protocol_version: hack_vm_protocol::VERSION,
                };
                let text =
                    serde_json::to_string_pretty(&payload).map_err(|err| VmmError::Json {
                        context: "serializing version output",
                        reason: err.to_string(),
                    })?;
                Ok((format!("{text}\n"), ExitCode::SUCCESS))
            } else {
                Ok((
                    format!(
                        "hack-vmm {} (protocol v{})\n",
                        CRATE_VERSION,
                        hack_vm_protocol::VERSION
                    ),
                    ExitCode::SUCCESS,
                ))
            }
        }
        Command::HostCheck { json } => {
            // An unusable host is an ordinary answer. The caller decides
            // whether its command needs a new VM.
            let report = hack_vmm::host::HostReport::observe();
            let code = if report.ready {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(3)
            };
            if json {
                let text = serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                    context: "serializing host check",
                    reason: err.to_string(),
                })?;
                return Ok((format!("{text}\n"), code));
            }
            let guest = report.guest_platform.as_deref().unwrap_or("none");
            let state = report.reason.as_deref().unwrap_or("ready");
            Ok((
                format!(
                    "host {}/{}: guest {guest}: {state}\n",
                    report.os, report.arch
                ),
                code,
            ))
        }
        Command::InspectAbi { libkrun } => {
            let inspection = DlopenKrunApi::inspect_library(&libkrun)?;
            let code = if inspection.all_required_present {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            };
            let text = serde_json::to_string_pretty(&inspection).map_err(|err| VmmError::Json {
                context: "serializing ABI inspection report",
                reason: err.to_string(),
            })?;
            Ok((format!("{text}\n"), code))
        }
        Command::ValidateConfig { config } => {
            let parsed = load_and_validate_config(&config)?;
            let summary = ValidationSummary {
                valid: true,
                config_path: config.display().to_string(),
                initial_vcpus: parsed.initial_vcpus,
                max_vcpus: parsed.max_vcpus,
                initial_memory_mib: parsed.initial_memory_mib,
                max_memory_mib: parsed.max_memory_mib,
                disks: parsed.disks.len(),
                shares: parsed.shares.len(),
                vsock_bridges: parsed.vsock_bridges.len(),
                share_umask_octal: format!("{:04o}", parsed.share_umask),
            };
            let text = serde_json::to_string_pretty(&summary).map_err(|err| VmmError::Json {
                context: "serializing validation summary",
                reason: err.to_string(),
            })?;
            Ok((format!("{text}\n"), ExitCode::SUCCESS))
        }
        Command::BuildInitramfs {
            agent,
            out,
            gzip,
            owner_token,
            json,
        } => {
            let mut spec = AgentInitramfsSpec::new(agent).with_gzip(gzip);
            if let Some(tok) = owner_token {
                spec = spec.with_owner_token(tok);
            }
            let report = build_agent_initramfs(&spec, &out)?;
            if json {
                let text = serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                    context: "serializing initramfs build report",
                    reason: err.to_string(),
                })?;
                Ok((format!("{text}\n"), ExitCode::SUCCESS))
            } else {
                Ok((
                    format!(
                        "built {} ({} bytes, gzip={}, entries={}, sha256={})\n",
                        report.output_path.display(),
                        report.written_bytes,
                        report.gzip,
                        report.entry_count,
                        report.sha256_hex
                    ),
                    ExitCode::SUCCESS,
                ))
            }
        }
        Command::StageRootfs {
            agent,
            out_dir,
            owner_token,
            json,
        } => {
            let report = stage_minimal_rootfs(&agent, &out_dir, owner_token.as_deref())?;
            if json {
                let text = serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                    context: "serializing stage-rootfs report",
                    reason: err.to_string(),
                })?;
                Ok((format!("{text}\n"), ExitCode::SUCCESS))
            } else {
                Ok((
                    format!(
                        "staged {} (init={}, bytes={}, elf={}, owner_token={})\n",
                        report.root_dir.display(),
                        report.init_path.display(),
                        report.agent_bytes,
                        report.is_elf,
                        report.has_owner_token
                    ),
                    ExitCode::SUCCESS,
                ))
            }
        }
        Command::Boot {
            config,
            libkrun,
            dry_run,
            probe_and_exit,
            verify_erofs,
            console_log,
            timeout_ms,
            json,
        } => {
            let cfg = load_and_validate_config(&config)?;
            if dry_run {
                let pre_inspection = DlopenKrunApi::inspect_library(&libkrun)?;
                let loaded_api = if pre_inspection.all_required_present {
                    Some(DlopenKrunApi::load(&libkrun)?)
                } else {
                    None
                };
                let inspection = loaded_api
                    .as_ref()
                    .map_or(&pre_inspection, DlopenKrunApi::inspect_symbols);
                let report = evaluate_boot_readiness(&cfg, inspection, &config, true)?;
                let code = if report.ready {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                };
                let text = serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                    context: "serializing boot readiness report",
                    reason: err.to_string(),
                })?;
                return Ok((format!("{text}\n"), code));
            }

            if probe_and_exit {
                let options = LiveBootOptions {
                    config_path: config,
                    libkrun_path: libkrun,
                    timeout: timeout_ms
                        .map(Duration::from_millis)
                        .unwrap_or(DEFAULT_BOOT_TIMEOUT),
                    shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
                    console_log,
                    verify_erofs,
                    probe_and_exit: true,
                };
                let report = LiveBootRunner::new().run_probe(&options)?;
                if json {
                    let text =
                        serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                            context: "serializing live boot probe report",
                            reason: err.to_string(),
                        })?;
                    return Ok((format!("{text}\n"), ExitCode::SUCCESS));
                }
                let erofs_line = report
                    .erofs_verify
                    .as_ref()
                    .map(|e| {
                        format!(
                            " erofs={}({:.1}ms mount, {:.1}ms read, {}B)",
                            e.guest_path, e.mount_ms, e.read_ms, e.bytes_read
                        )
                    })
                    .unwrap_or_default();
                return Ok((
                    format!(
                        "ready=true proto=v{} caps=0x{:x} kernel={} hello={:.1}ms ready={:.1}ms total={:.1}ms{}\n",
                        report.protocol_version,
                        report.negotiated_capabilities,
                        report.facts.kernel,
                        report.spawn_to_hello_ms,
                        report.spawn_to_ready_ms,
                        report.total_ms,
                        erofs_line
                    ),
                    ExitCode::SUCCESS,
                ));
            }

            run_vmm_worker(&config, &libkrun, console_log.as_deref())?;
            Ok((String::new(), ExitCode::SUCCESS))
        }
        Command::RunContainer {
            config,
            libkrun,
            erofs_devices,
            argv,
            env,
            workdir,
            memory_max_bytes,
            warm_repeat,
            trim_memory,
            console_log,
            timeout_ms,
            max_output_bytes,
            json,
        } => {
            let options = LiveContainerOptions {
                config_path: config,
                libkrun_path: libkrun,
                erofs_devices,
                argv,
                env,
                workdir,
                memory_max_bytes,
                warm_repeat,
                trim_memory,
                console_log,
                timeout: timeout_ms
                    .map(Duration::from_millis)
                    .unwrap_or(DEFAULT_BOOT_TIMEOUT),
                shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
                max_output_bytes,
            };
            let report = LiveBootRunner::new().run_container(&options)?;
            if json {
                let text = serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                    context: "serializing live container report",
                    reason: err.to_string(),
                })?;
                return Ok((format!("{text}\n"), ExitCode::SUCCESS));
            }
            let warm_line = report
                .warm_summary
                .as_ref()
                .map(|w| {
                    format!(
                        " warm(n={},median={}us,rtt={:.1}ms)",
                        w.count, w.median_total_us, w.median_host_roundtrip_ms
                    )
                })
                .unwrap_or_default();
            let trim_line = report
                .memory_trim
                .as_ref()
                .map(|t| {
                    format!(
                        " trim(reclaimed={}KiB,{}us)",
                        t.reclaimed_available_kb, t.elapsed_us
                    )
                })
                .unwrap_or_default();
            let footprint_line = report
                .host_footprint_after_trim
                .or(report.host_footprint_after_run)
                .map(|fp| {
                    format!(
                        " host_rss={}KiB host_phys={}KiB",
                        fp.rss_kib, fp.phys_footprint_kib
                    )
                })
                .unwrap_or_default();
            let mut out = format!(
                "exit={} ready={:.1}ms cold_total={:.1}ms erofs={}us overlay={}us exec={}us{}{}{}\n",
                report.cold_run.exit_code,
                report.spawn_to_ready_ms,
                report.cold_vm_plus_container_ms,
                report.cold_run.erofs_mount_us,
                report.cold_run.overlay_mount_us,
                report.cold_run.exec_us,
                warm_line,
                trim_line,
                footprint_line,
            );
            if !report.cold_run.stdout.is_empty() {
                out.push_str(&report.cold_run.stdout);
                if !report.cold_run.stdout.ends_with('\n') {
                    out.push('\n');
                }
            }
            if !report.cold_run.stderr.is_empty() {
                out.push_str(&report.cold_run.stderr);
                if !report.cold_run.stderr.ends_with('\n') {
                    out.push('\n');
                }
            }
            Ok((out, ExitCode::SUCCESS))
        }
        Command::BenchStack {
            config,
            libkrun,
            erofs_devices,
            vsock_port,
            guest_port,
            http_requests,
            exec_probes,
            memory_max_mib,
            trim_memory,
            console_log,
            timeout_ms,
            json,
        } => {
            let options = BenchStackOptions {
                config_path: config,
                libkrun_path: libkrun,
                erofs_devices,
                web_cmd: None,
                worker_cmd: None,
                vsock_port,
                guest_port,
                http_requests,
                exec_probes,
                memory_max_mib,
                trim_memory,
                console_log,
                timeout: timeout_ms
                    .map(Duration::from_millis)
                    .unwrap_or(DEFAULT_BOOT_TIMEOUT),
                shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            };
            let report = LiveBootRunner::new().bench_stack(&options)?;
            if json {
                let text = serde_json::to_string_pretty(&report).map_err(|err| VmmError::Json {
                    context: "serializing bench-stack report",
                    reason: err.to_string(),
                })?;
                return Ok((format!("{text}\n"), ExitCode::SUCCESS));
            }
            let trim_line = report
                .memory_trim
                .as_ref()
                .map(|t| {
                    format!(
                        " trim(reclaimed={}KiB,{}us)",
                        t.reclaimed_available_kb, t.elapsed_us
                    )
                })
                .unwrap_or_default();
            let footprint_line = report
                .host_footprint_after_trim
                .or(report.host_footprint_after_stack)
                .map(|fp| {
                    format!(
                        " host_rss={}KiB host_phys={}KiB",
                        fp.rss_kib, fp.phys_footprint_kib
                    )
                })
                .unwrap_or_default();
            let out = format!(
                "ready=true boot={:.1}ms web_start={:.1}ms worker_start={:.1}ms \
                 http(n={},status={},median={:.2}ms,p95={:.2}ms) \
                 exec(n={},median={:.2}ms,guest={}us) \
                 freeze={}us thaw={}us ps_after_stop={}{}{}\n",
                report.spawn_to_ready_ms,
                report.web_start.host_roundtrip_ms,
                report.worker_start.host_roundtrip_ms,
                report.http_latency.count,
                report.http_status_code,
                report.http_latency.median_ms,
                report.http_latency.p95_ms,
                report.exec_latency.count,
                report.exec_latency.median_ms,
                report.exec_guest_median_us,
                report.freeze_us,
                report.thaw_us,
                report.ps_after_stop_count,
                trim_line,
                footprint_line,
            );
            Ok((out, ExitCode::SUCCESS))
        }
        Command::Machine { subcommand, json } => run_machine_command(subcommand, json),
        Command::Stack { subcommand, json } => run_stack_command(subcommand, json),
        Command::InternalVmmWorker {
            config,
            libkrun,
            console_log,
        } => {
            run_vmm_worker(&config, &libkrun, console_log.as_deref())?;
            Ok((String::new(), ExitCode::SUCCESS))
        }
        Command::InternalVmmMachineWorker {
            machine_dir,
            libkrun,
        } => {
            run_machine_worker(&machine_dir, &libkrun)?;
            Ok((String::new(), ExitCode::SUCCESS))
        }
        Command::InternalVmmStackWorker { state_dir, libkrun } => {
            run_stack_worker(&state_dir, &libkrun)?;
            Ok((String::new(), ExitCode::SUCCESS))
        }
        Command::InternalVmmPortProxy {
            spec,
            ready,
            release_fd,
        } => {
            let owned_release = match release_fd {
                Some(fd) => Some(adopt_inherited_pipe_fd(fd, false, "release_fd")?),
                None => None,
            };
            match ready {
                PortProxyReadyTarget::File(path) => {
                    if let Some(rel) = owned_release {
                        hack_vmm::stack_runner::await_proxy_ownership_release(rel)?;
                    }
                    run_port_proxy(&spec, &path)?;
                }
                PortProxyReadyTarget::Fd(fd) => {
                    let owned_ready = adopt_inherited_pipe_fd(fd, true, "ready_fd")?;
                    run_port_proxy_with_ready_fd(&spec, owned_ready, owned_release)?;
                }
            }
            Ok((String::new(), ExitCode::SUCCESS))
        }
    }
}

/// Adopt a parent-inherited pipe descriptor passed to `--internal-vmm-port-proxy` after
/// verifying it is `>= 3`, open, marked `FD_CLOEXEC`, actually a FIFO/pipe (`S_IFIFO`), and
/// opened with the required access direction.
///
/// Ownership contract: this private CLI helper is only invoked once per distinct `--ready-fd` /
/// `--release-fd` argument during fresh `--internal-vmm-port-proxy` startup, where the parent
/// launcher explicitly cleared `FD_CLOEXEC` on those pipe ends exclusively for this process.
fn adopt_inherited_pipe_fd(
    raw_fd: i32,
    expect_writable: bool,
    field: &'static str,
) -> Result<std::os::fd::OwnedFd, VmmError> {
    use std::os::fd::FromRawFd as _;

    if raw_fd < 3 {
        return Err(VmmError::invalid_input(
            field,
            "inherited port-proxy pipe descriptor must be >= 3",
        ));
    }
    // SAFETY: `F_GETFD` safely probes whether `raw_fd` is an open descriptor.
    let fd_flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
    if fd_flags < 0 {
        return Err(VmmError::Io {
            context: "probing inherited port-proxy pipe descriptor",
            source: io::Error::last_os_error(),
        });
    }
    // SAFETY: Setting `FD_CLOEXEC` on a verified open descriptor is safe and prevents further leaks.
    if unsafe { libc::fcntl(raw_fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0 {
        return Err(VmmError::Io {
            context: "setting FD_CLOEXEC on inherited port-proxy pipe descriptor",
            source: io::Error::last_os_error(),
        });
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `raw_fd` is open and `st` is writable.
    if unsafe { libc::fstat(raw_fd, &mut st) } != 0 {
        return Err(VmmError::Io {
            context: "statting inherited port-proxy pipe descriptor",
            source: io::Error::last_os_error(),
        });
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFIFO {
        return Err(VmmError::invalid_input(
            field,
            "inherited port-proxy descriptor must be a pipe",
        ));
    }
    // SAFETY: `F_GETFL` safely inspects the descriptor's access mode.
    let fl_flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFL) };
    if fl_flags < 0 {
        return Err(VmmError::Io {
            context: "reading access flags of inherited port-proxy pipe descriptor",
            source: io::Error::last_os_error(),
        });
    }
    let acc = fl_flags & libc::O_ACCMODE;
    let direction_ok = if expect_writable {
        acc == libc::O_WRONLY || acc == libc::O_RDWR
    } else {
        acc == libc::O_RDONLY || acc == libc::O_RDWR
    };
    if !direction_ok {
        return Err(VmmError::invalid_input(
            field,
            if expect_writable {
                "inherited port-proxy --ready-fd must be writable"
            } else {
                "inherited port-proxy --release-fd must be readable"
            },
        ));
    }
    // SAFETY: Per the internal CLI inheritance contract above, this process uniquely owns the
    // validated pipe descriptor inherited from the launcher and invokes this helper at most once
    // per distinct descriptor integer.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(raw_fd) })
}

fn serialize_pretty_json<T: Serialize>(
    value: &T,
    context: &'static str,
) -> Result<String, VmmError> {
    let text = serde_json::to_string_pretty(value).map_err(|err| VmmError::Json {
        context,
        reason: err.to_string(),
    })?;
    Ok(format!("{text}\n"))
}

fn run_machine_command(cmd: MachineCommand, json: bool) -> Result<(String, ExitCode), VmmError> {
    match cmd {
        MachineCommand::Create(req) => {
            let spec = create_machine(&req)?;
            if json {
                return Ok((
                    serialize_pretty_json(&spec, "serializing machine spec")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "created machine {} (cpus={}, mem={}MiB, storage={}GiB, overlay={}GiB, net_mode={})\n",
                    spec.name,
                    spec.cpus,
                    spec.memory_mib,
                    spec.storage_gib,
                    spec.overlay_gib,
                    spec.net_mode.as_str()
                ),
                ExitCode::SUCCESS,
            ))
        }
        MachineCommand::Start(opts) => {
            let report = start_machine(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing machine start report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "started machine {} (pid={}, boot={}, agent_sock={})\n",
                    report.name,
                    report.pid,
                    report.boot_uuid,
                    report.agent_sock.display()
                ),
                ExitCode::SUCCESS,
            ))
        }
        MachineCommand::Stop(opts) => {
            let report = stop_machine(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing machine stop report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "stopped machine {} (was_running={}, graceful={})\n",
                    report.name, report.was_running, report.graceful
                ),
                ExitCode::SUCCESS,
            ))
        }
        MachineCommand::Delete(opts) => {
            let report = delete_machine(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing machine delete report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "deleted machine {} (forced_stop={})\n",
                    report.name, report.forced_stop
                ),
                ExitCode::SUCCESS,
            ))
        }
        MachineCommand::Update(opts) => {
            let report = update_machine(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing machine update report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "updated machine {} (rosetta={}, running={}, live_applied={})\n",
                    report.name, report.rosetta, report.running, report.live_applied
                ),
                ExitCode::SUCCESS,
            ))
        }
        MachineCommand::Status { root, name } => {
            let report = status_machine(&root, &name)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing machine status report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "machine {} running={} pid={} agent_ready={}\n",
                    report.name,
                    report.running,
                    report
                        .pid
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "-".to_owned()),
                    report.agent_ready
                ),
                ExitCode::SUCCESS,
            ))
        }
    }
}

fn run_stack_command(cmd: StackCommand, json: bool) -> Result<(String, ExitCode), VmmError> {
    hack_vmm::claim::adopt().map_err(|source| VmmError::Io {
        context: "keeping the project lock of the calling command",
        source,
    })?;
    match cmd {
        StackCommand::Up(opts) => {
            let report = stack_up(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack up report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "stack {} up (worker_pid={}, services={}, forwards={})\n",
                    report.name,
                    report.worker_pid,
                    report.services.len(),
                    report.forwards.len()
                ),
                ExitCode::SUCCESS,
            ))
        }
        StackCommand::Ps { state_dir } => {
            let report = stack_ps(&state_dir)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack ps report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "stack {} running={} agent_ready={} containers={}\n",
                    report.name.as_deref().unwrap_or("-"),
                    report.running,
                    report.agent_ready,
                    report.containers.len()
                ),
                ExitCode::SUCCESS,
            ))
        }
        StackCommand::PrivateExec(opts) => {
            let report = hack_vmm::stack_runner::stack_exec_from_stdin(opts)?;
            Ok((report.to_string(), ExitCode::SUCCESS))
        }
        StackCommand::Exec(opts) => {
            let report = stack_exec(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack exec report")?,
                    ExitCode::SUCCESS,
                ));
            }
            let mut out = String::new();
            out.push_str(&report.stdout);
            if !report.stderr.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&report.stderr);
            }
            let code = u8::try_from(report.exit_code).map_or(ExitCode::FAILURE, ExitCode::from);
            Ok((out, code))
        }
        StackCommand::Logs(opts) => {
            let report = stack_logs(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack logs report")?,
                    ExitCode::SUCCESS,
                ));
            }
            let mut out = String::new();
            let multi = report.services.len() > 1;
            for entry in &report.services {
                if multi {
                    out.push_str(&format!("==> {} <==\n", entry.service));
                }
                if !entry.stdout.is_empty() {
                    out.push_str(&entry.stdout);
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                if !entry.stderr.is_empty() {
                    out.push_str(&entry.stderr);
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            Ok((out, ExitCode::SUCCESS))
        }
        StackCommand::Freeze(opts) => {
            let report = stack_freeze(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack freeze report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!("froze {} service(s)\n", report.services.len()),
                ExitCode::SUCCESS,
            ))
        }
        StackCommand::Thaw(opts) => {
            let report = stack_thaw(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack thaw report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!("thawed {} service(s)\n", report.services.len()),
                ExitCode::SUCCESS,
            ))
        }
        StackCommand::Restart {
            options: opts,
            manifest_stdin,
        } => {
            let report = if manifest_stdin {
                hack_vmm::stack_runner::stack_restart_from_stdin(&opts)?
            } else {
                stack_restart(&opts)?
            };
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack restart report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "restarted {} service(s) in stack {} ({:.1}ms)\n",
                    report.services.len(),
                    report.name,
                    report.elapsed_ms
                ),
                ExitCode::SUCCESS,
            ))
        }
        StackCommand::Down(opts) => {
            let report = stack_down(&opts)?;
            if json {
                return Ok((
                    serialize_pretty_json(&report, "serializing stack down report")?,
                    ExitCode::SUCCESS,
                ));
            }
            Ok((
                format!(
                    "stack {} down (was_running={}, graceful={}, containers_stopped={})\n",
                    report.name.as_deref().unwrap_or("-"),
                    report.was_running,
                    report.graceful,
                    report.containers_stopped.len()
                ),
                ExitCode::SUCCESS,
            ))
        }
    }
}

fn main() -> ExitCode {
    let cmd = match parse_args(env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(msg) => {
            let _ = io::Write::write_all(
                &mut io::stderr(),
                format!("error: {msg}\n{}", usage()).as_bytes(),
            );
            return ExitCode::from(2);
        }
    };

    match run_command(cmd) {
        Ok((output, code)) => {
            let _ = io::Write::write_all(&mut io::stdout(), output.as_bytes());
            code
        }
        Err(err) => {
            let _ = io::Write::write_all(&mut io::stderr(), format!("error: {err}\n").as_bytes());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vmm::{
        initramfs::verify_newc_cpio,
        krun::{AbiInspection, AbiSymbolStatus, OPTIONAL_SYMBOLS, REQUIRED_SYMBOLS},
    };
    use std::fs;

    #[test]
    fn parses_all_cli_subcommands_and_rejects_bad_flags() {
        assert_eq!(parse_args(Vec::<String>::new()), Ok(Command::Help));
        assert_eq!(
            parse_args(["version".to_owned()]),
            Ok(Command::Version { json: false })
        );
        assert_eq!(
            parse_args(["version".to_owned(), "--json".to_owned()]),
            Ok(Command::Version { json: true })
        );
        assert_eq!(
            parse_args([
                "inspect-abi".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned()
            ]),
            Ok(Command::InspectAbi {
                libkrun: PathBuf::from("/tmp/libkrun.dylib")
            })
        );
        assert_eq!(
            parse_args([
                "validate-config".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned()
            ]),
            Ok(Command::ValidateConfig {
                config: PathBuf::from("/tmp/vm.json")
            })
        );
        assert_eq!(
            parse_args([
                "build-initramfs".to_owned(),
                "--agent".to_owned(),
                "/tmp/hack-vm-agent".to_owned(),
                "--out".to_owned(),
                "/tmp/initramfs.cpio.gz".to_owned(),
                "--gzip".to_owned(),
                "--owner-token".to_owned(),
                "tok-42".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::BuildInitramfs {
                agent: PathBuf::from("/tmp/hack-vm-agent"),
                out: PathBuf::from("/tmp/initramfs.cpio.gz"),
                gzip: true,
                owner_token: Some("tok-42".to_owned()),
                json: true,
            })
        );
        assert_eq!(
            parse_args([
                "stage-rootfs".to_owned(),
                "--agent".to_owned(),
                "/tmp/hack-vm-agent".to_owned(),
                "--out-dir".to_owned(),
                "/tmp/rootfs".to_owned(),
                "--owner-token".to_owned(),
                "tok-9".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::StageRootfs {
                agent: PathBuf::from("/tmp/hack-vm-agent"),
                out_dir: PathBuf::from("/tmp/rootfs"),
                owner_token: Some("tok-9".to_owned()),
                json: true,
            })
        );
        assert_eq!(
            parse_args([
                "boot".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--dry-run".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Boot {
                config: PathBuf::from("/tmp/vm.json"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
                dry_run: true,
                probe_and_exit: false,
                verify_erofs: None,
                console_log: None,
                timeout_ms: None,
                json: true,
            })
        );
        assert_eq!(
            parse_args([
                "probe-boot".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--verify-erofs".to_owned(),
                "/mnt/erofs".to_owned(),
                "etc/os-release".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vdb".to_owned(),
                "--console-log".to_owned(),
                "/tmp/console.log".to_owned(),
                "--timeout-ms".to_owned(),
                "8000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Boot {
                config: PathBuf::from("/tmp/vm.json"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
                dry_run: false,
                probe_and_exit: true,
                verify_erofs: Some(
                    ErofsVerifySpec::new("/mnt/erofs", "etc/os-release").with_device("/dev/vdb")
                ),
                console_log: Some(PathBuf::from("/tmp/console.log")),
                timeout_ms: Some(8000),
                json: true,
            })
        );
        assert_eq!(
            parse_args([
                "--internal-vmm-worker".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--console-log".to_owned(),
                "/tmp/c.log".to_owned(),
            ]),
            Ok(Command::InternalVmmWorker {
                config: PathBuf::from("/tmp/vm.json"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
                console_log: Some(PathBuf::from("/tmp/c.log")),
            })
        );
        assert_eq!(
            parse_args(["host-check".to_owned(), "--json".to_owned()]),
            Ok(Command::HostCheck { json: true })
        );
        assert!(parse_args(["host-check".to_owned(), "--kvm".to_owned()]).is_err());
        assert!(parse_args(["inspect-abi".to_owned()]).is_err());
        assert!(parse_args(["validate-config".to_owned()]).is_err());
        assert!(
            parse_args([
                "build-initramfs".to_owned(),
                "--agent".to_owned(),
                "/tmp/a".to_owned()
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "boot".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned()
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "boot".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--dry-run".to_owned(),
                "--probe-and-exit".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "boot".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--verify-erofs".to_owned(),
                "/mnt/erofs".to_owned(),
                "hello.txt".to_owned(),
            ])
            .is_err()
        );
        assert!(parse_args(["bogus".to_owned()]).is_err());
    }

    #[test]
    fn parses_run_container_cli_flags_and_rejects_invalid_invocations() {
        assert_eq!(
            parse_args([
                "run-container".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vdb".to_owned(),
                "--workdir".to_owned(),
                "/app".to_owned(),
                "--env".to_owned(),
                "FOO=bar".to_owned(),
                "--memory-max-mib".to_owned(),
                "128".to_owned(),
                "--warm-repeat".to_owned(),
                "3".to_owned(),
                "--trim-memory".to_owned(),
                "--console-log".to_owned(),
                "/tmp/console.log".to_owned(),
                "--timeout-ms".to_owned(),
                "12000".to_owned(),
                "--max-output-bytes".to_owned(),
                "16384".to_owned(),
                "--json".to_owned(),
                "--".to_owned(),
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "echo ok".to_owned(),
            ]),
            Ok(Command::RunContainer {
                config: PathBuf::from("/tmp/vm.json"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
                erofs_devices: vec!["/dev/vda".to_owned(), "/dev/vdb".to_owned()],
                argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo ok".to_owned()],
                env: vec!["FOO=bar".to_owned()],
                workdir: "/app".to_owned(),
                memory_max_bytes: Some(128 * 1024 * 1024),
                warm_repeat: 3,
                trim_memory: true,
                console_log: Some(PathBuf::from("/tmp/console.log")),
                timeout_ms: Some(12_000),
                max_output_bytes: 16_384,
                json: true,
            })
        );

        // Missing --erofs-device must fail.
        assert!(
            parse_args([
                "run-container".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--".to_owned(),
                "/bin/true".to_owned(),
            ])
            .is_err()
        );

        // Missing command after `--` must fail.
        assert!(
            parse_args([
                "run-container".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--".to_owned(),
            ])
            .is_err()
        );

        // Zero --memory-max-mib must fail.
        assert!(
            parse_args([
                "run-container".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--memory-max-mib".to_owned(),
                "0".to_owned(),
                "--".to_owned(),
                "/bin/true".to_owned(),
            ])
            .is_err()
        );

        // Out-of-bounds --timeout-ms must fail.
        assert!(
            parse_args([
                "run-container".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--timeout-ms".to_owned(),
                "999999".to_owned(),
                "--".to_owned(),
                "/bin/true".to_owned(),
            ])
            .is_err()
        );
    }

    #[test]
    fn stage_rootfs_cli_creates_minimal_rootfs_and_json_report() {
        let dir = env::temp_dir().join(format!(
            "hack-vmm-cli-stage-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let agent = dir.join("hack-vm-agent");
        fs::write(&agent, b"\x7fELF-static-musl-agent").unwrap();
        let out_dir = dir.join("staged");

        let (stdout, code) = run_command(Command::StageRootfs {
            agent,
            out_dir: out_dir.clone(),
            owner_token: Some("stage-tok".to_owned()),
            json: true,
        })
        .expect("stage-rootfs --json must succeed");
        assert_eq!(code, ExitCode::SUCCESS);
        let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(parsed["is_elf"], true);
        assert_eq!(parsed["has_owner_token"], true);
        assert!(out_dir.join("init").is_file());
        assert!(out_dir.join("mnt").is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_config_command_accepts_valid_and_rejects_invalid_json() {
        let dir = env::temp_dir().join(format!(
            "hack-vmm-cli-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let valid_path = dir.join("valid.json");
        let cfg = VmConfig::default();
        fs::write(&valid_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let (stdout, code) = run_command(Command::ValidateConfig { config: valid_path })
            .expect("valid config must succeed");
        assert_eq!(code, ExitCode::SUCCESS);
        let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(parsed["valid"], true);
        assert_eq!(parsed["initial_memory_mib"], 2048);
        assert_eq!(parsed["max_memory_mib"], 6144);
        assert_eq!(parsed["share_umask_octal"], "0077");

        let invalid_path = dir.join("invalid.json");
        let bad = VmConfig {
            initial_memory_mib: 8192,
            max_memory_mib: 2048,
            ..VmConfig::default()
        };
        fs::write(&invalid_path, serde_json::to_string_pretty(&bad).unwrap()).unwrap();
        let err = run_command(Command::ValidateConfig {
            config: invalid_path,
        })
        .expect_err("invalid config must fail");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "initial_memory_mib",
                ..
            }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_initramfs_cli_produces_verified_cpio_and_gzip_json_reports() {
        let dir = env::temp_dir().join(format!(
            "hack-vmm-cli-initramfs-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let agent = dir.join("hack-vm-agent");
        fs::write(&agent, b"\x7fELFfake-static-linux-agent").unwrap();

        let out_gz = dir.join("agent.cpio.gz");
        let (stdout, code) = run_command(Command::BuildInitramfs {
            agent: agent.clone(),
            out: out_gz.clone(),
            gzip: true,
            owner_token: Some("cli-owner-token".to_owned()),
            json: true,
        })
        .expect("build-initramfs --gzip --json must succeed");
        assert_eq!(code, ExitCode::SUCCESS);

        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["gzip"], true);
        assert_eq!(report["has_owner_token"], true);
        assert_eq!(report["entry_count"], 9);

        let disk_bytes = fs::read(&out_gz).unwrap();
        let entries = verify_newc_cpio(&disk_bytes).expect("written initramfs must verify");
        assert!(entries.iter().any(|e| e.path == "init" && e.is_file));
        assert!(entries.iter().any(|e| {
            e.path == hack_vmm::initramfs::INITRAMFS_OWNER_TOKEN_ENTRY && (e.mode & 0o777) == 0o600
        }));

        let out_raw = dir.join("agent.cpio");
        let (text_out, code) = run_command(Command::BuildInitramfs {
            agent,
            out: out_raw,
            gzip: false,
            owner_token: None,
            json: false,
        })
        .expect("build-initramfs plain output must succeed");
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(text_out.contains("gzip=false"));
        assert!(text_out.contains("sha256="));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_dry_run_validates_config_and_evaluates_optional_feature_readiness() {
        let dir = env::temp_dir().join(format!(
            "hack-vmm-cli-boot-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cfg = VmConfig::builder()
            .live_resize(true)
            .control_socket("/tmp/hack-ctl.sock")
            .snapshot_dir("/tmp/hack-snap")
            .build()
            .unwrap();
        let cfg_path = dir.join("vm.json");
        fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        // Missing library returns structured LibraryLoad error during --dry-run.
        let err = run_command(Command::Boot {
            config: cfg_path.clone(),
            libkrun: PathBuf::from("/nonexistent/hack-vmm/libkrun.dylib"),
            dry_run: true,
            probe_and_exit: false,
            verify_erofs: None,
            console_log: None,
            timeout_ms: None,
            json: true,
        })
        .expect_err("missing libkrun must fail");
        assert!(matches!(err, VmmError::LibraryLoad { .. }));

        // Verify pure readiness evaluation across complete and incomplete optional symbols.
        let mut symbols: Vec<AbiSymbolStatus> = REQUIRED_SYMBOLS
            .iter()
            .map(|&name| AbiSymbolStatus {
                name: name.to_owned(),
                required: true,
                present: true,
            })
            .collect();
        for &name in OPTIONAL_SYMBOLS {
            symbols.push(AbiSymbolStatus {
                name: name.to_owned(),
                required: false,
                present: name != "krun_set_snapshot",
            });
        }
        let inspection = AbiInspection {
            library_path: "/opt/hack/libkrun.dylib".to_owned(),
            required_present: REQUIRED_SYMBOLS.len(),
            required_total: REQUIRED_SYMBOLS.len(),
            optional_present: OPTIONAL_SYMBOLS.len() - 1,
            optional_total: OPTIONAL_SYMBOLS.len(),
            all_required_present: true,
            krunfw_loadable: true,
            symbols,
        };

        let report_missing_snap =
            evaluate_boot_readiness(&cfg, &inspection, &cfg_path, true).unwrap();
        assert!(!report_missing_snap.ready);
        let snap_check = report_missing_snap
            .features
            .iter()
            .find(|f| f.feature == "snapshot_dir")
            .unwrap();
        assert!(snap_check.enabled);
        assert!(!snap_check.available);
        assert!(!snap_check.satisfied);

        // Disabling snapshot_dir makes the same library ready!
        let cfg_no_snap = VmConfig::builder()
            .live_resize(true)
            .control_socket("/tmp/hack-ctl.sock")
            .build()
            .unwrap();
        let report_ready =
            evaluate_boot_readiness(&cfg_no_snap, &inspection, &cfg_path, true).unwrap();
        assert!(report_ready.ready);
        assert!(report_ready.dry_run);
        assert!(report_ready.all_required_symbols_present);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_bench_stack_cli_flags_and_rejects_invalid_invocations() {
        assert_eq!(
            parse_args([
                "bench-stack".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vdb".to_owned(),
                "--vsock-port".to_owned(),
                "8088".to_owned(),
                "--guest-port".to_owned(),
                "8080".to_owned(),
                "--http-requests".to_owned(),
                "50".to_owned(),
                "--exec-probes".to_owned(),
                "10".to_owned(),
                "--memory-max-mib".to_owned(),
                "128".to_owned(),
                "--trim-memory".to_owned(),
                "--console-log".to_owned(),
                "/tmp/console.log".to_owned(),
                "--timeout-ms".to_owned(),
                "15000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::BenchStack {
                config: PathBuf::from("/tmp/vm.json"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
                erofs_devices: vec!["/dev/vda".to_owned(), "/dev/vdb".to_owned()],
                vsock_port: 8088,
                guest_port: 8080,
                http_requests: 50,
                exec_probes: 10,
                memory_max_mib: 128,
                trim_memory: true,
                console_log: Some(PathBuf::from("/tmp/console.log")),
                timeout_ms: Some(15_000),
                json: true,
            })
        );

        // Defaults work with only required flags.
        assert_eq!(
            parse_args([
                "bench-stack".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
            ]),
            Ok(Command::BenchStack {
                config: PathBuf::from("/tmp/vm.json"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
                erofs_devices: vec!["/dev/vda".to_owned()],
                vsock_port: DEFAULT_STACK_VSOCK_PORT,
                guest_port: DEFAULT_STACK_GUEST_PORT,
                http_requests: DEFAULT_STACK_HTTP_REQUESTS,
                exec_probes: DEFAULT_STACK_EXEC_PROBES,
                memory_max_mib: 0,
                trim_memory: false,
                console_log: None,
                timeout_ms: None,
                json: false,
            })
        );

        // Missing --erofs-device must fail.
        assert!(
            parse_args([
                "bench-stack".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
            ])
            .is_err()
        );

        // Reserved control vsock port 5000 must fail.
        assert!(
            parse_args([
                "bench-stack".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--vsock-port".to_owned(),
                "5000".to_owned(),
            ])
            .is_err()
        );

        // Zero --guest-port must fail.
        assert!(
            parse_args([
                "bench-stack".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--guest-port".to_owned(),
                "0".to_owned(),
            ])
            .is_err()
        );

        // Zero --http-requests must fail.
        assert!(
            parse_args([
                "bench-stack".to_owned(),
                "--config".to_owned(),
                "/tmp/vm.json".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--erofs-device".to_owned(),
                "/dev/vda".to_owned(),
                "--http-requests".to_owned(),
                "0".to_owned(),
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_machine_cli_subcommands_and_rejects_bad_flags() {
        let parsed = parse_args([
            "machine".to_owned(),
            "create".to_owned(),
            "--root".to_owned(),
            "/tmp/hroot".to_owned(),
            "--name".to_owned(),
            "dev1".to_owned(),
            "--cpus".to_owned(),
            "4".to_owned(),
            "--mem".to_owned(),
            "2048".to_owned(),
            "--storage-disk".to_owned(),
            "/tmp/storage.ext4".to_owned(),
            "--overlay-disk".to_owned(),
            "/tmp/overlay.ext4".to_owned(),
            "--storage-gib".to_owned(),
            "32".to_owned(),
            "--overlay-gib".to_owned(),
            "8".to_owned(),
            "--rootfs".to_owned(),
            "/tmp/rootfs".to_owned(),
            "--agent".to_owned(),
            "/tmp/hack-vm-agent".to_owned(),
            "--data-dir".to_owned(),
            "/tmp/hdata".to_owned(),
            "--label".to_owned(),
            "hack-local.owner=tok1".to_owned(),
            "--volume".to_owned(),
            "/tmp/src:/workspace:ro".to_owned(),
            "--expose-socket".to_owned(),
            "/run/docker.sock:/tmp/d.sock".to_owned(),
            "--mount-socket".to_owned(),
            "/tmp/h.sock:/run/h.sock".to_owned(),
            "--net-mode".to_owned(),
            "approved-hosts".to_owned(),
            "--allow-host".to_owned(),
            "registry.npmjs.org".to_owned(),
            "--allow-cidr".to_owned(),
            "10.0.0.0/8".to_owned(),
            "--rosetta".to_owned(),
            "--json".to_owned(),
        ])
        .expect("machine create parses");
        match parsed {
            Command::Machine {
                subcommand: MachineCommand::Create(req),
                json,
            } => {
                assert!(json);
                assert_eq!(req.name, "dev1");
                assert_eq!(req.cpus, 4);
                assert_eq!(req.memory_mib, 2048);
                assert_eq!(req.storage_gib, 32);
                assert_eq!(req.overlay_gib, 8);
                assert_eq!(req.data_dir, Some(PathBuf::from("/tmp/hdata")));
                assert!(req.rosetta);
                assert_eq!(req.net_mode, NetworkMode::ApprovedHosts);
                assert_eq!(req.volumes.len(), 1);
                assert!(req.volumes[0].readonly);
                assert_eq!(req.expose_sockets.len(), 1);
                assert_eq!(req.mount_sockets.len(), 1);
            }
            other => panic!("unexpected parsed command: {other:?}"),
        }

        // Defaults for --storage-gib (20) and --overlay-gib (4).
        let defaults = parse_args([
            "machine".to_owned(),
            "create".to_owned(),
            "--root".to_owned(),
            "/tmp/hroot".to_owned(),
            "--name".to_owned(),
            "dev2".to_owned(),
        ])
        .unwrap();
        match defaults {
            Command::Machine {
                subcommand: MachineCommand::Create(req),
                ..
            } => {
                assert_eq!(req.storage_gib, 20);
                assert_eq!(req.overlay_gib, 4);
                assert!(!req.rosetta);
            }
            other => panic!("unexpected parsed command: {other:?}"),
        }

        assert_eq!(
            parse_args([
                "machine".to_owned(),
                "start".to_owned(),
                "--root".to_owned(),
                "/tmp/r".to_owned(),
                "--name".to_owned(),
                "dev1".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--data-dir".to_owned(),
                "/tmp/d".to_owned(),
                "--boot-agent".to_owned(),
                "/tmp/current-agent".to_owned(),
                "a".repeat(64),
                "b".repeat(64),
                "--timeout-ms".to_owned(),
                "15000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Machine {
                subcommand: MachineCommand::Start(MachineStartOptions {
                    boot_agent: Some(BootAgent {
                        path: PathBuf::from("/tmp/current-agent"),
                        sha256: "a".repeat(64),
                        machine_sha256: "b".repeat(64)
                    }),
                    root: PathBuf::from("/tmp/r"),
                    name: "dev1".to_owned(),
                    libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
                    data_dir: Some(PathBuf::from("/tmp/d")),
                    timeout: Duration::from_millis(15_000),
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "machine".to_owned(),
                "stop".to_owned(),
                "--root".to_owned(),
                "/tmp/r".to_owned(),
                "--name".to_owned(),
                "dev1".to_owned(),
                "--timeout-ms".to_owned(),
                "5000".to_owned(),
            ]),
            Ok(Command::Machine {
                subcommand: MachineCommand::Stop(MachineStopOptions {
                    root: PathBuf::from("/tmp/r"),
                    name: "dev1".to_owned(),
                    timeout: Duration::from_millis(5_000),
                }),
                json: false,
            })
        );

        assert_eq!(
            parse_args([
                "machine".to_owned(),
                "delete".to_owned(),
                "--root".to_owned(),
                "/tmp/r".to_owned(),
                "--name".to_owned(),
                "dev1".to_owned(),
                "--force".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Machine {
                subcommand: MachineCommand::Delete(MachineDeleteOptions {
                    root: PathBuf::from("/tmp/r"),
                    name: "dev1".to_owned(),
                    force: true,
                    timeout: DEFAULT_MACHINE_STOP_TIMEOUT,
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "machine".to_owned(),
                "update".to_owned(),
                "--root".to_owned(),
                "/tmp/r".to_owned(),
                "--name".to_owned(),
                "dev1".to_owned(),
                "--rosetta".to_owned(),
                "true".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Machine {
                subcommand: MachineCommand::Update(MachineUpdateOptions {
                    root: PathBuf::from("/tmp/r"),
                    name: "dev1".to_owned(),
                    rosetta: Some(true),
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "machine".to_owned(),
                "status".to_owned(),
                "--root".to_owned(),
                "/tmp/r".to_owned(),
                "--name".to_owned(),
                "dev1".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Machine {
                subcommand: MachineCommand::Status {
                    root: PathBuf::from("/tmp/r"),
                    name: "dev1".to_owned(),
                },
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "--internal-vmm-machine-worker".to_owned(),
                "--machine-dir".to_owned(),
                "/tmp/m".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
            ]),
            Ok(Command::InternalVmmMachineWorker {
                machine_dir: PathBuf::from("/tmp/m"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
            })
        );

        assert!(parse_args(["machine".to_owned()]).is_err());
        assert!(parse_args(["machine".to_owned(), "bogus".to_owned()]).is_err());
        assert!(parse_args(["machine".to_owned(), "status".to_owned()]).is_err());
    }

    #[test]
    fn parses_stack_cli_subcommands_and_rejects_bad_flags() {
        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "up".to_owned(),
                "--manifest".to_owned(),
                "/tmp/stack.json".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
                "--timeout-ms".to_owned(),
                "20000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Up(StackUpOptions {
                    manifest_path: PathBuf::from("/tmp/stack.json"),
                    state_dir: PathBuf::from("/tmp/st"),
                    libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
                    timeout: Duration::from_millis(20_000),
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "ps".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Ps {
                    state_dir: PathBuf::from("/tmp/st"),
                },
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "logs".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--service".to_owned(),
                "db".to_owned(),
                "--tail".to_owned(),
                "50".to_owned(),
                "--max-bytes".to_owned(),
                "8192".to_owned(),
                "--timeout-ms".to_owned(),
                "4000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Logs(StackLogsOptions {
                    state_dir: PathBuf::from("/tmp/st"),
                    service: Some("db".to_owned()),
                    tail_lines: 50,
                    max_bytes: 8192,
                    timeout_ms: 4000,
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "exec".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--service".to_owned(),
                "api".to_owned(),
                "--workdir".to_owned(),
                "/app".to_owned(),
                "--env".to_owned(),
                "A=B".to_owned(),
                "--timeout-ms".to_owned(),
                "5000".to_owned(),
                "--json".to_owned(),
                "--".to_owned(),
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "id".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Exec(StackExecOptions {
                    state_dir: PathBuf::from("/tmp/st"),
                    service: "api".to_owned(),
                    argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), "id".to_owned()],
                    env: vec!["A=B".to_owned()],
                    workdir: "/app".to_owned(),
                    timeout_ms: 5_000,
                    max_output_bytes: DEFAULT_STACK_EXEC_MAX_OUTPUT_BYTES,
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "freeze".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--service".to_owned(),
                "api".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Freeze(StackServiceToggleOptions {
                    state_dir: PathBuf::from("/tmp/st"),
                    service: Some("api".to_owned()),
                }),
                json: false,
            })
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "thaw".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Thaw(StackServiceToggleOptions {
                    state_dir: PathBuf::from("/tmp/st"),
                    service: None,
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "restart".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--service".to_owned(),
                "api".to_owned(),
                "--timeout-ms".to_owned(),
                "8000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Restart {
                    options: StackRestartOptions {
                        state_dir: PathBuf::from("/tmp/st"),
                        service: Some("api".to_owned()),
                        timeout: Duration::from_millis(8_000),
                    },
                    manifest_stdin: false
                },
                json: true,
            })
        );
        let private = [
            "stack",
            "restart",
            "--state-dir",
            "/tmp/st",
            "--manifest-stdin",
        ];
        assert!(matches!(
            parse_args(private.map(str::to_owned)),
            Ok(Command::Stack {
                subcommand: StackCommand::Restart {
                    manifest_stdin: true,
                    ..
                },
                ..
            })
        ));
        assert!(
            parse_args(
                private
                    .into_iter()
                    .chain(["--manifest-stdin"])
                    .map(str::to_owned)
            )
            .is_err()
        );

        assert_eq!(
            parse_args([
                "stack".to_owned(),
                "down".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--timeout-ms".to_owned(),
                "4000".to_owned(),
                "--json".to_owned(),
            ]),
            Ok(Command::Stack {
                subcommand: StackCommand::Down(StackDownOptions {
                    state_dir: PathBuf::from("/tmp/st"),
                    timeout: Duration::from_millis(4_000),
                }),
                json: true,
            })
        );

        assert_eq!(
            parse_args([
                "--internal-vmm-stack-worker".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--libkrun".to_owned(),
                "/tmp/libkrun.dylib".to_owned(),
            ]),
            Ok(Command::InternalVmmStackWorker {
                state_dir: PathBuf::from("/tmp/st"),
                libkrun: PathBuf::from("/tmp/libkrun.dylib"),
            })
        );

        assert_eq!(
            parse_args([
                "--internal-vmm-port-proxy".to_owned(),
                "--spec".to_owned(),
                "/tmp/st/proxy-spec.json".to_owned(),
                "--ready".to_owned(),
                "/tmp/st/proxy-ready.json".to_owned(),
            ]),
            Ok(Command::InternalVmmPortProxy {
                spec: PathBuf::from("/tmp/st/proxy-spec.json"),
                ready: PortProxyReadyTarget::File(PathBuf::from("/tmp/st/proxy-ready.json")),
                release_fd: None,
            })
        );

        assert_eq!(
            parse_args([
                "--internal-vmm-port-proxy".to_owned(),
                "--spec".to_owned(),
                "/tmp/st/proxy-spec.json".to_owned(),
                "--ready-fd".to_owned(),
                "7".to_owned(),
                "--release-fd".to_owned(),
                "8".to_owned(),
            ]),
            Ok(Command::InternalVmmPortProxy {
                spec: PathBuf::from("/tmp/st/proxy-spec.json"),
                ready: PortProxyReadyTarget::Fd(7),
                release_fd: Some(8),
            })
        );
        assert!(
            parse_args([
                "--internal-vmm-port-proxy".to_owned(),
                "--spec".to_owned(),
                "/tmp/st/proxy-spec.json".to_owned(),
                "--ready-fd".to_owned(),
                "7".to_owned(),
                "--release-fd".to_owned(),
                "7".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "--internal-vmm-port-proxy".to_owned(),
                "--spec".to_owned(),
                "/tmp/st/proxy-spec.json".to_owned(),
                "--ready".to_owned(),
                "/tmp/st/proxy-ready.json".to_owned(),
                "--ready-fd".to_owned(),
                "7".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "--internal-vmm-port-proxy".to_owned(),
                "--spec".to_owned(),
                "/tmp/st/proxy-spec.json".to_owned(),
                "--ready-fd".to_owned(),
                "2".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args([
                "--internal-vmm-port-proxy".to_owned(),
                "--spec".to_owned(),
                "/tmp/st/proxy-spec.json".to_owned(),
            ])
            .is_err()
        );

        assert!(parse_args(["stack".to_owned()]).is_err());
        assert!(parse_args(["stack".to_owned(), "bogus".to_owned()]).is_err());
        assert!(
            parse_args([
                "stack".to_owned(),
                "exec".to_owned(),
                "--state-dir".to_owned(),
                "/tmp/st".to_owned(),
                "--service".to_owned(),
                "api".to_owned(),
            ])
            .is_err()
        );
    }

    #[test]
    fn adopt_inherited_pipe_fd_validates_pipe_type_direction_and_sets_cloexec() {
        use std::os::fd::AsRawFd as _;

        // Rejects stdio and invalid descriptors.
        assert!(adopt_inherited_pipe_fd(2, true, "ready_fd").is_err());
        assert!(adopt_inherited_pipe_fd(1_048_576, true, "ready_fd").is_err());

        // Rejects a regular file descriptor (non-pipe).
        let tmp = std::env::temp_dir().join(format!("hack-vmm-adopt-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .unwrap();
        assert!(adopt_inherited_pipe_fd(file.as_raw_fd(), true, "ready_fd").is_err());
        drop(file);
        let _ = std::fs::remove_file(&tmp);

        // Validates pipe direction and takes ownership cleanly for matching ends.
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // Wrong directions rejected without closing the fds.
        assert!(adopt_inherited_pipe_fd(fds[0], true, "ready_fd").is_err());
        assert!(adopt_inherited_pipe_fd(fds[1], false, "release_fd").is_err());
        // Matching directions adopted with FD_CLOEXEC set.
        let owned_r = adopt_inherited_pipe_fd(fds[0], false, "release_fd").unwrap();
        let owned_w = adopt_inherited_pipe_fd(fds[1], true, "ready_fd").unwrap();
        let r_flags = unsafe { libc::fcntl(owned_r.as_raw_fd(), libc::F_GETFD) };
        let w_flags = unsafe { libc::fcntl(owned_w.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(r_flags & libc::FD_CLOEXEC, 0);
        assert_ne!(w_flags & libc::FD_CLOEXEC, 0);
    }
}
