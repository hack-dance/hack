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
    preflight::discover_libkrun,
};
use serde::Serialize;
use std::{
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
    InternalVmmWorker {
        config: PathBuf,
        libkrun: PathBuf,
        console_log: Option<PathBuf>,
    },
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
     \x20 hack-vmm inspect-abi [--libkrun <path>]\n\
     \x20 hack-vmm validate-config --config <path>\n\
     \x20 hack-vmm build-initramfs --agent <path> --out <path> [--gzip] [--owner-token <tok>] [--json]\n\
     \x20 hack-vmm stage-rootfs --agent <path> --out-dir <dir> [--owner-token <tok>] [--json]\n\
     \x20 hack-vmm boot --config <path> [--libkrun <path>] [--dry-run] [--probe-and-exit] [--verify-erofs <mount> <rel>] [--erofs-device <dev>] [--console-log <path>] [--timeout-ms <ms>] [--json]\n\
     \x20 hack-vmm probe-boot --config <path> [--libkrun <path>] [--verify-erofs <mount> <rel>] [--erofs-device <dev>] [--console-log <path>] [--timeout-ms <ms>] [--json]\n\
     \x20 hack-vmm run-container --config <path> [--libkrun <path>] --erofs-device <dev>... [--workdir <path>] [--env <K=V>...] [--memory-max-mib <N>] [--warm-repeat <N>] [--trim-memory] [--console-log <path>] [--timeout-ms <ms>] [--max-output-bytes <N>] [--json] -- <cmd...>\n\
     \x20 hack-vmm bench-stack --config <path> [--libkrun <path>] --erofs-device <dev>... [--vsock-port <port>] [--guest-port <port>] [--http-requests <N>] [--exec-probes <N>] [--memory-max-mib <N>] [--trim-memory] [--console-log <path>] [--timeout-ms <ms>] [--json]\n\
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
        Command::InternalVmmWorker {
            config,
            libkrun,
            console_log,
        } => {
            run_vmm_worker(&config, &libkrun, console_log.as_deref())?;
            Ok((String::new(), ExitCode::SUCCESS))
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
        assert!(
            entries
                .iter()
                .any(|e| e.path == "etc/hack-owner" && (e.mode & 0o777) == 0o600)
        );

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
}
