use std::{
    fs::File,
    io::{self, Write},
    os::fd::AsFd,
    sync::mpsc,
    thread,
    time::Duration,
};

/// A redirected or flow-controlled stderr must never strand the foreground
/// child in raw mode. At most one wait line, a restoration warning, evidence
/// and a refusal are possible. Only the duplicate descriptor can block.
pub struct Diagnostics {
    lines: mpsc::SyncSender<String>,
    done: mpsc::Receiver<()>,
}
impl Diagnostics {
    pub fn open() -> io::Result<Self> {
        let mut file = File::from(io::stderr().as_fd().try_clone_to_owned()?);
        let (lines, receive) = mpsc::sync_channel::<String>(4);
        let (finish, done) = mpsc::channel();
        thread::Builder::new()
            .name("exec-diagnostics".into())
            .spawn(move || {
                for line in receive {
                    if writeln!(file, "{line}").is_err() {
                        break;
                    }
                }
                let _ = finish.send(());
            })?;
        Ok(Self { lines, done })
    }

    pub fn line(&self, line: impl Into<String>) {
        let _ = self.lines.try_send(line.into());
    }

    pub fn flush(self) {
        drop(self.lines);
        let _ = self.done.recv_timeout(Duration::from_secs(1));
    }
}
