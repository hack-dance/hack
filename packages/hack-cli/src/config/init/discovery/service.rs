use super::{Candidate, Draft, project};
use std::{collections::BTreeSet, path::Path};

pub(super) fn flag<'a>(command: &'a str, option: &str) -> Option<&'a str> {
    let lower = command.to_ascii_lowercase();
    for (i, _) in lower.match_indices(option) {
        let tail = &command[i + option.len()..];
        if let Some(value) = tail
            .strip_prefix([' ', '='])
            .and_then(|rest| rest.split_whitespace().next())
        {
            return Some(value.trim_matches(['\'', '"']));
        }
    }
    None
}

fn port(value: &str) -> Option<u16> {
    let length = value.bytes().take(5).take_while(u8::is_ascii_digit).count();
    (length >= 2)
        .then(|| value[..length].parse::<u16>().ok())
        .flatten()
        .filter(|port| *port > 0)
}

pub(in crate::config::init) fn infer(command: &str) -> Option<u16> {
    let lower = command.to_ascii_lowercase();
    for prefix in ["--port ", "--port="] {
        if let Some((_, value)) = lower.split_once(prefix)
            && let Some(number) = port(value.trim_start())
        {
            return Some(number);
        }
    }
    let words = lower.split_whitespace().collect::<Vec<_>>();
    for prefix in ["-p", "-p=", "port="] {
        for (i, word) in words.iter().enumerate() {
            let raw = if prefix == "-p" && *word == prefix {
                words.get(i + 1).copied()
            } else if prefix.ends_with('=') {
                word.strip_prefix(prefix)
            } else {
                None
            };
            if let Some(value) = raw
                && value.len() <= 5
                && value.bytes().all(|b| b.is_ascii_digit())
                && let Some(number) = port(value)
            {
                return Some(number);
            }
        }
    }
    None
}

pub(in crate::config::init) fn standard_port(name: &str) -> u16 {
    [
        ("api", 4000),
        ("email", 8788),
        ("vite", 5173),
        ("admin", 3001),
    ]
    .into_iter()
    .find_map(|(key, port)| name.contains(key).then_some(port))
    .unwrap_or(3000)
}

fn marker(dir: &Path) -> Option<&'static str> {
    let mut names = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect::<Vec<_>>();
    names.sort();
    for name in names {
        match name.as_str() {
            n if n.ends_with(".csproj") || n.ends_with(".fsproj") => return Some("dotnet"),
            "go.mod" => return Some("go"),
            "Cargo.toml" => return Some("rust"),
            "pyproject.toml" | "requirements.txt" => return Some("python"),
            "mix.exs" => return Some("elixir"),
            "Gemfile" => return Some("ruby"),
            _ => {}
        }
    }
    None
}

fn runtime(dir: &Path, root: &Path, command: &str) -> Option<&'static str> {
    if let Some(found) = marker(dir) {
        return Some(found);
    }
    if let Some(raw) = flag(command, "--project")
        && let Ok(path) = root.join(raw).canonicalize()
        && path.starts_with(root)
    {
        if path
            .extension()
            .is_some_and(|ext| ext == "csproj" || ext == "fsproj")
        {
            return Some("dotnet");
        }
        let folder = if path.is_file() {
            path.parent()?
        } else {
            &path
        };
        if let Some(found) = marker(folder) {
            return Some(found);
        }
    }
    let lower = command.to_ascii_lowercase();
    for (pattern, runtime) in [
        ("dotnet", "dotnet"),
        ("go run", "go"),
        ("cargo", "rust"),
        ("python", "python"),
        ("mix", "elixir"),
    ] {
        let boundary = |b: u8| !b.is_ascii_alphanumeric() && b != b'_';
        for (i, _) in lower.match_indices(pattern) {
            let next = lower.as_bytes().get(i + pattern.len());
            if (i == 0 || boundary(lower.as_bytes()[i - 1]))
                && (if pattern == "go run" {
                    next.is_none_or(|c| boundary(*c))
                } else {
                    next.is_some_and(u8::is_ascii_whitespace)
                })
            {
                return Some(runtime);
            }
        }
    }
    None
}

pub(in crate::config::init) fn unique(base: &str, used: &mut BTreeSet<String>) -> String {
    let mut name = base.to_owned();
    let mut suffix = 2;
    while !used.insert(name.clone()) {
        name = format!("{base}-{suffix}");
        suffix += 1
    }
    name
}

impl Candidate<'_> {
    pub fn name(&self) -> String {
        let last = |s: &str| project::slug(s).unwrap_or_else(|| "project".into());
        let dir = self
            .pkg
            .dir
            .file_name()
            .and_then(|file| file.to_str())
            .map_or_else(|| "www".to_owned(), last);
        let candidate = if let Some((_, suffix)) = self.script.split_once(':')
            && !suffix.is_empty()
        {
            last(&suffix.replace(':', "-"))
        } else if dir == "www"
            && let Some(package) = &self.pkg.name
        {
            last(package.rsplit('/').next().unwrap_or(""))
        } else {
            dir.clone()
        };
        if candidate == "project" {
            dir
        } else {
            candidate
        }
    }
    pub fn http(&self) -> bool {
        let text = format!("{} {}", self.script, self.command).to_ascii_lowercase();
        ![
            "worker",
            "queue",
            "cron",
            "job",
            "bull",
            "scheduler",
            "pipeline",
        ]
        .iter()
        .any(|signal| text.contains(signal))
    }
    pub fn port(&self, name: &str) -> u16 {
        infer(self.command).unwrap_or_else(|| standard_port(name))
    }
    pub fn suggested(&self, port: Option<u16>) -> String {
        let script = if self
            .script
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_:.-".contains(&b))
        {
            self.script.to_owned()
        } else {
            crate::launcher::quote(self.script)
        };
        let base = format!("bun run {script}");
        let Some(p) = port else { return base };
        let text = self.command.to_ascii_lowercase();
        if text.contains("next") && text.contains("dev") {
            format!("{base} -- -p {p} -H 0.0.0.0")
        } else {
            format!("{base} -- --port {p} --host 0.0.0.0")
        }
    }
    pub(super) fn draft(
        &self,
        root: &Path,
        name: String,
        port: Option<u16>,
        warnings: &mut Vec<String>,
    ) -> Option<Draft> {
        let mut draft = Draft::manual();
        let dir = self.pkg.dir.to_str()?;
        if dir != "." {
            draft.work = format!("/app/{dir}");
        }
        if let Some(runtime) = runtime(&root.join(dir), root, self.command) {
            draft.image = "alpine:3".into();
            draft.comments.push(format!("TODO(hack-init): {name} looks like a {runtime} service — set a matching image and command"));
            warnings.push(format!("{name}: looks like a {runtime} service — using placeholder image \"alpine:3\"; set a matching image and command"));
        }
        draft.name = name;
        draft.command = self.suggested(port);
        draft.port = port;
        Some(draft)
    }
}

pub(super) fn assign(drafts: &mut [Draft]) {
    let primary = drafts
        .iter()
        .position(|draft| draft.name == "www" && draft.port.is_some())
        .or_else(|| drafts.iter().position(|draft| draft.port.is_some()));
    let mut labels = BTreeSet::new();
    for (i, draft) in drafts.iter_mut().enumerate() {
        if draft.port.is_none() || Some(i) == primary {
            continue;
        }
        let base = match draft.name.as_str() {
            n if n.contains("api") => "api",
            "www" | "web" => "www",
            name => name,
        };
        draft.label = unique(base, &mut labels);
    }
}
