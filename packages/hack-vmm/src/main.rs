//! `hack-vmm` CLI for version reporting, `libkrun` ABI inspection, and `VmConfig` validation.
//!
//! None of these subcommands spawn a microVM or allocate a hypervisor context.

use hack_vmm::{CRATE_VERSION, VmmError, config::VmConfig, krun::DlopenKrunApi};
use serde::Serialize;
use std::{
    env,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// Upper bound on config files read by `validate-config` (1 MiB).
const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version { json: bool },
    InspectAbi { libkrun: PathBuf },
    ValidateConfig { config: PathBuf },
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

fn usage() -> &'static str {
    "Usage:\n\
     \x20 hack-vmm version [--json]\n\
     \x20 hack-vmm inspect-abi --libkrun <path>\n\
     \x20 hack-vmm validate-config --config <path>\n"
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
            let raw = read_bounded_file(&config)?;
            let parsed: VmConfig = serde_json::from_str(&raw).map_err(|err| VmmError::Json {
                context: "parsing VmConfig JSON",
                reason: err.to_string(),
            })?;
            parsed.validate()?;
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
        assert!(parse_args(["inspect-abi".to_owned()]).is_err());
        assert!(parse_args(["validate-config".to_owned()]).is_err());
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
}
