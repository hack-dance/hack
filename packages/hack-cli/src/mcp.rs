//! Local JSON-RPC over stdio. Each process is one session. Tool calls can
//! finish out of order, but only this loop reads stdin or writes stdout.
mod arguments;
mod budget;
mod command;
mod projection;
mod selection;
mod validation;

use crate::{
    agent::onboarding,
    cli,
    process::{self, QuitSignals},
    settings,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../mcp.json")).expect("generated MCP catalog")
});
const MAX_REQUEST: usize = 10 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 32;

struct Session {
    home: PathBuf,
    registry: PathBuf,
    exe: PathBuf,
    caller: String,
}

impl Session {
    fn capture(exe: &Path) -> Option<Self> {
        Some(Self {
            home: settings::home()?,
            registry: settings::absolute(&settings::config_path()?)?
                .with_file_name("projects.json"),
            exe: exe.to_owned(),
            caller: format!("mcp:{}", process::uuid().ok()?),
        })
    }
    fn handle(&self, request: Value, cancel: &AtomicBool) -> Result<Value, Fault> {
        let params = &request["params"];
        match request["method"].as_str() {
            Some("initialize") => {
                let requested = &params["protocolVersion"];
                if !requested.is_string()
                    || !params["capabilities"].is_object()
                    || !params["clientInfo"]["name"].is_string()
                    || !params["clientInfo"]["version"].is_string()
                {
                    return Err(invalid());
                }
                let protocol = if CATALOG["supported"].as_array().unwrap().contains(requested) {
                    requested
                } else {
                    &CATALOG["protocol"]
                };
                Ok(
                    json!({"protocolVersion":protocol,"capabilities":CATALOG["capabilities"],"serverInfo":{"name":CATALOG["name"],"version":cli::VERSION}}),
                )
            }
            Some("ping") => Ok(json!({})),
            Some("tools/list") => {
                let mut tools = CATALOG["tools"].clone();
                for tool in tools.as_array_mut().unwrap() {
                    tool["outputSchema"] = CATALOG["outputSchema"].clone();
                }
                Ok(json!({"tools":tools}))
            }
            Some("prompts/list") => Ok(json!({"prompts":CATALOG["prompts"]})),
            Some("prompts/get") => prompt(params),
            Some("tools/call") => {
                let name = params["name"].as_str().ok_or_else(invalid)?;
                let args = match validation::arguments(name, params.get("arguments")) {
                    Ok(args) => args,
                    Err(answer) => return Ok(answer),
                };
                let plan = match arguments::Plan::new(self, name, &args) {
                    Ok(plan) => plan,
                    Err(reason) => return Ok(validation::refusal(reason, None)),
                };
                if cancel.load(Ordering::Acquire) {
                    return Err(cancelled());
                }
                Ok(
                    command::execute(self, &plan, &args, cancel).unwrap_or_else(|_| {
                        validation::untyped("Could not complete the Hack command.")
                    }),
                )
            }
            Some(_) => Err((-32601, "Method not found".into())),
            _ => Err((-32600, "Invalid request".into())),
        }
    }
}

type Fault = (i32, String);
fn invalid() -> Fault {
    (-32602, "Invalid parameters".into())
}
fn cancelled() -> Fault {
    (-32800, "Request cancelled".into())
}

fn prompt(params: &Value) -> Result<Value, Fault> {
    if params["name"] != "hack-init" {
        return Err((-32602, "Prompt not found".into()));
    }
    let args = &params["arguments"];
    if params.get("arguments").is_some()
        && !args
            .as_object()
            .is_some_and(|a| a.values().all(Value::is_string))
    {
        return Err(invalid());
    }
    let field = |name: &str| args[name].as_str().filter(|s| !s.is_empty());
    let text = if let Some(path) = field("repoRoot")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
    {
        let root = settings::absolute(Path::new(path))
            .filter(|p| p.exists())
            .ok_or_else(|| {
                (
                    -32602,
                    "MCP error -32602: E_PROJECT_NOT_FOUND: Path not found.".into(),
                )
            })?;
        onboarding::mcp_inventory(&root).map_err(|code| {
            let number = if code == "E_UNEXPECTED" {
                -32603
            } else {
                -32602
            };
            (
                number,
                format!("MCP error {number}: {code}: hack-init could not inventory the repo."),
            )
        })?
    } else {
        onboarding::mcp_without_inventory(
            field("mode") == Some("new-project"),
            field("projectName"),
            field("devHost"),
            CATALOG["gap"].as_str().unwrap(),
        )
        .ok_or_else(invalid)?
    };
    Ok(json!({"messages":[{"role":"user","content":{"type":"text","text":text}}]}))
}

fn response(id: &Value, result: Result<Value, Fault>) -> Vec<u8> {
    let answer = match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err((code, message)) => {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
        }
    };
    let mut bytes = serde_json::to_vec(&answer).unwrap();
    bytes.push(b'\n');
    bytes
}

struct Call {
    id: Value,
    cancel: Arc<AtomicBool>,
    work: JoinHandle<Vec<u8>>,
}

#[derive(Default)]
struct Channel {
    calls: Vec<Call>,
    replies: VecDeque<Vec<u8>>,
    offset: usize,
    buffer: Vec<u8>,
    discard: bool,
}

impl Drop for Channel {
    fn drop(&mut self) {
        for call in &self.calls {
            call.cancel.store(true, Ordering::Release);
        }
        for call in self.calls.drain(..) {
            let _ = call.work.join();
        }
    }
}

impl Channel {
    fn accept(&mut self, session: &Arc<Session>, frame: &[u8]) -> io::Result<()> {
        let Ok(request) = serde_json::from_slice::<Value>(frame) else {
            self.replies
                .push_back(response(&Value::Null, Err((-32700, "Parse error".into()))));
            return Ok(());
        };
        if request["jsonrpc"] != "2.0" || !request["method"].is_string() {
            if request.get("result").is_none() && request.get("error").is_none() {
                self.replies.push_back(response(
                    &Value::Null,
                    Err((-32600, "Invalid request".into())),
                ));
            }
            return Ok(());
        }
        let Some(id) = request.get("id") else {
            if request["method"] == "notifications/cancelled" {
                for call in &self.calls {
                    if call.id == request["params"]["requestId"] {
                        call.cancel.store(true, Ordering::Release);
                    }
                }
            }
            return Ok(());
        };
        if !matches!(id, Value::String(_) | Value::Number(_))
            || self.calls.iter().any(|call| call.id == *id)
        {
            self.replies.push_back(response(
                &Value::Null,
                Err((-32600, "Invalid request id".into())),
            ));
        } else if self.calls.len() >= MAX_IN_FLIGHT {
            self.replies.push_back(response(
                id,
                Err((-32000, "Too many active requests".into())),
            ));
        } else {
            let id = id.clone();
            let session = session.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = cancel.clone();
            let work = thread::Builder::new().spawn(move || {
                let id = request["id"].clone();
                let reply = session.handle(request, &flag);
                response(&id, reply)
            })?;
            self.calls.push(Call { id, cancel, work });
        }
        Ok(())
    }

    fn receive(&mut self, session: &Arc<Session>, bytes: &[u8]) -> io::Result<()> {
        for line in bytes.split_inclusive(|c| *c == b'\n') {
            if self.buffer.len() + line.len() > MAX_REQUEST {
                self.discard = true;
                self.buffer.clear();
            }
            if !self.discard {
                self.buffer.extend_from_slice(line);
            }
            if line.ends_with(b"\n") {
                if self.discard {
                    self.replies.push_back(response(
                        &Value::Null,
                        Err((-32600, "Request too large".into())),
                    ));
                    self.discard = false;
                } else {
                    let frame = std::mem::take(&mut self.buffer);
                    if !frame.trim_ascii().is_empty() {
                        self.accept(session, &frame)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn collect(&mut self) {
        let mut i = 0;
        while i < self.calls.len() {
            if !self.calls[i].work.is_finished() {
                i += 1;
                continue;
            }
            let call = self.calls.swap_remove(i);
            let reply = call
                .work
                .join()
                .unwrap_or_else(|_| response(&call.id, Err((-32603, "Internal error".into()))));
            if !call.cancel.load(Ordering::Acquire) {
                self.replies.push_back(reply);
            }
        }
    }

    fn run(&mut self, session: Arc<Session>, signals: &QuitSignals) -> io::Result<()> {
        let mut buf = [0; 8192];
        let mut stdout = io::stdout().lock();
        // Poll the raw fd, without a buffered read that can strand a second
        // request. Limit each write to an atomic pipe chunk. Backpressure on
        // replies cannot strand a shutdown or cancel behind a blocking flush.
        let pipe_buf = unsafe { libc::fpathconf(1, libc::_PC_PIPE_BUF) }.clamp(512, 8192) as usize;
        while signals.status.load(Ordering::Acquire) == 0 {
            self.collect();
            let mut fds = [
                libc::pollfd {
                    fd: 0,
                    events: if self.replies.len() < MAX_IN_FLIGHT {
                        libc::POLLIN
                    } else {
                        0
                    },
                    revents: 0,
                },
                libc::pollfd {
                    fd: 1,
                    events: if self.replies.is_empty() {
                        0
                    } else {
                        libc::POLLOUT
                    },
                    revents: 0,
                },
            ];
            if unsafe {
                libc::poll(
                    fds.as_mut_ptr(),
                    2,
                    if self.calls.is_empty() { 100 } else { 10 },
                )
            } < 0
            {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                break;
            }
            if fds[0].revents != 0 {
                let count = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
                if count == 0 {
                    break;
                }
                if count < 0 {
                    let e = io::Error::last_os_error();
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        continue;
                    }
                    return Err(e);
                }
                self.receive(&session, &buf[..count as usize])?;
            }
            if fds[1].revents & libc::POLLOUT != 0
                && let Some(reply) = self.replies.front()
            {
                let end = (self.offset + pipe_buf).min(reply.len());
                stdout.write_all(&reply[self.offset..end])?;
                stdout.flush()?;
                self.offset = end;
                if end == reply.len() {
                    self.replies.pop_front();
                    self.offset = 0;
                }
            }
        }
        Ok(())
    }
}

pub fn serve(exe: &Path) -> io::Result<ExitCode> {
    let Some(session) = Session::capture(exe) else {
        eprintln!("Could not resolve the Hack MCP session home.");
        return Ok(ExitCode::FAILURE);
    };
    let signals = QuitSignals::listen()?;
    Channel::default().run(Arc::new(session), &signals)?;
    Ok(ExitCode::SUCCESS)
}
