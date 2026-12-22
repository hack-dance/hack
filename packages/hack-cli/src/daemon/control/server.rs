//! Local same-user daemon. Keep status and shutdown independent of engine
//! responsiveness. Inventory and login work run outside the accept loop.
mod cache;
mod endpoint;
mod events;
pub(super) mod login;
mod protocol;
use super::{CHANGED, Checked, Paths};
use crate::process::unix;
use cache::{Job, Metrics};
use endpoint::Endpoint;
use protocol::Request;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct Server {
    sender: mpsc::SyncSender<Job>,
    metrics: Mutex<Metrics>,
    signal: Arc<AtomicUsize>,
}

impl Server {
    fn dispatch(&self, req: Request) -> Option<Value> {
        match req {
            Request::Status => Some(self.metrics.lock().ok()?.status()),
            Request::Metrics => Some(self.metrics.lock().ok()?.metrics()),
            request => {
                let (result, rx) = mpsc::sync_channel(1);
                self.sender.try_send(Job { request, result }).ok()?;
                let until = Instant::now() + Duration::from_secs(60);
                while self.signal.load(Ordering::Relaxed) == 0 && Instant::now() < until {
                    match rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(doc) => return doc,
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                None
            }
        }
    }

    fn serve(&self, mut stream: UnixStream) -> io::Result<()> {
        if !unix::own_peer(&stream) {
            return Ok(());
        }
        stream.set_nonblocking(false)?;
        let request = protocol::read(&mut stream);
        let listing = matches!(request, Ok(Request::Projects(..)));
        let (code, body) = match request {
            Ok(req) => match self.dispatch(req) {
                Some(data) => (200, data),
                None => (503, json!({"error":"inventory_unavailable"})),
            },
            Err((code, why)) => (code, json!({"error":why})),
        };
        let began = Instant::now();
        let data = serde_json::to_vec(&body)?;
        if listing && let Ok(mut metrics) = self.metrics.lock() {
            metrics.sent(began.elapsed(), data.len());
        }
        let reason = match code {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            _ => "Service Unavailable",
        };
        let until = Instant::now() + Duration::from_millis(750);
        stream.set_write_timeout(Some(Duration::from_millis(750)))?;
        write!(
            stream,
            "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        )?;
        let mut bytes = data.as_slice();
        while !bytes.is_empty() {
            let remain = until
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            stream.set_write_timeout(Some(remain))?;
            let n = stream.write(bytes)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }
}

pub(super) fn foreground(paths: &Paths, signal: &Arc<AtomicUsize>) -> Checked<String> {
    let mut endpoint = Endpoint::bind(paths)?;
    let (sender, rx) = mpsc::sync_channel(32);
    let server = Arc::new(Server {
        sender,
        metrics: Mutex::new(Metrics::new()),
        signal: signal.clone(),
    });
    let worker = server.clone();
    let sampler = thread::Builder::new()
        .name("inventory".into())
        .spawn(move || cache::run(rx, &worker.metrics, &worker.signal))
        .map_err(|_| CHANGED)?;
    endpoint.event("started");
    let mut replay = login::Pass::start(paths, &server, &mut endpoint);
    let mut clients: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut changed = false;
    while signal.load(Ordering::Relaxed) == 0 {
        clients.retain(|thread| !thread.is_finished());
        if endpoint.check().is_err() || sampler.is_finished() {
            changed = true;
            break;
        }
        replay.poll(paths, &server, &mut endpoint);
        match endpoint.listener.accept() {
            Ok((stream, _)) if clients.len() < 32 => {
                let peer = server.clone();
                if let Ok(thread) = thread::Builder::new()
                    .name("request".into())
                    .spawn(move || {
                        let _ = peer.serve(stream);
                    })
                {
                    clients.push(thread);
                }
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15))
            }
            Err(_) => {
                changed = true;
                break;
            }
        }
    }
    if changed {
        signal.store(libc::SIGTERM as usize, Ordering::Relaxed);
    }
    replay.stop();
    for client in clients {
        let _ = client.join();
    }
    let failed = sampler.join().is_err();
    endpoint.event("stopped");
    if changed || failed {
        Err(CHANGED)
    } else {
        Ok(String::new())
    }
}
