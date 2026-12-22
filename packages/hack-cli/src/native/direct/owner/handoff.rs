//! Only a freshly spawned copy of this CLI can accept the private shutdown
//! environment. The run record, metadata frame and acknowledgements never
//! contain key material, service values or hook output.
use super::{ACK, Child, Client, RuntimeFile, Store, UnixStream, Write, frame, receive};
use crate::config::HookBatch;
use std::{path::PathBuf, time::Instant};
use zeroize::Zeroizing;

// A byte of a JSON string can occupy six bytes when escaped. The input
// budget is shared across the entire set of decrypted winners.
const LIMIT: usize = 8 * hack_config_compiler::MAX_INPUT_BYTES;

pub(super) struct Delivery<'a> {
    exe: PathBuf,
    pin: RuntimeFile,
    hooks: &'a crate::compose::NativeHooks,
}

fn image(pid: u32) -> Option<PathBuf> {
    crate::saved::process_image(pid.try_into().ok()?)?
        .canonicalize()
        .ok()
}

impl<'a> Delivery<'a> {
    pub(super) fn prepare(hooks: &'a crate::compose::NativeHooks) -> Option<Self> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        let pin = RuntimeFile::open(&exe)?;
        Some(Self { exe, pin, hooks })
    }
    pub(super) fn send(
        self,
        peer: &mut UnixStream,
        child: &mut Child,
        client: &Client<'_>,
        store: &Store,
        run: &super::Run,
    ) -> Option<()> {
        receive(peer, b'V', ACK)?;
        if child.try_wait().ok()?.is_some() || image(child.id())? != self.exe {
            return None;
        }
        self.pin.check(&self.exe)?;
        client.check(store)?;
        store.preparing(run)?;
        // Preparing the child can take seconds. Resolve the selected values
        // only after its request, and recheck authority before the first byte.
        let batch = self.hooks.shutdown_batch(client.signal)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&batch).ok()?);
        if bytes.len() > LIMIT {
            return None;
        }
        client.check(store)?;
        store.preparing(run)?;
        frame::write_by(peer, &bytes, LIMIT, Instant::now() + ACK).ok()
    }
}

pub(super) fn accept(peer: &mut UnixStream, parent: u32) -> Option<Option<HookBatch>> {
    if image(parent)? != std::env::current_exe().ok()?.canonicalize().ok()? {
        return None;
    }
    peer.write_all(b"V").ok()?;
    let bytes = Zeroizing::new(frame::read_by(peer, Instant::now() + ACK, LIMIT).ok()?);
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests;
