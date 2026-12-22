//! New checkout initialization. Resolve and compile one immutable plan
//! before any files, registration or prompts can commit the invocation.
pub(crate) mod discovery;
mod publish;
use discovery::Discovery;
mod refresh;
mod render;
mod report;
pub(crate) mod scan;
mod wizard;
use super::{Engine, Invocation, bundle, launcher, output, resolve, settings};
use crate::{
    inputs,
    process::QuitSignals,
    project::{self, registration, registry},
    prompt,
    saved::Directory,
};
use hack_config_compiler::local::{ResolveRequest, ResolveResult};
use render::Draft;
use scan::Existing;
use serde_json::Value;
use std::{io, path::Path, process::ExitCode, sync::atomic::Ordering};

struct Plan {
    name: String,
    host: String,
    oauth: Option<String>,
    native: bool,
    engine: Engine,
    services: Vec<Draft>,
    header: Vec<String>,
}

type Status = io::Result<ExitCode>;

fn existing(message: &str) -> Option<Status> {
    Some(output::failure(false, "E_PROJECT_EXISTS", message))
}

fn invalid(message: &str) -> Status {
    output::closed(false, message)
}

fn host_error(host: &str) -> Option<&'static str> {
    if host.is_empty() {
        Some("Required")
    } else if host.contains(' ') {
        Some("No spaces")
    } else if host.contains("://") {
        Some("Host only (no scheme)")
    } else if host.contains('/') {
        Some("Host only (no path)")
    } else if host.contains(':') {
        Some("Host only (no port)")
    } else {
        None
    }
}

fn checked(document: &str, exe: &Path, signals: &QuitSignals) -> Option<Option<Status>> {
    if let Some(failure) = bundle::check_with(exe, &signals.status, |code, reason| {
        output::failure(
            false,
            "E_CONFIG_INVALID",
            &format!(
                "hack init wrote nothing: the config compiler could not check the project file ({code}: {reason})."
            ),
        )
    }) {
        return Some(Some(failure));
    }
    let input = ResolveRequest {
        request_version: 1,
        primary_local: None,
        checkout_local: None,
        project: document.to_owned(),
        explicit_overlay: None,
        explicit_domain: None,
        global_domain: None,
        branch: None,
        routing_probe: Some(true),
    };
    if let ResolveResult::Failure { diagnostics, .. } = resolve::resolve(&input, &[])? {
        let reasons = diagnostics
            .into_iter()
            .map(|error| {
                let d = error.diagnostic;
                let ptr = if d.pointer.is_empty() {
                    "/"
                } else {
                    &d.pointer
                };
                format!("{ptr}: {}: {}", d.code, d.message)
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Some(Some(output::failure(
            false,
            "E_CONFIG_INVALID",
            &format!(
                "hack init wrote nothing: the project file would not pass hack config validate. {reasons}"
            ),
        )));
    }
    Some(None)
}

impl Plan {
    fn routed(&self) -> bool {
        self.services.iter().any(|s| s.port.is_some())
    }
}
fn registry_conflict(root: &Path, home: &Path, name: &str) -> Option<Option<Status>> {
    let data = registry::read(&home.join("projects.json"))?;
    for (row, registered) in registry::entries(&data) {
        if registered != name {
            continue;
        }
        let dir = Path::new(row["projectDir"].as_str()?);
        if dir != root.join(".hack") {
            if inputs::absent(dir) {
                return None;
            }
            return Some(Some(invalid(&format!(
                "Project name \"{name}\" is already registered.\nExisting: {}\nThis repo: {}\nTip: choose a different name (or rename the other project).",
                row["repoRoot"].as_str()?,
                root.display()
            ))));
        }
    }
    Some(None)
}

pub fn init(cmd: &Invocation, exe: &Path) -> Option<Status> {
    if !cmd.only(&[
        "auto",
        "no-interactive",
        "name",
        "dev-host",
        "oauth",
        "oauth-tld",
        "path",
        "no-discovery",
        "manual",
        "native",
        "compose",
        "with",
    ]) {
        return None;
    }
    if cmd.flag("compose") && cmd.flag("native") {
        return Some(output::usage(
            false,
            "init",
            "--compose and --native cannot be combined.",
        ));
    }
    let native = !cmd.flag("compose");
    let agent = cmd
        .value("with")
        .map(|s| settings::trim(s).to_ascii_lowercase());
    if let Some(with) = cmd.value("with") {
        if !matches!(agent.as_deref()?, "codex" | "claude") {
            return Some(output::usage(
                false,
                "init",
                &format!("Invalid --with \"{with}\". Choose one agent: claude or codex."),
            ));
        }
        if native {
            return Some(output::usage(
                false,
                "init",
                "--with requires --compose: hack init writes the native format by default, and the onboarding prompt covers the Compose format only.",
            ));
        }
    }
    let bin = launcher::display_name(exe)?;
    let start = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    if start.canonicalize().ok()? != start || !start.is_dir() {
        return None;
    }
    for path in start.ancestors() {
        match scan::inspect(path)? {
            Existing::Conflict => return Some(inputs::conflict(false)),
            Existing::Native(file) if native => {
                return existing(&format!(
                    "This project already has a native-format project file ({file}); nothing was written. Next: {bin} config validate && {bin} up --detach && {bin} open. To scaffold again from scratch, move .hack/ aside yourself, then rerun {bin} init."
                ));
            }
            Existing::Native(_) => return Some(inputs::legacy_only(false)),
            Existing::Legacy => break,
            Existing::Empty => (),
        }
    }
    let root = scan::root(&start)?;
    let directory = Directory::hold(&root, false)?;
    let target = root.join(".hack");
    if native && (!inputs::absent(&target) || !matches!(scan::inspect(&root)?, Existing::Empty)) {
        return existing(
            "This project is already initialized; nothing was written. hack init writes a new project and never converts or overwrites an existing .hack/. hack config import --dry-run previews a conversion of a Compose-format project. To scaffold again from scratch, move .hack/ aside yourself, then rerun hack init.",
        );
    }
    let previous = scan::inspect(&root)?;
    let engine = scan::engine(&root, &start, exe)?;
    let scan = scan::Scan::read(&root, native)?;
    if !scan.incompatible.is_empty() {
        return Some(output::failure(
            false,
            "E_USAGE",
            &format!(
                "hack init wrote nothing: an existing Compose file sets fields the native format cannot express. {}. A native-format project could not carry those services over as written. Run hack init --compose for the Compose format. To use the native format anyway, remove those fields or move the file aside, then rerun.",
                scan.incompatible.join("; ")
            ),
        ));
    }
    let interactive = !cmd.flag("auto");
    if interactive && !prompt::available(cmd)? {
        return Some(output::failure(
            false,
            "E_INTERACTIVE_REQUIRED",
            "Interactive input required: hack init asks for project name, dev host, and discovery choices. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Use `hack init --auto` (optionally with --name, --dev-host, --oauth, --oauth-tld, --manual) for scripted setup.",
        ));
    }
    let existing_dir = interactive && !inputs::absent(&target);
    let scaffold = existing_dir.then(|| refresh::Scaffold::read(&target));
    let home = registration::home()?;
    if home.starts_with(&target) {
        return None;
    }
    let name = cmd
        .value("name")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(root.file_name()?.to_str()?);
    let name = project::slug(name).unwrap_or_else(|| "project".into());
    if !interactive && let Some(problem) = registry_conflict(&root, &home, &name)? {
        return Some(problem);
    }
    let active = settings::activated_cli_home().ok()?;
    let domain = if cmd.value("dev-host").is_none() {
        inputs::global_domain(active.as_deref())?
    } else {
        None
    };
    let host = if let Some(host) = cmd.value("dev-host") {
        settings::trim(host).to_owned()
    } else {
        let suffix = settings::trim(domain.as_deref().unwrap_or("hack.local")).to_lowercase();
        if !super::domain(&suffix) {
            return Some(invalid(
                "default_domain must be a valid domain suffix, such as hack.local or hack.gy",
            ));
        }
        format!("{name}.{suffix}")
    };
    if !interactive && let Some(error) = host_error(&host) {
        return Some(invalid(&format!("Invalid --dev-host: {error}")));
    }
    if host.chars().any(char::is_control) {
        return None;
    }
    let raw = cmd.value("oauth-tld");
    let tld = settings::trim(raw.unwrap_or("gy")).to_ascii_lowercase();
    if !interactive && tld.is_empty() {
        return Some(invalid("Invalid --oauth-tld: Required"));
    }
    if !interactive && !wizard::label(&tld) {
        return Some(invalid("Invalid --oauth-tld: Invalid TLD label"));
    }
    let oauth = (cmd.flag("oauth") || raw.is_some()).then_some(tld);
    let skip = cmd.flag("manual") || cmd.flag("no-discovery");
    let mut plan = Plan {
        name,
        host,
        oauth,
        native,
        engine,
        services: vec![Draft::manual()],
        header: vec![],
    };
    if !interactive && !inputs::absent(&target) {
        if let Some(client) = agent.as_deref() {
            if let Err(err) = output::text(
                ".hack/ already exists — skipping init and handing off the onboarding prompt for the existing setup.",
            ) {
                return Some(Err(err));
            }
            return Some(crate::agent::onboarding::handoff(cmd, &root, client, false));
        }
        return existing(&format!(
            ".hack/ already exists, so this project is already initialized; nothing was written. `hack init --auto --compose` never overwrites .hack/ and has no overwrite flag. Next: {}. To hand the existing setup to an agent, run `hack init --auto --compose --with <claude|codex>`. To scaffold again from scratch, move .hack/ aside yourself, then rerun `hack init --auto --compose`.",
            plan.next(&bin).command
        ));
    }
    let discovery = Discovery::read(&root, native, skip, interactive)?;
    let signals = QuitSignals::listen().ok()?;
    let placeholder = !interactive && !skip && discovery.services.is_empty();
    let report = if interactive {
        let suffix = if cmd.value("dev-host").is_none() {
            Some(settings::trim(domain.as_deref().unwrap_or("hack.local")).to_lowercase())
        } else {
            None
        };
        let result = prompt::ask(&signals.status, |p| {
            wizard::ask(
                p,
                &mut plan,
                suffix.as_deref(),
                discovery.clone(),
                existing_dir,
            )
        });
        if let Some(code) = bundle::interrupted(&signals.status) {
            return Some(Ok(code));
        }
        match result {
            Ok(Some(report)) => report,
            Ok(None) => {
                if let Some(client) = agent.as_deref() {
                    if let Err(err) = output::text(
                        ".hack/ already exists — handing off the onboarding prompt for the existing setup.",
                    ) {
                        return Some(Err(err));
                    }
                    return Some(crate::agent::onboarding::handoff(cmd, &root, client, false));
                }
                return Some(Ok(ExitCode::SUCCESS));
            }
            Err(prompt::Error::Canceled) => return Some(Ok(ExitCode::FAILURE)),
            Err(prompt::Error::TooLong) => return Some(invalid("Input is too long.")),
            Err(prompt::Error::Terminal) => {
                return Some(invalid("Could not complete the setup prompts."));
            }
        }
    } else {
        if !discovery.services.is_empty() {
            plan.services.clone_from(&discovery.services);
            plan.header.clone_from(&discovery.header);
        }
        discovery.clone()
    };
    // From here the CLI may already own input. Never replay the wizard.
    let completed = (|| -> Option<Status> {
        if interactive && let Some(problem) = registry_conflict(&root, &home, &plan.name)? {
            return Some(problem);
        }
        let config = plan.config()?;
        let compose = if native { None } else { Some(plan.compose()?) };
        if native && let Some(failed) = checked(&config, exe, &signals)? {
            return Some(failed);
        }
        for info in &report.info {
            if let Err(err) = output::text(info) {
                return Some(Err(err));
            }
        }
        for warning in scan.warnings.iter().chain(&report.warnings) {
            output::diagnostic(&format!("WARN: {warning}"))
        }
        let stable = || {
            directory.check()?;
            (signals.status.load(Ordering::Acquire) == 0
                && scan::root(&start)? == root
                && registration::home()? == home
                && scan::engine(&root, &start, exe)? == engine
                && (cmd.value("dev-host").is_some()
                    || inputs::global_domain(active.as_deref())? == domain)
                && if existing_dir {
                    matches!(scan::inspect(&root)?, Existing::Legacy | Existing::Empty)
                } else {
                    scan::inspect(&root)? == previous
                }
                && scan::Scan::read(&root, native)? == scan
                && Discovery::read(&root, native, skip, interactive)? == discovery
                && (existing_dir || inputs::absent(&target)))
            .then_some(())
        };
        let result = if let Some(original) = scaffold {
            original?.refresh(&plan, config, compose?, &signals.status, stable)
        } else {
            publish::create(&plan, &directory, config, compose, stable)
        };
        if let Some(exit) = bundle::interrupted(&signals.status) {
            return Some(Ok(exit));
        }
        if result.is_none() {
            return Some(output::failure(
                false,
                "E_PATH_CONFLICT",
                "Could not confirm the project directory and registration. Inspect .hack/ and hack projects before retrying.",
            ));
        }
        if interactive
            && !native
            && let Err(err) = output::text(
                "No coding-agent files were written to this repository. Use hack agent onboard for optional setup.",
            )
        {
            return Some(Err(err));
        }
        let result = plan.print(&bin, placeholder);
        if let Some(client) = agent.as_deref()
            && matches!(result, Ok(ExitCode::SUCCESS))
        {
            if let Some(code) = bundle::interrupted(&signals.status) {
                return Some(Ok(code));
            }
            return Some(crate::agent::onboarding::handoff(cmd, &root, client, true));
        }
        Some(result)
    })();
    completed.or_else(||Some(invalid("Could not confirm the selected services or project registration. Inspect .hack/ and hack projects before retrying.")))
}
