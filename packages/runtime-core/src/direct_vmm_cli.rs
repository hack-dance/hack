use hack_runtime_core::provider::direct_vmm::{DirectVmmRuntime, DirectVmmStackManifest};
use hack_runtime_core::{Candidate, CandidateError};
use std::path::PathBuf;

pub fn dispatch(
    candidate: &Candidate,
    arguments: &[&str],
) -> Result<serde_json::Value, CandidateError> {
    let runtime = DirectVmmRuntime::resolve(candidate)?;
    match arguments {
        ["up", rest @ ..] => {
            let mut project = None;
            let mut manifest_path: Option<PathBuf> = None;
            let mut timeout_ms: u64 = 30_000;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx] {
                    "--project" => {
                        project = Some(next_arg(rest, &mut idx, "--project")?);
                    }
                    "--manifest" => {
                        manifest_path =
                            Some(PathBuf::from(next_arg(rest, &mut idx, "--manifest")?));
                    }
                    "--timeout-ms" => {
                        timeout_ms = next_arg(rest, &mut idx, "--timeout-ms")?
                            .parse::<u64>()
                            .map_err(|_| {
                                CandidateError::new(
                                    "invalid_argument",
                                    "Invalid --timeout-ms value.",
                                )
                            })?;
                    }
                    "--json" => {}
                    other => {
                        return Err(CandidateError::new(
                            "invalid_argument",
                            format!("Unknown direct-vmm up option '{other}'."),
                        ));
                    }
                }
                idx += 1;
            }
            let project = project.ok_or_else(|| {
                CandidateError::new("invalid_argument", "direct-vmm up requires --project <id>.")
            })?;
            let manifest_path = manifest_path.ok_or_else(|| {
                CandidateError::new(
                    "invalid_argument",
                    "direct-vmm up requires --manifest <path>.",
                )
            })?;
            let raw = std::fs::read(&manifest_path).map_err(|e| {
                CandidateError::new(
                    "invalid_argument",
                    format!(
                        "Failed reading direct-vmm manifest {}: {e}",
                        manifest_path.display()
                    ),
                )
            })?;
            let manifest: DirectVmmStackManifest = serde_json::from_slice(&raw).map_err(|e| {
                CandidateError::new(
                    "invalid_argument",
                    format!("Invalid direct-vmm manifest JSON: {e}"),
                )
            })?;
            runtime.up(candidate, project, &manifest, timeout_ms)
        }
        ["ps", rest @ ..] => {
            let project = parse_project_only(rest, "ps")?;
            runtime.ps(candidate, project)
        }
        ["exec", rest @ ..] => {
            let mut project = None;
            let mut service = None;
            let mut workdir = None;
            let mut env = Vec::new();
            let mut timeout_ms: u64 = 30_000;
            let mut argv: Vec<String> = Vec::new();
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx] {
                    "--" => {
                        argv = rest[idx + 1..].iter().map(|s| (*s).to_owned()).collect();
                        break;
                    }
                    "--project" => {
                        project = Some(next_arg(rest, &mut idx, "--project")?);
                    }
                    "--service" => {
                        service = Some(next_arg(rest, &mut idx, "--service")?);
                    }
                    "--workdir" => {
                        workdir = Some(next_arg(rest, &mut idx, "--workdir")?);
                    }
                    "--env" => {
                        env.push(next_arg(rest, &mut idx, "--env")?.to_owned());
                    }
                    "--timeout-ms" => {
                        timeout_ms = next_arg(rest, &mut idx, "--timeout-ms")?
                            .parse::<u64>()
                            .map_err(|_| {
                                CandidateError::new(
                                    "invalid_argument",
                                    "Invalid --timeout-ms value.",
                                )
                            })?;
                    }
                    "--json" => {}
                    other => {
                        return Err(CandidateError::new(
                            "invalid_argument",
                            format!("Unknown direct-vmm exec option '{other}'."),
                        ));
                    }
                }
                idx += 1;
            }
            let project = project.ok_or_else(|| {
                CandidateError::new(
                    "invalid_argument",
                    "direct-vmm exec requires --project <id>.",
                )
            })?;
            let service = service.ok_or_else(|| {
                CandidateError::new(
                    "invalid_argument",
                    "direct-vmm exec requires --service <name>.",
                )
            })?;
            if argv.is_empty() {
                return Err(CandidateError::new(
                    "invalid_argument",
                    "direct-vmm exec requires `-- <command> [args...]`.",
                ));
            }
            runtime.exec(
                candidate, project, service, &argv, workdir, &env, timeout_ms,
            )
        }
        ["logs", rest @ ..] => {
            let mut project = None;
            let mut service = None;
            let mut tail_lines: Option<u32> = None;
            let mut max_bytes: Option<u32> = None;
            let mut timeout_ms: u64 = 10_000;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx] {
                    "--project" => {
                        project = Some(next_arg(rest, &mut idx, "--project")?);
                    }
                    "--service" => {
                        service = Some(next_arg(rest, &mut idx, "--service")?);
                    }
                    "--tail" => {
                        tail_lines =
                            Some(next_arg(rest, &mut idx, "--tail")?.parse::<u32>().map_err(
                                |_| {
                                    CandidateError::new("invalid_argument", "Invalid --tail value.")
                                },
                            )?);
                    }
                    "--max-bytes" => {
                        max_bytes = Some(
                            next_arg(rest, &mut idx, "--max-bytes")?
                                .parse::<u32>()
                                .map_err(|_| {
                                    CandidateError::new(
                                        "invalid_argument",
                                        "Invalid --max-bytes value.",
                                    )
                                })?,
                        );
                    }
                    "--timeout-ms" => {
                        timeout_ms = next_arg(rest, &mut idx, "--timeout-ms")?
                            .parse::<u64>()
                            .map_err(|_| {
                                CandidateError::new(
                                    "invalid_argument",
                                    "Invalid --timeout-ms value.",
                                )
                            })?;
                    }
                    "--json" => {}
                    other => {
                        return Err(CandidateError::new(
                            "invalid_argument",
                            format!("Unknown direct-vmm logs option '{other}'."),
                        ));
                    }
                }
                idx += 1;
            }
            let project = project.ok_or_else(|| {
                CandidateError::new(
                    "invalid_argument",
                    "direct-vmm logs requires --project <id>.",
                )
            })?;
            runtime.logs(
                candidate, project, service, tail_lines, max_bytes, timeout_ms,
            )
        }
        ["restart", rest @ ..] => {
            let mut project = None;
            let mut service = None;
            let mut timeout_ms: u64 = 30_000;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx] {
                    "--project" => {
                        project = Some(next_arg(rest, &mut idx, "--project")?);
                    }
                    "--service" => {
                        service = Some(next_arg(rest, &mut idx, "--service")?);
                    }
                    "--timeout-ms" => {
                        timeout_ms = next_arg(rest, &mut idx, "--timeout-ms")?
                            .parse::<u64>()
                            .map_err(|_| {
                                CandidateError::new(
                                    "invalid_argument",
                                    "Invalid --timeout-ms value.",
                                )
                            })?;
                    }
                    "--json" => {}
                    other => {
                        return Err(CandidateError::new(
                            "invalid_argument",
                            format!("Unknown direct-vmm restart option '{other}'."),
                        ));
                    }
                }
                idx += 1;
            }
            let project = project.ok_or_else(|| {
                CandidateError::new(
                    "invalid_argument",
                    "direct-vmm restart requires --project <id>.",
                )
            })?;
            runtime.restart(candidate, project, service, timeout_ms)
        }
        ["freeze", rest @ ..] => {
            let (project, service) = parse_project_and_optional_service(rest, "freeze")?;
            runtime.freeze(candidate, project, service)
        }
        ["thaw", rest @ ..] => {
            let (project, service) = parse_project_and_optional_service(rest, "thaw")?;
            runtime.thaw(candidate, project, service)
        }
        ["down", rest @ ..] => {
            let mut project = None;
            let mut timeout_ms: u64 = 15_000;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx] {
                    "--project" => {
                        project = Some(next_arg(rest, &mut idx, "--project")?);
                    }
                    "--timeout-ms" => {
                        timeout_ms = next_arg(rest, &mut idx, "--timeout-ms")?
                            .parse::<u64>()
                            .map_err(|_| {
                                CandidateError::new(
                                    "invalid_argument",
                                    "Invalid --timeout-ms value.",
                                )
                            })?;
                    }
                    "--json" => {}
                    other => {
                        return Err(CandidateError::new(
                            "invalid_argument",
                            format!("Unknown direct-vmm down option '{other}'."),
                        ));
                    }
                }
                idx += 1;
            }
            let project = project.ok_or_else(|| {
                CandidateError::new(
                    "invalid_argument",
                    "direct-vmm down requires --project <id>.",
                )
            })?;
            runtime.down(candidate, project, timeout_ms)
        }
        _ => Err(CandidateError::new(
            "invalid_argument",
            "Usage: direct-vmm up|ps|exec|logs|restart|freeze|thaw|down --project <id> ...",
        )),
    }
}

fn next_arg<'a>(args: &[&'a str], idx: &mut usize, flag: &str) -> Result<&'a str, CandidateError> {
    *idx += 1;
    args.get(*idx).copied().ok_or_else(|| {
        CandidateError::new("invalid_argument", format!("Missing value for {flag}."))
    })
}

fn parse_project_only<'a>(args: &[&'a str], sub: &str) -> Result<&'a str, CandidateError> {
    let mut project = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx] {
            "--project" => project = Some(next_arg(args, &mut idx, "--project")?),
            "--json" => {}
            other => {
                return Err(CandidateError::new(
                    "invalid_argument",
                    format!("Unknown direct-vmm {sub} option '{other}'."),
                ));
            }
        }
        idx += 1;
    }
    project.ok_or_else(|| {
        CandidateError::new(
            "invalid_argument",
            format!("direct-vmm {sub} requires --project <id>."),
        )
    })
}

fn parse_project_and_optional_service<'a>(
    args: &[&'a str],
    sub: &str,
) -> Result<(&'a str, Option<&'a str>), CandidateError> {
    let mut project = None;
    let mut service = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx] {
            "--project" => project = Some(next_arg(args, &mut idx, "--project")?),
            "--service" => service = Some(next_arg(args, &mut idx, "--service")?),
            "--json" => {}
            other => {
                return Err(CandidateError::new(
                    "invalid_argument",
                    format!("Unknown direct-vmm {sub} option '{other}'."),
                ));
            }
        }
        idx += 1;
    }
    let project = project.ok_or_else(|| {
        CandidateError::new(
            "invalid_argument",
            format!("direct-vmm {sub} requires --project <id>."),
        )
    })?;
    Ok((project, service))
}
