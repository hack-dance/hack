//! Build argv without invoking a shell. Consume only validated fields, fuse
//! every option to its value and leave child arguments beyond the delimiter.
use super::{Session, selection};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) struct Plan<'a> {
    pub name: &'a str,
    pub tool: &'a str,
    pub argv: Vec<String>,
    pub timeout: u64,
    pub project: Option<String>,
}

struct Args<'a> {
    input: &'a Value,
    items: Vec<String>,
}
impl Args<'_> {
    fn add(&mut self, items: &[&str]) {
        self.items.extend(items.iter().map(|v| v.to_string()));
    }
    fn flag(&mut self, key: &str, opt: &str) {
        if self.input[key] == true {
            self.items.push(format!("--{opt}"));
        }
    }
    fn value(&mut self, key: &str, opt: &str, empty: bool) {
        if let Some(v) = self.input.get(key) {
            if let Some(s) = v.as_str() {
                if empty || !s.is_empty() {
                    self.items.push(format!("--{opt}={s}"));
                }
            } else if let Some(n) = v.as_u64() {
                self.items.push(format!("--{opt}={n}"));
            }
        }
    }
    fn list(&mut self, key: &str, opt: &str) {
        if let Some(values) = self.input[key].as_array().filter(|xs| !xs.is_empty()) {
            let joined = values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(",");
            self.items.push(format!("--{opt}={joined}"));
        }
    }
    fn scope(&mut self, path: Option<String>) {
        self.items.extend(path);
        self.value("branch", "branch", false);
        self.list("profiles", "profile");
    }
    fn target(&mut self, tool: &str) {
        match tool {
            "target" => self.add(&["project", "target", "--json"]),
            "task.list" => self.add(&["project", "task", "list", "--json"]),
            _ => self.add(&["project", "task", "inspect", "--json"]),
        }
        for (key, opt) in [
            ("projectName", "project"),
            ("path", "path"),
            ("branch", "branch"),
            ("service", "service"),
            ("env", "env"),
            ("expectGeneration", "expect-generation"),
        ] {
            self.value(key, opt, true);
        }
        if let Some(task) = self.input["task"].as_str() {
            self.add(&["--", task]);
        }
    }
    fn logs(&mut self, tail: bool) {
        self.add(&["--json", if tail { "--follow" } else { "--no-follow" }]);
        self.flag("loki", "loki");
        self.flag("compose", "compose");
        self.value("tail", "tail", false);
        self.value("query", "query", false);
        self.list("services", "services");
        self.value("since", "since", false);
        self.value("until", "until", false);
        if let Some(service) = self.input["service"].as_str() {
            self.add(&[service]);
        }
    }
    fn launch(&mut self, detached: bool) {
        self.value("workdir", "workdir", false);
        if detached {
            self.add(&["--detach", "--json"]);
            for (key, opt) in [
                ("requestKey", "request-key"),
                ("timeoutMs", "timeout-ms"),
                ("stallAfterMs", "stall-after-ms"),
                ("capture", "capture"),
            ] {
                self.value(key, opt, false);
            }
        }
        self.add(&["--", self.input["service"].as_str().unwrap()]);
        if let Some(cmd) = self.input["cmd"].as_array() {
            self.items
                .extend(cmd.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    }
}

impl<'a> Plan<'a> {
    pub(super) fn new(
        session: &Session,
        name: &'a str,
        input: &Value,
    ) -> Result<Self, &'static str> {
        let tool = name.strip_prefix("hack.project.").unwrap_or(name);
        let mut a = Args {
            input,
            items: vec![],
        };
        let mut timeout = 120_000;
        let mut project = None;
        match tool {
            "hack.projects.list" => {
                a.add(&["projects", "--json"]);
                a.value("filter", "project", false);
                a.flag("includeGlobal", "include-global");
                a.flag("includeUnregistered", "all");
            }
            "target" | "task.list" | "task.inspect" => a.target(tool),
            "instances" => {
                project = selection::resolve(session, tool, input)?;
                a.add(&["projects", "--json"]);
                a.items.push(format!(
                    "--project={}",
                    project.as_deref().ok_or("project_not_found")?
                ));
            }
            other => {
                let selector = selection::resolve(session, tool, input)?;
                let start = other == "command.start";
                match other {
                    "status" => a.add(&["ps"]),
                    "logs.snapshot" | "logs.tail" => a.add(&["logs"]),
                    "env.explain" => a.add(&["env", "explain"]),
                    "env.keys" => a.add(&["env", "list"]),
                    "command.start" => a.add(&[input["operation"].as_str().unwrap()]),
                    "command.read" => a.add(&["commands", "read"]),
                    "command.inspect" => a.add(&["commands", "show"]),
                    "command.cancel" => a.add(&["commands", "cancel"]),
                    "doctor" | "open" | "init" | "exec" | "run" | "up" | "down" | "restart" => {
                        a.add(&[other])
                    }
                    _ => return Err("invalid_arguments"),
                }
                a.scope(selector);
                match other {
                    "status" | "doctor" => a.add(&["--json"]),
                    "up" => a.add(&["--detach"]),
                    "exec" | "run" | "command.start" => {
                        if !start {
                            timeout = input["timeoutMs"].as_u64().unwrap_or(timeout);
                        }
                        a.launch(start);
                    }
                    "command.read" | "command.cancel" | "command.inspect" => {
                        if other == "command.read" {
                            let wait = input["waitMs"].as_u64().unwrap_or(25_000);
                            a.value("after", "after", true);
                            a.items.push(format!("--wait-ms={wait}"));
                            a.value("maxBytes", "max-bytes", false);
                            timeout = wait + 20_000;
                        } else {
                            timeout = 30_000;
                        }
                        a.add(&["--json", "--", input["commandId"].as_str().unwrap()]);
                    }
                    "logs.snapshot" | "logs.tail" => {
                        let tail = other == "logs.tail";
                        if tail {
                            timeout = input["maxMs"].as_u64().unwrap_or(5000);
                        }
                        a.logs(tail);
                    }
                    "open" => {
                        a.add(&["--json"]);
                        if let Some(target) = input["target"].as_str().filter(|v| !v.is_empty()) {
                            if target.starts_with('-') {
                                a.add(&["--"]);
                            }
                            a.add(&[target]);
                        }
                    }
                    "init" => {
                        timeout = 180_000;
                        a.add(&["--auto"]);
                        a.value("name", "name", false);
                        a.value("devHost", "dev-host", false);
                        a.flag("oauth", "oauth");
                        a.value("oauthTld", "oauth-tld", false);
                        a.flag("manual", "manual");
                        a.flag("noDiscovery", "no-discovery");
                    }
                    "env.explain" | "env.keys" => {
                        for key in ["env", "service", "target"] {
                            a.value(key, key, false);
                        }
                        a.add(&["--json"]);
                        if let Some(key) = input["key"].as_str() {
                            a.add(&["--", key]);
                        }
                    }
                    _ => (),
                }
            }
        }
        Ok(Self {
            name,
            tool,
            argv: a.items,
            timeout,
            project,
        })
    }

    pub(super) fn audit<'b>(
        &self,
        input: &Value,
        command: &'b str,
    ) -> Option<std::borrow::Cow<'b, str>> {
        match self.tool {
            "command.inspect" | "command.read" => None,
            "command.start" => {
                let args = input["cmd"].as_array().unwrap();
                let program = args
                    .first()
                    .and_then(Value::as_str)
                    .and_then(|s| Path::new(s).file_name())
                    .and_then(|p| p.to_str())
                    .unwrap_or("");
                let digest =
                    hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(args).unwrap()));
                Some(
                    format!(
                        "hack {} --detach service={} argv0={program} args={} sha256={digest:x}",
                        self.argv[0],
                        input["service"].as_str().unwrap(),
                        args.len()
                    )
                    .into(),
                )
            }
            _ => Some(command.into()),
        }
    }
}
