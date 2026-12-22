//! Docker retains only a short events history. Consume the live stream
//! concurrently with the archive and bracket its coverage with two start
//! events whose full container IDs belong to this operation.
use super::{helpers::Session, *};
use crate::process::{Kind, Task};
use std::{
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread,
    time::Instant,
};

#[derive(Default)]
pub(super) struct Events {
    pub starts: Vec<String>,
    pub mounts: Vec<(String, String)>,
    pub changes: Vec<(String, bool)>,
    creates: BTreeMap<String, String>,
    invalid: bool,
    ended: bool,
    size: usize,
}
impl Events {
    fn read(&mut self, line: &[u8], nonce: &str) -> Option<()> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Some(());
        }
        self.size = self.size.checked_add(line.len())?;
        if self.size > 64 * 1024 * 1024 {
            return None;
        }
        let event = serde_json::from_slice::<Value>(line).ok()?;
        let actor = &event["Actor"];
        let id = actor["ID"].as_str()?;
        let attrs = actor["Attributes"].as_object()?;
        match (event["Type"].as_str()?, event["Action"].as_str()?) {
            ("container", "start") if hex(id, 64) => self.starts.push(id.into()),
            ("container", "start") => return None,
            ("container", "create")
                if attrs.get(cleanup::LABEL).and_then(Value::as_str) == Some(nonce)
                    && hex(id, 64) =>
            {
                self.creates
                    .insert(attrs.get("name")?.as_str()?.into(), id.into());
            }
            ("volume", "mount") => {
                let container = attrs.get("container")?.as_str()?;
                if !hex(container, 64) {
                    return None;
                }
                self.mounts.push((id.into(), container[..12].into()));
            }
            ("volume", "create") => self.changes.push((id.into(), true)),
            ("volume", "destroy") => self.changes.push((id.into(), false)),
            _ => {}
        }
        Some(())
    }
}

pub(super) struct Watch {
    state: Arc<Mutex<Events>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}
impl Watch {
    pub fn open(client: &EngineClient, nonce: String) -> Answer<Self> {
        let mut command = client.docker().transport().ok_or_else(Failure::changed)?;
        command.args(&protocol().events);
        let state = Arc::new(Mutex::new(Events::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let events = state.clone();
        let shutdown = stop.clone();
        let handle = thread::Builder::new()
            .spawn(move || {
                let mut run = || -> io::Result<()> {
                    let mut task = Task::start(&mut command, Kind::Follow)?;
                    let mut pending = Vec::new();
                    while !shutdown.load(Ordering::Acquire) {
                        let rc = task.poll_stream(|err, chunk| {
                            if err {
                                return Ok(());
                            }
                            let bytes = chunk.ok_or(io::ErrorKind::UnexpectedEof)?;
                            for part in bytes.split_inclusive(|c| *c == b'\n') {
                                pending.extend_from_slice(part);
                                if pending.len() > 1024 * 1024 {
                                    return Err(io::ErrorKind::InvalidData.into());
                                }
                                if part.ends_with(b"\n") {
                                    let mut events =
                                        events.lock().map_err(|_| io::ErrorKind::InvalidData)?;
                                    if events.read(&pending, &nonce).is_none() {
                                        events.invalid = true;
                                    }
                                    pending.clear();
                                }
                            }
                            Ok(())
                        })?;
                        if rc.is_some() {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                    }
                    Ok(())
                };
                if run().is_err()
                    && let Ok(mut e) = events.lock()
                {
                    e.ended = true;
                }
            })
            .map_err(|_| Failure::changed())?;
        Ok(Self {
            state,
            stop,
            handle: Some(handle),
        })
    }
    pub fn landed(&self, name: &str) -> Option<String> {
        self.state.lock().ok()?.creates.get(name).cloned()
    }
    fn close(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
            && let Ok(mut e) = self.state.lock()
        {
            e.ended = true;
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.close();
    }
}
impl Session<'_> {
    pub fn lost(&self, why: &str) -> Failure {
        Failure::new(
            "E_DOCKER_UNAVAILABLE",
            format!(
                "Hack lost its watch on Docker's volume events ({why}), so it cannot prove that nothing else used the volumes during the {}; {}. Check `docker info`, then retry.",
                self.purpose,
                self.incomplete()
            ),
        )
    }
    pub fn marker(&mut self, stage: &str) -> Answer<()> {
        let label = format!("{stage} marker");
        let suffix = format!("-{stage}");
        let args = ["--entrypoint", "true", &protocol().image];
        self.tracked(&suffix, &args, |session, id| {
            let result = session.client.call(&["start", id])?;
            result.require(
                &label,
                "start",
                session.client.timeout,
                "nothing was changed.",
            )?;
            let start = Instant::now();
            loop {
                {
                    let state = session.watch.state.lock().map_err(|_| Failure::changed())?;
                    if state.ended {
                        return Err(session.lost("the event stream ended"));
                    }
                    if state.starts.iter().any(|value| value == id) {
                        return Ok(());
                    }
                }
                if start.elapsed() >= Duration::from_secs(30) {
                    return Err(
                        session.lost(&format!("the {stage} marker's start event did not arrive"))
                    );
                }
                if session.client.scope.signal.load(Ordering::Acquire) != 0 {
                    return Err(Failure::changed());
                }
                thread::sleep(Duration::from_millis(10));
            }
        })
    }
    pub fn events(&mut self) -> Answer<Events> {
        self.marker("end")?;
        self.watch.close();
        let events = std::mem::take(&mut *self.watch.state.lock().map_err(|_| Failure::changed())?);
        if events.ended {
            return Err(self.lost("the event stream ended"));
        }
        if events.invalid {
            return Err(self.lost("an event line was unreadable"));
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nonce_and_actor_are_both_required_to_recover_a_create() {
        let mut events = Events::default();
        let actor = "a".repeat(64);
        let mut event = json!({"Type":"container","Action":"create","Actor":{"ID":actor,"Attributes":{"name":"marker","io.hack.data-backup.nonce":"other"}}});
        assert!(
            events
                .read(event.to_string().as_bytes(), "current")
                .is_some()
        );
        assert!(events.creates.is_empty());
        event["Actor"]["Attributes"][cleanup::LABEL] = json!("current");
        assert!(
            events
                .read(event.to_string().as_bytes(), "current")
                .is_some()
        );
        assert_eq!(events.creates.get("marker"), Some(&actor));
        event["Actor"]["ID"] = json!("invalid");
        event["Action"] = json!("start");
        assert!(
            events
                .read(event.to_string().as_bytes(), "current")
                .is_none()
        );
        assert!(events.starts.is_empty());
    }
    #[test]
    fn same_second_replacements_and_mounts_are_distinct() {
        let mut events = Events::default();
        for action in ["create", "destroy", "create", "mount"] {
            let line = json!({"Type":"volume","Action":action,"Actor":{"ID":"data","Attributes":{"container":"b".repeat(64)}}});
            assert!(events.read(line.to_string().as_bytes(), "").is_some());
        }
        assert_eq!(
            events.changes,
            [
                ("data".into(), true),
                ("data".into(), false),
                ("data".into(), true)
            ]
        );
        assert_eq!(events.mounts, [("data".into(), "b".repeat(12))]);
    }
}
