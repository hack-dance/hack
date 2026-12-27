//! Collect a local diagnostic bundle. Once the private output directory
//! exists, never replay the request in another executable.
mod probe;
mod reader;
pub(crate) mod recovery;
use crate::{
    cli::Invocation,
    config::legacy::{self, Family},
    inputs, output,
    process::{QuitSignals, interrupted_exit},
    saved::Directory,
    settings,
};
use probe::Probe;
use reader::Client;
use recovery::Guidance;
use serde::Serialize;
use serde_json::json;
use std::{
    collections::HashSet,
    env,
    ffi::CString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

struct Bundle {
    dir: Directory,
    path: PathBuf,
    names: HashSet<String>,
    commands: Vec<Record>,
    guidance: Guidance,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    name: String,
    cmd: Vec<String>,
    exit_code: i32,
    file: PathBuf,
    bytes: usize,
}

fn changed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn log_stem(name: &str) -> String {
    let mut stem = String::new();
    for c in name.bytes() {
        if c.is_ascii_alphanumeric() || c == b'.' {
            stem.push(char::from(c.to_ascii_lowercase()));
        } else if !stem.is_empty() && !stem.ends_with('-') {
            stem.push('-')
        }
    }
    if stem.ends_with('-') {
        stem.pop();
    }
    stem.truncate(224);
    if stem.is_empty() {
        "capture".into()
    } else {
        stem
    }
}

impl Bundle {
    fn create(root: &Path, now: &str) -> io::Result<Self> {
        let base = Directory::hold(root, false).ok_or_else(changed)?;
        base.ensure_child(c".tmp")?;
        let temp = root.join(".tmp");
        let parent = Directory::hold(&temp, false).ok_or_else(changed)?;
        let name = format!("crash-capture-{}", now.replace([':', '.'], "-"));
        parent.create_child(&CString::new(name.as_str()).map_err(|_| changed())?)?;
        let path = temp.join(&name);
        let dir = Directory::hold(&path, true).ok_or_else(changed)?;
        Ok(Self {
            dir,
            path,
            names: HashSet::new(),
            commands: Vec::new(),
            guidance: Guidance::new(),
        })
    }
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let name = CString::new(name).map_err(|_| changed())?;
        self.dir.check().ok_or_else(changed)?;
        let mut file = self
            .dir
            .file(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        file.write_all(bytes)?;
        file.sync_data()?;
        if !self.dir.names(&name, &file.metadata()?) {
            return Err(changed());
        }
        self.dir.check().ok_or_else(changed)
    }
    fn json(&self, name: &str, data: &impl Serialize) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(data)?;
        bytes.push(b'\n');
        self.write(name, &bytes)
    }
    fn log(&mut self, name: &str) -> String {
        let stem = log_stem(name);
        let mut file = format!("{stem}.log");
        let mut suffix = 1;
        while !self.names.insert(file.clone()) {
            suffix += 1;
            file = format!("{stem}-{suffix}.log");
        }
        file
    }
    fn record(&mut self, request: Probe, client: &Client<'_>) -> io::Result<Option<String>> {
        self.dir.check().ok_or_else(changed)?;
        let reply = client.request(&request.args)?;
        let selected = if request.name == "hack_ps_project" {
            probe::compose_project(&reply)
        } else {
            None
        };
        let file = self.log(&request.name);
        let text = reply.render(&request.args);
        self.write(&file, text.as_bytes())?;
        self.guidance
            .observe(&request.name, reply.code, &reply.stdout, &reply.stderr);
        self.commands.push(Record {
            name: request.name,
            cmd: request.args,
            exit_code: reply.code,
            file: self.path.join(file),
            bytes: text.len(),
        });
        Ok(selected)
    }
    fn finish(&self, project: Option<&Path>, count: usize) -> io::Result<()> {
        let failures = self
            .commands
            .iter()
            .filter(|r| r.exit_code != 0)
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>();
        let (steps, workflow) = self.guidance.render(project);
        self.json(
            "commands.json",
            &json!({"results":self.commands,"errors":[]}),
        )?;
        self.json(
            "summary.json",
            &json!({
               "captureRoot":self.path,"projectRoot":project,"commandCount":self.commands.len(),
               "failureCount":failures.len(),"failedCommands":failures,"errors":[],
               "recovery":self.guidance,"nextSteps":steps
            }),
        )?;
        let failed = if failures.is_empty() {
            "none".into()
        } else {
            failures.join("\n- ")
        };
        let location = output::label(&self.path.to_string_lossy());
        let root = project
            .and_then(Path::to_str)
            .map(output::label)
            .unwrap_or_else(|| "<repo>".into());
        let readme = format!(
            "Crash capture bundle\n\nLocation: {location}\nProject root: {root}\n\nReview application output before sharing.\n\nRead in this order:\n- summary.json\n- commands.json\n- *.log command captures\n\nFailed commands:\n- {failed}\n\nSuggested recovery flow:\n{workflow}\n"
        );
        self.write("README.txt", readme.as_bytes())?;
        output::display::kv(
            "Crash capture complete",
            &[
                ("output", &location),
                ("commands", &self.commands.len().to_string()),
                ("errors", "0"),
                ("containers", &count.to_string()),
            ],
        )
    }
}

fn capture(cmd: &Invocation, family: Family, start: &Path, client: &Client<'_>) -> io::Result<()> {
    let project = match &family {
        Family::Compose(p) => Some(p),
        _ => None,
    };
    let root = project.map(|p| p.root.as_path());
    let project_name = project.and_then(|p| {
        let config = legacy::read(&p.dir)?.ok()?;
        config["name"]
            .as_str()
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| p.root.file_name()?.to_str())
            .map(str::to_owned)
    });
    let now = output::now();
    let window = cmd
        .value("since")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("45m");
    let mut bundle = Bundle::create(root.unwrap_or(start), &now)?;
    let mut compose = None;
    for request in probe::initial(
        root.and_then(Path::to_str),
        window,
        cfg!(target_os = "macos"),
    ) {
        if project.is_some_and(|p| !p.unchanged()) {
            return Err(changed());
        }
        if let Some(name) = bundle.record(request, client)? {
            compose = Some(name)
        }
    }
    bundle.json(
        "metadata.json",
        &json!({
           "capturedAt":now,
           "platform":if cfg!(target_os="macos"){"darwin"}else{env::consts::OS},
           "arch":match env::consts::ARCH{"aarch64"=>"arm64","x86_64"=>"x64",other=>other},
           "cwd":client.cwd,"captureRoot":bundle.path,"startDir":start,"logWindow":window,
           "projectRoot":root,"projectName":project_name,"composeProject":compose
        }),
    )?;
    let containers = match compose.as_deref() {
        Some(name) => probe::containers(client, name)?,
        None => Vec::new(),
    };
    bundle.json(
        "containers.json",
        &json!({"composeProject":compose,"containers":containers}),
    )?;
    for name in &containers {
        for request in probe::service(name) {
            bundle.record(request, client)?;
        }
    }
    bundle.finish(root, containers.len())
}

pub fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["path", "since", "no-interactive"]) || settings::pending_candidate() {
        return None;
    }
    let start = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let Ok(start) = start.canonicalize() else {
        return Some(output::closed(
            false,
            "Cannot read the selected capture directory.",
        ));
    };
    let family = match legacy::discover(&start) {
        Some(Family::Conflict) => return Some(inputs::conflict(false)),
        Some(Family::Native) => return Some(inputs::legacy_only(false)),
        Some(f) => f,
        None => {
            return Some(output::closed(
                false,
                "Could not verify the project for crash capture.",
            ));
        }
    };
    let signals = QuitSignals::listen().ok()?;
    let cwd = env::current_dir().ok()?;
    let client = Client {
        exe,
        cwd: &cwd,
        signal: &signals.status,
    };
    let result = capture(cmd, family, &start, &client);
    Some(if let Some(code) = interrupted_exit(&signals.status) {
        Ok(code)
    } else {
        match result {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Err(err),
            Err(_) => output::closed(
                false,
                "Could not finish the private crash capture. Check the selected directory, .tmp ownership and free space. Any partial capture was retained.",
            ),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_use_a_single_argument_and_do_not_request_container_environments() {
        let window = "1h' ; echo injection";
        let list = probe::initial(Some("/work/repo"), window, true);
        assert_eq!(list.len(), 17);
        for item in &list {
            assert_ne!(item.args[0], "/bin/sh");
            if item.name.starts_with("mac_log") {
                assert_eq!(item.args[3], window);
            }
        }
        let [inspect, logs] = probe::service("web");
        let template = &inspect.args[5];
        assert!(
            template.contains("OOMKilled")
                && !template.contains("Config")
                && !template.contains("Health")
        );
        assert_eq!(
            logs.args,
            ["docker", "logs", "--timestamps", "--tail", "300", "web"]
        );
    }

    #[test]
    fn warnings_drive_the_recovery_checklist_and_paths_are_quoted() {
        let mut g = Guidance::new();
        g.observe("hack_doctor_project",0,"hack restart\nhack restart\nhack doctor --fix\nManual follow-up:\n- disk: verify usage\n- agent integrations: ignored\n\n- ignored: after block","");
        g.observe("hack_global_status", 0, r#"{"summary":{"ok":false}}"#, "");
        g.observe("hack_daemon_status", 1, "", "run hack daemon clear");
        g.observe("hack_daemon_logs", 0, "hack down", "");
        let data = serde_json::to_value(&g).unwrap();
        assert_eq!(
            data["temporaryBreakage"],
            json!([
                "hack restart",
                "hack global up",
                "hack daemon clear",
                "hack daemon start"
            ])
        );
        assert_eq!(data["configurationRepair"], json!(["hack doctor --fix"]));
        assert_eq!(data["followUp"], json!(["disk: verify usage"]));
        let (steps, text) = g.render(Some(Path::new("/root/a b'c")));
        assert!(steps[0].contains("hack doctor --path '/root/a b'\"'\"'c'"));
        assert!(
            text.contains("Fix now:")
                && text.contains("Verify:")
                && text.contains("If it still fails:")
        );
        assert!(text.contains("hack restart --path ") && !text.contains("hack global up --path "));
    }

    #[test]
    fn unknown_failures_and_retirement_are_recommendations_only() {
        let mut g = Guidance::new();
        g.observe("hack_global_status", 1, "", "unavailable");
        g.observe(
            "hack_doctor_project",
            1,
            "Manual follow-up:\n- secret integrity: consider hack secrets retire-store",
            "",
        );
        let (_, text) = g.render(Some(Path::new("/work/repo")));
        assert!(text.contains("Review hack_global_status.log"));
        assert!(text.contains("hack secrets retire-store --path /work/repo"));
        assert!(!text.contains("--yes"));
    }

    #[test]
    fn names_are_stable_bounded_and_safe() {
        assert_eq!(log_stem("Hack_PS_PROJECT"), "hack-ps-project");
        assert_eq!(log_stem(&"X".repeat(384)).len(), 224);
        assert!(!log_stem("docker_logs_../../path").contains('/'));
    }
}
