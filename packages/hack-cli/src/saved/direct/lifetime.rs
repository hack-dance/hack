//! Version-two finalization records are the cross-frontend acknowledgement
//! that shutdown has finished. Neither VM exit nor a missing PID is an ack.
use super::{Directory, Record, Run, Store, absent, hex};
use crate::{
    process::{interrupted_exit, uuid},
    saved::live_stop::valid_birth,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const LIMIT: usize = 4096;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Identity<'a> {
    home: &'a Path,
    project_root: &'a Path,
    project_dir: &'a Path,
    branch: Option<&'a str>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Token {
    scope: String,
    run: String,
    owner: String,
    namespace: String,
    plan_id: String,
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    birth: Option<String>,
    version: u8,
    attempt: String,
    #[serde(deserialize_with = "Option::deserialize")]
    https_port: Option<u16>,
}

#[derive(Serialize)]
struct Holder<'a> {
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    birth: Option<&'a str>,
}

#[cfg(target_os = "macos")]
fn birth() -> Option<String> {
    let mut ps = std::process::Command::new("/bin/ps");
    ps.env_clear().env("LC_ALL", "C").env("TZ", "UTC0").args([
        "-p",
        &std::process::id().to_string(),
        "-o",
        "lstart=",
    ]);
    let bytes =
        crate::process::Task::inspect(&mut ps, &AtomicUsize::new(0), Duration::from_secs(2))?;
    let text = std::str::from_utf8(&bytes)
        .ok()?
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    valid_birth(&text).then_some(text)
}

#[cfg(not(target_os = "macos"))]
fn birth() -> Option<String> {
    None
}

struct Location {
    parents: Vec<Directory>,
    root: Directory,
    scope: String,
}

impl Location {
    fn open(store: &Store, run: &Run, create: bool) -> Option<Self> {
        if store.run() != Some(run) {
            return None;
        }
        store.check()?;
        let scope = &store.scope;
        let identity = Identity {
            home: &scope.native_home,
            project_root: &scope.project_root,
            project_dir: &scope.project_dir,
            branch: scope.branch.as_deref(),
        };
        let hash = format!(
            "{:x}",
            hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(&identity).ok()?))
        );
        let mut dir = Directory::hold(&scope.native_home, true)?;
        let mut parents = Vec::new();
        for part in [".hack-local", "frontend-finalization", &hash, &run.run] {
            let child = if create {
                dir.private_child(part)?
            } else {
                Directory::hold(&dir.path().join(part), true)?
            };
            parents.push(dir);
            dir = child;
        }
        let location = Self {
            parents,
            root: dir,
            scope: hash,
        };
        location.check()?;
        store.check()?;
        Some(location)
    }
    fn check(&self) -> Option<()> {
        for parent in &self.parents {
            parent.check()?;
        }
        self.root.check()
    }
    fn locked<T>(&self, token: &Token, write: impl FnOnce() -> Option<T>) -> Option<T> {
        self.check()?;
        let lock = self.root.claim_child("operation.lock")??;
        let holder = Holder {
            pid: std::process::id(),
            birth: token.birth.as_deref(),
        };
        let named = lock.publish_json("holder.json", &holder, 1024);
        let result = (|| {
            self.check()?;
            named.as_ref()?.unchanged()?;
            write()
        })();
        if let Some(named) = named {
            named.retire(&lock)?;
        }
        self.root.retire_child(&lock)?;
        self.check()?;
        result
    }
    fn active(&self) -> Option<(Record, Token)> {
        let file = Record::read(&self.root.path().join("active.json"), LIMIT)?;
        let token = serde_json::from_slice::<Token>(file.contents()).ok()?;
        file.unchanged()?;
        Some((file, token))
    }
    fn vacant(&self) -> bool {
        ["completed.json", "recovered.json"]
            .iter()
            .all(|name| absent(&self.root.path().join(name)))
    }
}

pub(crate) struct Lifetime {
    location: Location,
    token: Token,
    active: Record,
}

impl Lifetime {
    pub fn pid(&self) -> u32 {
        self.token.pid
    }
    pub fn begin(store: &Store, run: &Run) -> Option<Self> {
        let location = Location::open(store, run, true)?;
        let token = Token {
            scope: location.scope.clone(),
            run: run.run.clone(),
            owner: run.owner.clone(),
            namespace: run.namespace.clone(),
            plan_id: run.plan_id.clone(),
            pid: std::process::id(),
            birth: birth(),
            version: 2,
            attempt: uuid().ok()?.replace('-', ""),
            https_port: None,
        };
        let active = location.locked(&token, || {
            store.check()?;
            if !location.vacant() {
                return None;
            }
            location.root.publish_json("active.json", &token, LIMIT)
        })?;
        Some(Self {
            location,
            token,
            active,
        })
    }

    pub fn capture(store: &Store, run: &Run) -> Option<Self> {
        let location = Location::open(store, run, false)?;
        let (active, token) = location.active()?;
        if token.version != 2
            || token.scope != location.scope
            || !hex(&token.attempt, 32)
            || token.run != run.run
            || token.owner != run.owner
            || token.namespace != run.namespace
            || token.plan_id != run.plan_id
            || token.pid == 0
            || token.pid > i32::MAX as u32
            || token.https_port == Some(0)
            || token.birth.as_ref().is_some_and(|b| !valid_birth(b))
        {
            return None;
        }
        location.check()?;
        Some(Self {
            location,
            token,
            active,
        })
    }

    pub fn check(&self) -> Option<()> {
        self.location.check()?;
        self.active.unchanged()
    }

    pub fn complete(self) -> Option<()> {
        if self.token.pid != std::process::id() {
            return None;
        }
        self.location.locked(&self.token, || {
            self.check()?;
            if !self.location.vacant() {
                return None;
            }
            self.location
                .root
                .publish_json("completed.json", &self.token, LIMIT)?;
            Some(())
        })
    }

    pub(crate) fn acknowledged(&self) -> Option<bool> {
        self.check()?;
        for name in ["completed.json", "recovered.json"] {
            let path = self.location.root.path().join(name);
            if absent(&path) {
                continue;
            }
            let file = Record::read(&path, LIMIT)?;
            let data: Token = serde_json::from_slice(file.contents()).ok()?;
            if data == self.token {
                file.unchanged()?;
                self.check()?;
                return Some(true);
            }
        }
        Some(false)
    }
    pub fn wait(&self, signal: &AtomicUsize) -> Option<()> {
        let deadline = Instant::now() + Duration::from_secs(150);
        let mut delay = 5;
        while !self.acknowledged()? {
            if Instant::now() >= deadline || interrupted_exit(signal).is_some() {
                return None;
            }
            // Signal 0 checks existence only. Never signal a PID from disk.
            if unsafe { libc::kill(self.token.pid as i32, 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return self.acknowledged()?.then_some(());
            }
            std::thread::sleep(Duration::from_millis(delay));
            delay = (delay * 2).min(100);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::{
        Phase,
        tests::{fixture, sample},
    };
    use std::fs;

    fn begin(store: &mut Store) -> (Run, Lifetime) {
        let mut run = sample(store);
        store.save(run.clone()).unwrap();
        run.direct.phase = Phase::Idle;
        store.save(run.clone()).unwrap();
        run.run = "4".repeat(32);
        run.direct.phase = Phase::Starting;
        store.save(run.clone()).unwrap();
        let life = Lifetime::begin(store, &run).unwrap();
        (run, life)
    }

    #[test]
    fn only_the_same_attempt_can_acknowledge_completion() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let (run, life) = begin(&mut store);
        assert!(Lifetime::begin(&store, &run).is_none());
        let waiter = Lifetime::capture(&store, &run).unwrap();
        assert_eq!(waiter.acknowledged(), Some(false));
        let mut different = Lifetime::capture(&store, &run).unwrap().token;
        different.attempt = "6".repeat(32);
        let stale = life
            .location
            .root
            .publish_json("recovered.json", &different, LIMIT)
            .unwrap();
        assert_eq!(waiter.acknowledged(), Some(false));
        assert!(waiter.wait(&AtomicUsize::new(2)).is_none());
        stale.retire(&life.location.root).unwrap();
        life.complete().unwrap();
        waiter.wait(&AtomicUsize::new(0)).unwrap();
        assert!(Lifetime::begin(&store, &run).is_none());
    }

    #[test]
    fn lost_directory_authority_never_completes_a_replacement() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let (run, life) = begin(&mut store);
        let path = life.location.root.path().to_owned();
        fs::rename(&path, path.with_extension("old")).unwrap();
        let replacement = Lifetime::begin(&store, &run).unwrap();
        assert!(life.complete().is_none());
        assert_eq!(replacement.acknowledged(), Some(false));
    }

    #[test]
    #[ignore = "needs the Direct VMM TypeScript reference checkout and its pinned Bun"]
    fn typescript_observes_rust_shutdown() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, Some("other"), true).unwrap();
        let (run, life) = begin(&mut store);
        life.complete().unwrap();
        let reference = std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap();
        let status=std::process::Command::new("bun").current_dir(reference)
            .env_clear().env("PATH",std::env::var_os("PATH").unwrap()).env("HOME",&h)
            .env("HACK_TEST_SCOPE",serde_json::to_string(&store.scope).unwrap())
            .env("HACK_TEST_RUN",serde_json::to_string(&run).unwrap())
            .args(["-e",r#"
                import {captureNativeProjectFinalization, waitNativeProjectFinalization} from "./src/backends/native-project-finalization.ts";
                const scope=JSON.parse(process.env.HACK_TEST_SCOPE),run=JSON.parse(process.env.HACK_TEST_RUN);
                const token=await captureNativeProjectFinalization({scope,run});
                await waitNativeProjectFinalization({scope,run,token,timeoutMs:500});
            "#]).status().unwrap();
        assert!(status.success());
    }
}
