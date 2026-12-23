//! The client's configured endpoint is not a daemon identity. Compare the
//! private fingerprints on both sides of every inventory, even an empty one.
use super::{Error, Result};
use crate::{
    compose::{
        client::Client,
        launch::engine::{fingerprint, selection_endpoint},
    },
    host::Program,
    process::{Task, interrupted_exit},
    saved::compose::Generation,
};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const BUDGET: Duration = Duration::from_secs(5);

#[derive(PartialEq)]
struct Location {
    path: PathBuf,
    device: u64,
    inode: u64,
    changed: (i64, i64),
}

impl Location {
    fn read(path: &Path, socket: bool) -> Option<Self> {
        let path = path.canonicalize().ok()?;
        let m = fs::metadata(&path).ok()?;
        let valid = if socket {
            m.file_type().is_socket()
        } else {
            m.is_file()
        };
        if !valid {
            return None;
        }
        Some(Self {
            path,
            device: m.dev(),
            inode: m.ino(),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }
}

fn valid(id: &str) -> bool {
    !id.is_empty()
        && id != "null"
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":-".contains(&c))
}

fn direct(socket: &Path, remaining: Duration) -> Option<String> {
    // There is no TCP fallback, proxy or redirect. Only the selected local
    // Docker socket can answer this request.
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .unix_socket(socket.to_owned())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(remaining)
        .build()
        .ok()?
        .get("http://localhost/info")
        .send()
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let mut bytes = vec![];
    response
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value["ID"].as_str().filter(|s| valid(s)).map(String::from)
}

pub(super) struct Engine<'a, G = &'a Generation> {
    pub client: &'a Client<'a>,
    pub generation: G,
    owner: String,
    selection: String,
    binary: Location,
    socket: Option<Location>,
    daemon: String,
    admitted: bool,
}

impl<'a> Engine<'a> {
    pub fn bind(client: &'a Client, generation: &'a Generation) -> Result<Self> {
        let expected = generation.requires_engine().then_some(generation);
        Engine::probe(client, &generation.owner, expected)?.attach(generation)
    }
}

// A fresh project has no generation until the private inputs are opened.
// Keep the admitted client, binary, socket and daemon through publication.
// Only a bound engine can inspect or change a generation's resources.
impl<'a> Engine<'a, ()> {
    pub(super) fn probe(
        client: &'a Client,
        owner: &str,
        expected: Option<&Generation>,
    ) -> Result<Self> {
        let (selection, path) = selection_endpoint(client, owner).ok_or(Error::Unverified)?;
        if expected.is_some_and(|g| g.owner != owner || selection != g.selection) {
            return Err(Error::Changed);
        }
        let mut engine = Self {
            client,
            owner: owner.into(),
            generation: (),
            selection,
            binary: binary(client).ok_or(Error::Unverified)?,
            socket: path.and_then(|p| Location::read(&p, true)),
            daemon: String::new(),
            admitted: false,
        };
        let daemon = engine.observe(true, Instant::now() + BUDGET)?;
        if expected.is_some_and(|g| daemon != g.daemon) {
            return Err(Error::Changed);
        }
        engine.daemon = daemon;
        Ok(engine)
    }
    /// Only routing metadata needs the public daemon ID. Match it against
    /// the fingerprint admitted by the saved generation before using it.
    pub(super) fn ingress_id(&self, deadline: Instant) -> Result<String> {
        let id = self.cli(deadline.min(Instant::now() + BUDGET))?;
        self.check()?;
        self.matches_id(&id).then_some(id).ok_or(Error::Changed)
    }

    pub(super) fn attach(self, generation: &'a Generation) -> Result<Engine<'a>> {
        self.check()?;
        if self.owner != generation.owner
            || self.client.cwd != generation.root
            || (!generation.stopped
                && (self.selection != generation.selection || self.daemon != generation.daemon))
        {
            return Err(Error::Changed);
        }
        Ok(Engine {
            generation,
            client: self.client,
            owner: self.owner,
            selection: self.selection,
            binary: self.binary,
            socket: self.socket,
            daemon: self.daemon,
            admitted: self.admitted,
        })
    }
}

impl<G> Engine<'_, G> {
    pub fn check(&self) -> Result<()> {
        if interrupted_exit(self.client.signal).is_some() {
            return Err(Error::Unverified);
        }
        let (selection, path) =
            selection_endpoint(self.client, &self.owner).ok_or(Error::Unverified)?;
        if self.selection != selection
            || binary(self.client).as_ref() != Some(&self.binary)
            || self.socket != path.and_then(|p| Location::read(&p, true))
        {
            return Err(Error::Changed);
        }
        Ok(())
    }

    pub fn verify_binary(&self, path: &Path) -> Result<()> {
        if Location::read(path, false).as_ref() != Some(&self.binary) {
            return Err(Error::Changed);
        }
        Ok(())
    }

    pub fn command(&self, args: &[&str]) -> Result<Command> {
        self.isolate(&self.client.helper(args))
    }

    // Isolation snapshots argv for execve. Finish the argument list before
    // calling this method, even when more options depend on the workload.
    pub fn isolate(&self, child: &Command) -> Result<Command> {
        self.check()?;
        let command = Program::isolated(child).ok_or(Error::Unverified)?;
        self.verify_binary(Path::new(command.get_program()))?;
        Ok(command)
    }

    fn cli(&self, deadline: Instant) -> Result<String> {
        let mut cmd = self.command(&["info", "--format", "{{json .ID}}"])?;
        let reply = Task::capture_bounded(
            &mut cmd,
            &[],
            self.client.signal,
            time_left(deadline)?,
            1024,
            16 * 1024,
        )
        .map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                Error::Timeout
            } else {
                Error::Unverified
            }
        })?;
        if !reply.status.success() {
            return Err(Error::Unverified);
        }
        let id: String = serde_json::from_slice(&reply.stdout).map_err(|_| Error::Unverified)?;
        valid(&id).then_some(id).ok_or(Error::Unverified)
    }

    fn observe(&mut self, initial: bool, deadline: Instant) -> Result<String> {
        let deadline = deadline.min(Instant::now() + BUDGET);
        self.check()?;
        let read = |socket: &Location| -> Result<Option<String>> {
            Ok(direct(&socket.path, time_left(deadline)?))
        };
        let id = if self.admitted {
            read(self.socket.as_ref().ok_or(Error::Changed)?)?.ok_or(Error::Unverified)?
        } else {
            let id = self.cli(deadline)?;
            self.check()?;
            if initial
                && let Some(socket) = &self.socket
                && let Some(other) = read(socket)?
            {
                if id != other {
                    return Err(Error::Disagreement);
                }
                self.admitted = true;
            }
            id
        };
        self.check()?;
        time_left(deadline)?;
        Ok(fingerprint(
            &self.owner,
            b"hack.docker-daemon-id.v1\0",
            id.as_bytes(),
        ))
    }

    pub fn matches_id(&self, id: &str) -> bool {
        valid(id)
            && fingerprint(&self.owner, b"hack.docker-daemon-id.v1\0", id.as_bytes()) == self.daemon
    }

    pub fn binding(&self) -> serde_json::Value {
        serde_json::json!({"selection":self.selection,"daemon":self.daemon})
    }

    pub fn confirm(&mut self) -> Result<()> {
        self.confirm_until(Instant::now() + BUDGET)
    }

    pub fn confirm_until(&mut self, deadline: Instant) -> Result<()> {
        if self.observe(false, deadline)? != self.daemon {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

fn binary(client: &Client) -> Option<Location> {
    let cmd = Program::isolated(&client.helper(&[]))?;
    Location::read(Path::new(cmd.get_program()), false)
}
fn time_left(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Timeout)
}
