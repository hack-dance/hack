use std::{
    fs::File,
    io::{self, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn termios(tty: &File) -> libc::termios {
    // SAFETY: a valid tty and writable output for tcgetattr.
    unsafe {
        let mut attributes = MaybeUninit::uninit();
        assert_eq!(
            libc::tcgetattr(tty.as_raw_fd(), attributes.as_mut_ptr()),
            0,
            "tcgetattr: {}",
            io::Error::last_os_error()
        );
        attributes.assume_init()
    }
}
pub struct Pty {
    pub child: Child,
    pub shutdown_grace: Duration,
    master: File,
    _slave: File,
    before: libc::termios,
    pub bytes: Vec<u8>,
}
impl Pty {
    pub fn spawn(cmd: &mut Command) -> Self {
        Self::spawn_with_stderr(cmd, None)
    }
    pub fn spawn_with_stderr(cmd: &mut Command, stderr: Option<Stdio>) -> Self {
        Self::session(cmd, stderr, true)
    }
    pub fn session(cmd: &mut Command, stderr: Option<Stdio>, controlling: bool) -> Self {
        let mut size = libc::winsize {
            ws_row: 26,
            ws_col: 102,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut m, mut s) = (-1, -1);
        // SAFETY: valid writable descriptor pointers and size. Each new fd
        // goes to a single File. Only stdin/out/err are inherited at exec.
        let (master, slave) = unsafe {
            assert_eq!(
                libc::openpty(
                    &mut m,
                    &mut s,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size
                ),
                0
            );
            for raw in [m, s] {
                assert_eq!(libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            assert_eq!(libc::fcntl(m, libc::F_SETFL, libc::O_NONBLOCK), 0);
            (File::from_raw_fd(m), File::from_raw_fd(s))
        };
        // Darwin revokes the controlling slave when its session leader exits.
        // The master retains the terminal settings, including any leaked raw
        // mode. Check the same live endpoint before and after the child.
        let before = termios(&master);
        cmd.stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(stderr.unwrap_or_else(|| Stdio::from(slave.try_clone().unwrap())));
        // SAFETY: only async-signal-safe syscalls before exec. STDIN is the
        // privately owned slave descriptor installed by Command.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 || controlling && libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Self {
            child: cmd.spawn().unwrap(),
            shutdown_grace: Duration::from_secs(3),
            master,
            _slave: slave,
            before,
            bytes: vec![],
        }
    }
    fn read(&mut self) {
        let mut buf = [0; 8192];
        loop {
            match self.master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.bytes.extend_from_slice(&buf[..n]);
                    assert!(self.bytes.len() < 2 * 1024 * 1024);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("pty read: {e}"),
            }
        }
    }
    pub fn sent(&self, s: &str) -> bool {
        self.bytes.windows(s.len()).any(|v| v == s.as_bytes())
    }
    #[track_caller]
    pub fn until(&mut self, test: impl Fn(&Self) -> bool) {
        self.until_within(Duration::from_secs(10), "terminal condition", test);
    }
    #[track_caller]
    pub fn until_within(&mut self, timeout: Duration, context: &str, test: impl Fn(&Self) -> bool) {
        let end = Instant::now() + timeout;
        loop {
            self.read();
            if test(self) {
                return;
            }
            let exit = self.child.try_wait().unwrap();
            assert!(
                exit.is_none() && Instant::now() < end,
                "unexpected PTY state waiting for {context}: {exit:?}, {} bytes",
                self.bytes.len()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn send(&mut self, data: &[u8]) {
        self.master.write_all(data).unwrap();
    }
    pub fn expect_exit(&mut self, code: i32) {
        let end = Instant::now() + Duration::from_secs(12);
        loop {
            self.read();
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(
                    status.code(),
                    Some(code),
                    "PTY output: {}",
                    String::from_utf8_lossy(&self.bytes)
                );
                break;
            }
            assert!(Instant::now() < end, "foreground child hung on exit");
            thread::sleep(Duration::from_millis(10));
        }
        self.read();
        let after = termios(&self.master);
        assert_eq!(self.before.c_lflag, after.c_lflag);
        assert_eq!(self.before.c_iflag, after.c_iflag);
        assert_eq!(self.before.c_oflag, after.c_oflag);
        assert_eq!(self.before.c_cc, after.c_cc);
    }
}
impl Pty {
    /// Darwin holds an exiting session leader, even after SIGKILL, until its
    /// terminal output is read. Discard output while waiting, with a deadline.
    fn reaped_within(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut discard = [0; 8192];
        loop {
            while matches!(self.master.read(&mut discard), Ok(n) if n > 0) {
                if Instant::now() >= deadline {
                    break;
                }
            }
            if !matches!(self.child.try_wait(), Ok(None)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Pty {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // SAFETY: only this harness's unreaped, foreground child.
            unsafe {
                libc::kill(self.child.id() as i32, libc::SIGTERM);
            }
            if !self.reaped_within(self.shutdown_grace) {
                let _ = self.child.kill();
                self.reaped_within(Duration::from_secs(5));
            }
        }
    }
}
