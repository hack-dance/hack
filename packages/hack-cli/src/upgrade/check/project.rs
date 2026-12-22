//! One finding per inspection. An unreadable source cannot be counted
//! as a healthy configuration, a missing key, or an empty Git index.
pub(in crate::upgrade) mod key;
use super::{Context, Finding, Project, Status, store};
use crate::{agent, config, doctor, inputs, settings, worktree};
use serde_json::json;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn refused(ctx: &Context<'_>, root: &str, layer: &str, status: Status) -> Finding {
    let check = ctx.cli.command(&["upgrade", "check"]);
    let mut f=Finding::new("env-format",status,format!(
        "Not checked: env-format refused env layer {layer} (env-layer-refused); replace the link with a readable file in this checkout or remove the layer, then rerun {check}."
    )).args(&["doctor","--path",root]).action(format!(
        "Make {layer} a readable regular file inside this checkout: replace the link with a real file here, or remove the layer, then rerun {check}."
    ));
    f.diagnostic = Some(json!({"code":"env-layer-refused","step":"env-format","layer":layer}));
    f
}

fn format(ctx: &Context<'_>, root: &str, dir: &Path, names: &[String]) -> Finding {
    let mut layers = false;
    let mut legacy = Vec::new();
    for name in names {
        let canonical = name.to_ascii_lowercase();
        if !canonical.starts_with("hack.env.") || !canonical.ends_with(".yaml") {
            continue;
        }
        let path = dir.join(name);
        layers |= &canonical == name;
        if path
            .symlink_metadata()
            .is_ok_and(|m| !m.is_file() && !m.is_symlink())
        {
            return refused(ctx, root, name, Status::Blocker);
        }
        if path.is_symlink() || !path.metadata().is_ok_and(|m| m.is_file()) {
            return refused(ctx, root, name, Status::Incomplete);
        }
    }
    if names.iter().any(|s| s == "hack.env.json") {
        legacy.push("legacy-json")
    }
    if names.iter().any(|s| {
        s == ".env" || (s.starts_with(".env.") && !s.ends_with(".json") && !s.ends_with(".tmp"))
    }) {
        legacy.push("dotenv")
    }
    if legacy.is_empty() {
        return Finding::new(
            "env-format",
            Status::Ok,
            if layers {
                "Env uses YAML layers (current format)."
            } else {
                "No env configuration."
            },
        );
    }
    let both = if layers { ", beside YAML layers" } else { "" };
    Finding::new(
        "env-format",
        Status::Warn,
        format!(
            "Env uses the legacy format ({}{both}); migrate it to YAML layers.",
            legacy.join(", ")
        ),
    )
    .args(&["doctor", "--migrate-env-config", "--path", root])
}

fn secrets(ctx: &Context<'_>, root: &str, dir: &Path, names: &[String]) -> Finding {
    let audit = config::audit_layers(Path::new(root), dir, names, ctx.signal);
    let problem = |status, summary: String| {
        Finding::new("env-secrets", status, summary).args(&["doctor", "--path", root])
    };
    if audit.missing != 0 {
        return problem(Status::Blocker,format!(
            "{} env layer secret(s) are stored, but no project env key is available here, so they cannot be read or migrated.",audit.missing
        )).action("Copy .hack.secret.key (mode 600, untracked) from a checkout that has it, or set HACK_ENV_SECRET_KEY to the same key. A new key cannot open these values.");
    }
    if audit.mismatched != 0 {
        return problem(
            Status::Blocker,
            format!(
                "Some env layer secrets do not open under this checkout's project env key ({} layer(s)).",
                audit.mismatched
            ),
        );
    }
    if audit.failures != 0 {
        return problem(
            Status::Incomplete,
            format!(
                "{} env layer(s) could not be inspected, so whether their secrets open is unknown.",
                audit.failures
            ),
        );
    }
    Finding::new(
        "env-secrets",
        Status::Ok,
        if audit.total == 0 {
            "No secrets in env layers.".into()
        } else {
            format!(
                "All {} env layer secret(s) open under the project env key.",
                audit.total
            )
        },
    )
}

fn git(ctx: &Context<'_>, root: &str, dir: &Path) -> [Finding; 2] {
    let project = Path::new(root);
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let inside = project
        .ancestors()
        .any(|p| !inputs::absent(&p.join(".git")));
    let args = ["doctor", "--fix", "--path", root];
    let files = |s, text| Finding::new("tracked-files", s, text);
    let ignore = |s, text| Finding::new("ignore-rules", s, text);
    let has_git = inside
        && worktree::git(project, &["rev-parse", "--is-inside-work-tree"], ctx.signal)
            .is_some_and(|s| s.trim() == "true");
    let tracked=match has_git.then(||doctor::generated_files(project,folder,ctx.signal)).flatten(){
        None if !inside=>files(Status::Info,"Not a Git checkout; no tracked files to check."),
        None=>files(Status::Incomplete,"Git could not list this checkout's tracked files (an unreadable index, or a repository Git refuses), so whether sensitive files are tracked is unknown.")
            .args(&["doctor","--path",root]),
        Some(state) if state.key=>files(Status::Blocker,"The project's env secret key is tracked in Git (a committed secret).").args(&args),
        Some(state)=>{
            let n=state.files+state.open+state.shared;
            if n==0{files(Status::Ok,"No machine-local or sensitive files are tracked.")}
            else{Finding::new("tracked-files",Status::Warn,format!("{n} machine-local or sensitive file(s) are tracked or not ignored.")).args(&args)}
        }
    };
    let rules = if !inside {
        ignore(Status::Ok, "Not a Git checkout; no ignore rules needed.")
    } else if !has_git {
        ignore(Status::Incomplete,"Git could not inspect this checkout, so whether its .hack/.gitignore keeps machine-local files out is unknown.").args(&["doctor","--path",root])
    } else {
        match settings::read_regular(&dir.join(".gitignore"), 1024 * 1024) {
            Ok(data)
                if std::str::from_utf8(&data)
                    .ok()
                    .is_some_and(|s| config::managed_ignore(Some(s)).as_deref() == Some(s)) =>
            {
                ignore(Status::Ok, "The committed .hack/.gitignore is current.")
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                ignore(Status::Warn, "The committed .hack/.gitignore is missing.").args(&args)
            }
            _ => ignore(Status::Warn, "The committed .hack/.gitignore is outdated.").args(&args),
        }
    };
    [tracked, rules]
}

fn agents(root: &str) -> Finding {
    let home = PathBuf::from(settings::var("HOME").unwrap_or_default());
    if home.is_absolute() && !agent::stale(Path::new(root), &home) {
        Finding::new(
            "agent-integrations",
            Status::Ok,
            "Agent integrations are current (or not installed).",
        )
    } else {
        Finding::new(
            "agent-integrations",
            Status::Warn,
            "Standalone Hack agent files are stale; the hack plugin replaces them.",
        )
        .args(&["setup", "migrate", "--path", root])
    }
}

pub(super) fn inspect(ctx: &Context<'_>, p: &Project) -> Vec<Finding> {
    let root = &p.root;
    let dir = Path::new(p.project_dir.as_deref().expect("live project"));
    let budget = ctx
        .deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(8));
    let failed = |id| {
        let message = if budget.is_zero() {
            "Not checked: the upgrade check ran out of time before this check.".to_owned()
        } else {
            let seconds = budget.as_secs_f64().round().max(1.);
            format!("Not checked: it took longer than {seconds} s.")
        };
        let status = if matches!(id, "agent-integrations" | "native-preflight") {
            Status::Warn
        } else {
            Status::Incomplete
        };
        Finding::new(id, status, message).args(&["doctor", "--path", root])
    };
    if budget.is_zero() || ctx.expired() {
        return [
            "env-format",
            "env-key",
            "tracked-files",
            "ignore-rules",
            "agent-integrations",
            "env-secrets",
            "project-store",
            "native-preflight",
        ]
        .map(failed)
        .into();
    }
    ctx.timed(budget, |ctx| {
        let completed = |finding: Finding| {
            if ctx.expired() {
                failed(finding.id)
            } else {
                finding
            }
        };
        let unknown = |id| {
            Finding::new(
                id,
                Status::Incomplete,
                format!("Not checked: {id} failed (unreadable)."),
            )
            .args(&["doctor", "--path", root])
        };
        let names = fs::read_dir(dir).ok().and_then(|entries| {
            entries
                .map(|e| e.ok()?.file_name().into_string().ok())
                .collect::<Option<Vec<_>>>()
        });
        let format = completed(names.as_ref().map_or_else(
            || unknown("env-format"),
            |list| format(ctx, root, dir, list),
        ));
        // These checks share a deadline but not a successful outcome.
        // Preserve completed results if a different checkout reader stalls.
        std::thread::scope(|scope| {
            let key =
                scope.spawn(|| completed(key::inspect(Path::new(root), ctx.signal, ctx.deadline)));
            let files = scope.spawn(|| git(ctx, root, dir).map(completed));
            let agents = completed(agents(root));
            let store = store::project(ctx, root, dir);
            let store = if ctx.expired() {
                Some(failed("project-store"))
            } else {
                store
            };
            let secrets = completed(names.as_ref().map_or_else(
                || unknown("env-secrets"),
                |list| secrets(ctx, root, dir, list),
            ));
            let [tracked, ignore] = files
                .join()
                .unwrap_or_else(|_| [unknown("tracked-files"), unknown("ignore-rules")]);
            let mut out = vec![
                format,
                key.join().unwrap_or_else(|_| unknown("env-key")),
                tracked,
                ignore,
                agents,
                secrets,
            ];
            out.extend(store);
            out
        })
    })
}
