//! A stopped volume reference prevents deletion. A second container
//! binds the verified directory exactly once. All operations use that
//! container's ID, including the two digests around a streaming copy.
use super::{archive::Tree, engine::Reply, helpers::Session, volumes::Identity, *};
use crate::process::{Kind, Task};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Seek, Write},
    process::Stdio,
    time::Instant,
};

pub(super) struct Held<'a> {
    session: &'a Session<'a>,
    pub key: &'a str,
    pub identity: &'a Identity,
    id: &'a str,
}
fn matches(text: &str, path: &str, readonly: bool) -> bool {
    let Ok(mounts) = serde_json::from_str::<Vec<Value>>(text) else {
        return false;
    };
    let [mount] = mounts.as_slice() else {
        return false;
    };
    mount["Type"] == "bind"
        && mount["Destination"] == "/v"
        && mount["Source"] == path
        && mount["RW"] == (!readonly)
}
impl Session<'_> {
    pub fn reference(&mut self, name: &str, missing: impl FnOnce() -> Failure) -> Answer<()> {
        let mount = format!(
            "type=volume,src={name},dst=/v,volume-nocopy,volume-driver=local,volume-opt=type=none"
        );
        match self.create(
            "-ref",
            &["--mount", &mount, "--entrypoint", "true", &protocol().image],
        ) {
            Ok(_) => Ok(()),
            Err(e) if e.code == "E_VOLUME_MISSING" => Err(missing()),
            Err(e) => Err(e),
        }
    }
    pub fn hold<T>(
        &mut self,
        key: &str,
        v: &Identity,
        readonly: bool,
        changed: impl Fn() -> Failure,
        work: impl FnOnce(Held) -> Answer<T>,
    ) -> Answer<T> {
        if !v.plain()
            || !v.mountpoint.starts_with('/')
            || !v
                .mountpoint
                .split('/')
                .skip(1)
                .all(|s| !matches!(s, "" | "." | ".."))
            || v.mountpoint.contains([',', '"', '\n', '\r', '\0'])
        {
            return Err(changed());
        }
        let mount = format!(
            "type=bind,src={},dst=/v{}",
            v.mountpoint,
            if readonly { ",readonly" } else { "" }
        );
        let args = [
            "--tmpfs",
            "/tmp",
            "--env",
            "BUN_RUNTIME_TRANSPILER_CACHE_PATH=0",
            "--mount",
            &mount,
            "--entrypoint",
            "sleep",
            &protocol().image,
            "infinity",
        ];
        let result = self.tracked("", &args, |session, id| {
            let reply = session.client.call(&["start", id])?;
            if reply.code != 0 {
                let message = reply.err.to_ascii_lowercase();
                if message.contains("bind source path does not exist")
                    || message.contains("no such file or directory")
                {
                    return Err(changed());
                }
                return Err(reply.read_error("docker start"));
            }
            let now = session.client.inspect(&v.name)?;
            let mounts = session.client.call(&[
                "container",
                "inspect",
                "--format",
                "{{json .Mounts}}",
                id,
            ])?;
            if !now.is_some_and(|value| v.same(&value))
                || mounts.code != 0
                || !matches(&mounts.out, &v.mountpoint, readonly)
            {
                return Err(changed());
            }
            session.current()?;
            work(Held {
                session,
                key,
                identity: v,
                id,
            })
        });
        match result {
            Err(e) if e.code == "E_VOLUME_MISSING" => Err(changed()),
            other => other,
        }
    }
    pub fn stream_input(&self, args: &[&str], input: File) -> Answer<Reply> {
        self.current()?;
        let mut command = self
            .client
            .docker()
            .transport()
            .ok_or_else(Failure::changed)?;
        let task = Task::with_input(command.args(args), Kind::Capture, Stdio::from(input));
        EngineClient::reply(task.and_then(|t| t.wait_capture(self.client.scope.signal, self.step)))
    }
}
impl Held<'_> {
    pub fn current(&self) -> Answer<()> {
        self.session.current()
    }
    pub fn unchanged(&self, when: &str, note: &str) -> Answer<()> {
        self.identity
            .check(self.session.client, self.key, when, note)
    }
    pub fn exec(&self, args: &[&str], action: &str, note: &str) -> Answer<String> {
        self.current()?;
        let mut words = vec!["exec", self.id];
        words.extend_from_slice(args);
        let wait = self.session.step;
        self.session
            .client
            .step(&words, wait)?
            .require(self.key, action, wait, note)
    }
    pub fn input(&self, args: &[&str], input: File) -> Answer<Reply> {
        let mut words = vec!["exec", "--interactive", self.id];
        words.extend_from_slice(args);
        self.session.stream_input(&words, input)
    }
    pub fn digest(&self, note: &str) -> Answer<Tree> {
        let text = self.exec(&["bun", "-e", &protocol().tree], "digest", note)?;
        Tree::read(&text, self.key, note)
    }
    pub fn tar(&self, file: &mut File, note: &str) -> Answer<(u64, String)> {
        self.current()?;
        let client = self.session.client;
        let mut docker = client.docker().transport().ok_or_else(Failure::changed)?;
        docker.args([
            "exec",
            self.id,
            "tar",
            "--numeric-owner",
            "-cpf",
            "-",
            "-C",
            "/v",
            ".",
        ]);
        let mut task = Task::start(&mut docker, Kind::Follow).map_err(|_| Failure::changed())?;
        let mut digest = Sha256::new();
        let mut size = 0;
        let mut errors = Vec::new();
        let now = Instant::now();
        let code = loop {
            if client.scope.signal.load(Ordering::Acquire) != 0 {
                return Err(Failure::changed());
            }
            if now.elapsed() > self.session.step {
                break 124;
            }
            let status=task.poll_stream(|err,chunk|{
                if let Some(bytes)=chunk{
                    if err{errors.extend_from_slice(&bytes[..bytes.len().min(16384usize.saturating_sub(errors.len()))]);}
                    else{file.write_all(bytes)?;digest.update(bytes);size+=bytes.len() as u64;}
                }
                Ok(())
            }).map_err(|_|Failure::new("E_UNEXPECTED","Could not write the backup archive. Check free space and permissions. The backup was not published."))?;
            if let Some(rc) = status {
                break rc.code().unwrap_or(1);
            }
        };
        drop(task);
        Reply {
            code,
            out: String::new(),
            err: String::from_utf8_lossy(&errors).into_owned(),
        }
        .require(self.key, "copy", self.session.step, note)?;
        file.sync_all()
            .and_then(|_| file.rewind())
            .map_err(|_| Failure::changed())?;
        Ok((
            size,
            format!("{:x}", hack_runtime_core::Hex(digest.finalize())),
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bind_identity_requires_the_exact_path_mode_and_one_mount() {
        let m = json!({"Source":"/data","Destination":"/v","Type":"bind","RW":false});
        let one = json!([m]).to_string();
        assert!(matches(&one, "/data", true));
        assert!(!matches(&one, "/data", false));
        assert!(!matches(&one, "/data/x", true));
        assert!(!matches(&json!([m, m]).to_string(), "/data", true));
    }
}
