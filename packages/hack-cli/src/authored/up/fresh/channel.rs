//! The launcher alone prepares the private runtime document. Its child
//! inherits the read end on its unused stdout slot and moves it to a
//! close-on-exec handle before running helpers. Only the selected runtime
//! inherits that handle on stdin. The control socket never carries values.
use super::*;
use std::{
    fs::File,
    net::Shutdown,
    os::fd::{AsRawFd, BorrowedFd},
};

pub(super) fn pair() -> io::Result<(UnixStream, Stdio)> {
    let (writer, reader) = UnixStream::pair()?;
    writer.shutdown(Shutdown::Read)?;
    reader.shutdown(Shutdown::Write)?;
    Ok((writer, Stdio::from(OwnedFd::from(reader))))
}

pub(super) fn take(slot: BorrowedFd<'_>) -> Option<UnixStream> {
    let stream = UnixStream::from(slot.try_clone_to_owned().ok()?);
    if !stream.local_addr().ok()?.is_unnamed() || !stream.peer_addr().ok()?.is_unnamed() {
        return None;
    }
    let sink = File::options().write(true).open("/dev/null").ok()?;
    // SAFETY: the isolated owner calls this once at entry, while the
    // inherited descriptor and sink are held. dup2 replaces the slot
    // atomically, so no later helper inherits the read end on stdout.
    (unsafe { libc::dup2(sink.as_raw_fd(), slot.as_raw_fd()) } == slot.as_raw_fd())
        .then_some(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_runtime_core::provider::managed_environment::{StartupInput, receive_native};
    use std::{collections::BTreeMap, io::Read, os::fd::AsFd, thread};
    #[test]
    fn launcher_socket_survives_a_real_intermediate_exec_without_a_file() {
        let (mut writer, slot) = pair().unwrap();
        let child = Command::new("/bin/sh")
            .args(["-c", "exec /bin/cat <&1 >&2"])
            .stdin(Stdio::null())
            .stdout(slot)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writer.write_all(b"private fixture").unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stderr, b"private fixture");
    }
    #[test]
    fn receiver_is_anonymous_and_the_inherited_slot_is_removed_before_use() {
        let (mut writer, child) = UnixStream::pair().unwrap();
        let mut reader = take(child.as_fd()).unwrap();
        // SAFETY: fcntl only queries a live descriptor.
        assert_ne!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert!(child.peer_addr().is_err());
        assert!(take(child.as_fd()).is_none());
        writer.write_all(b"opaque").unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
        let mut bytes = vec![];
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"opaque");
    }
    #[test]
    fn only_the_runtime_reads_the_launchers_bounded_document_and_eof() {
        let review = "a".repeat(64);
        let run = "b".repeat(32);
        let values = BTreeMap::from([(
            "web".into(),
            BTreeMap::from([("ITEM".into(), "v".repeat(12000))]),
        )]);
        let input = StartupInput::prepare(
            &review,
            &run,
            Instant::now() + Duration::from_secs(30),
            values,
        )
        .unwrap()
        .unwrap();
        let (writer, slot) = UnixStream::pair().unwrap();
        let mut control = UnixStream::pair().unwrap();
        let recipient = take(slot.as_fd()).unwrap();
        let handle = thread::spawn(move || {
            let signal = AtomicUsize::new(0);
            receive(
                &control.0,
                b'D',
                Instant::now() + Duration::from_secs(2),
                &signal,
            )
            .unwrap();
            input.send(writer, &signal).unwrap();
            control.0.shutdown(std::net::Shutdown::Write).unwrap();
        });
        control.1.write_all(b"D").unwrap();
        let got = receive_native(recipient.into(), &review, &run).unwrap();
        handle.join().unwrap();
        assert_eq!(got.values()["web"]["ITEM"].len(), 12000);
        assert!(!waiting(&control.1));
    }
}
