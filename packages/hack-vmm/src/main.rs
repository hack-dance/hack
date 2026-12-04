//! `hack-vmm` CLI for version reporting, `libkrun` ABI inspection, `VmConfig`
//! validation, pure-Rust initramfs building, and microVM boot/dry-run readiness.

use hack_vmm::{
    CRATE_VERSION, VmmError,
    config::{UmaskGuard, VmConfig, VmmLauncher, evaluate_boot_readiness},
    initramfs::{AgentInitramfsSpec, build_agent_initramfs},
    krun::{DlopenKrunApi, KrunApi},
};
use serde::Serialize;
use std::{
    env,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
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
    Boot {
        config: PathBuf,
        libkrun: PathBuf,
        dry_run: bool,
        json: bool,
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
            let libkrun = libkrun
                .ok_or_else(|| "required flag '--libkrun <path>' was not provided".to_owned())?;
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
        "boot" => {
            let mut config: Option<PathBuf> = None;
            let mut libkrun: Option<PathBuf> = None;
            let mut dry_run = false;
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
                    "--dry-run" => dry_run = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for 'boot': {other}")),
                }
            }
            let config = config
                .ok_or_else(|| "required flag '--config <path>' was not provided".to_owned())?;
            let libkrun = libkrun
                .ok_or_else(|| "required flag '--libkrun <path>' was not provided".to_owned())?;
            Ok(Command::Boot {
                config,
                libkrun,
                dry_run,
                json,
            })
        }
        other => Err(format!("unknown subcommand '{other}'")),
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
     \x20 hack-vmm inspect-abi --libkrun <path>\n\
     \x20 hack-vmm validate-config --config <path>\n\
     \x20 hack-vmm build-initramfs --agent <path> --out <path> [--gzip] [--owner-token <tok>] [--json]\n\
     \x20 hack-vmm boot --config <path> --libkrun <path> [--dry-run] [--json]\n"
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
        Command::Boot {
            config,
            libkrun,
            dry_run,
            json: _json,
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

            let api = DlopenKrunApi::load(&libkrun)?;
            let report = evaluate_boot_readiness(&cfg, api.inspect_symbols(), &config, false)?;
            if !report.ready {
                let missing: Vec<String> = report
                    .features
                    .iter()
                    .filter(|f| !f.satisfied)
                    .map(|f| format!("{} ({})", f.feature, f.symbol))
                    .collect();
                return Err(VmmError::invalid_input(
                    "libkrun",
                    format!(
                        "loaded libkrun is missing symbols required by enabled config features: {}",
                        missing.join(", ")
                    ),
                ));
            }

            let _umask = UmaskGuard::apply(cfg.share_umask);
            let ctx_id = VmmLauncher::new().configure(&api, &cfg)?;
            api.krun_start_enter(ctx_id)?;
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
                json: true,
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
        assert!(parse_args(["bogus".to_owned()]).is_err());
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
}
