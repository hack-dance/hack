//! One invocation inside an isolated, diskless build VM. No control socket,
//! shared service mounts or host network. Only a successful build can publish
//! its metadata, after the worker has stopped. Never forward build output.
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SOCKET: &str = "unix:///run/buildkit.sock";
const EXPORT_LIMIT: u64 = 512 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::other("The isolated OCI build could not complete.")
}

fn command(name: &str) -> Command {
    let mut cmd = Command::new(format!("/bin/{name}"));
    cmd.env_clear()
        .env("PATH", "/bin:/sbin")
        .env("HOME", "/root")
        .env("TMPDIR", "/tmp")
        .env("GOMAXPROCS", "2")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// The host sends one target line, then one name and manifest digest per
/// verified context. Neither the Dockerfile nor a context can supply flags.
fn client(plan: &str) -> io::Result<Command> {
    let mut cmd = command("buildctl");
    cmd.args([
        "--addr",
        SOCKET,
        "build",
        "--frontend=dockerfile.v0",
        "--local",
        "context=/input/snapshot/context",
        "--local",
        "dockerfile=/input/dockerfile",
        "--opt",
        "platform=linux/arm64",
        "--opt",
        "force-network-mode=none",
        "--source-policy-file",
        "/input/policy.json",
        "--output",
        "type=oci,dest=/out/image.tar,compression=gzip,oci-mediatypes=true",
        "--metadata-file",
        "/run/image.json",
    ]);
    let mut lines = plan.lines();
    let target = lines
        .next()
        .and_then(|s| s.strip_prefix("target\t"))
        .ok_or_else(invalid)?;
    if !target.is_empty() {
        if target.len() > 128
            || !target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(invalid());
        }
        cmd.arg("--opt").arg(format!("target={target}"));
    }
    for (i, line) in lines.enumerate() {
        let (name, digest) = line.split_once('\t').ok_or_else(invalid)?;
        if i >= 32
            || name.is_empty()
            || name.len() > 512
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-/:@".contains(&b))
            || !digest.strip_prefix("sha256:").is_some_and(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        {
            return Err(invalid());
        }
        cmd.arg("--oci-layout")
            .arg(format!("b{i}=/input/b{i}"))
            .arg("--opt")
            .arg(format!("context:{name}=oci-layout://b{i}@{digest}"));
    }
    // SAFETY: setrlimit is called in the child before exec with a local value.
    unsafe {
        cmd.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: EXPORT_LIMIT,
                rlim_max: EXPORT_LIMIT,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    Ok(cmd)
}

fn read(path: &str, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(invalid());
    }
    Ok(bytes)
}

/// Both the host and the guest bound the solve. A lost host watchdog cannot
/// leave a permanent builder, even if the build or its daemon stops responding.
fn solve(server: &mut Child, cmd: &mut Command) -> io::Result<()> {
    let start = Instant::now();
    while !Path::new("/run/buildkit.sock").exists() {
        if server.try_wait()?.is_some() || start.elapsed() > Duration::from_secs(15) {
            return Err(invalid());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let mut child = cmd.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        if start.elapsed() >= Duration::from_secs(600) || server.try_wait()?.is_some() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(invalid());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn build() -> io::Result<()> {
    crate::mount_pid1_filesystems();
    // SAFETY: fixed NUL-terminated mount parameters. An unsupported tmpfs
    // must not spill the worker's snapshots into the host-backed root.
    let rc = unsafe {
        libc::mount(
            c"tmpfs".as_ptr(),
            c"/work".as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            c"size=1200m,mode=0700".as_ptr().cast(),
        )
    };
    if rc != 0 {
        return Err(invalid());
    }
    let plan = read("/input/plan", 24 * 1024)?;
    let mut cmd = client(std::str::from_utf8(&plan).map_err(|_| invalid())?)?;
    let mut server = command("buildkitd")
        .args([
            "--addr",
            SOCKET,
            "--root",
            "/work/buildkit",
            "--oci-worker=true",
            "--containerd-worker=false",
            "--oci-worker-snapshotter=overlayfs",
            // The VM has loopback only. Each RUN also gets an isolated network namespace.
            "--oci-worker-net=host",
            "--oci-worker-binary=/bin/buildkit-runc",
        ])
        .spawn()?;
    let result = solve(&mut server, &mut cmd);
    if server.try_wait()?.is_some() {
        return Err(invalid());
    }
    // SAFETY: the child is still ours and has not been reaped.
    unsafe {
        libc::kill(server.id() as i32, libc::SIGTERM);
    }
    let start = Instant::now();
    while server.try_wait()?.is_none() {
        if start.elapsed() >= Duration::from_secs(3) {
            server.kill()?;
            server.wait()?;
            return Err(invalid());
        }
        thread::sleep(Duration::from_millis(20));
    }
    result?;
    fs::File::open("/out/image.tar")?.sync_all()?;
    let bytes = read("/run/image.json", 64 * 1024)?;
    let mut receipt = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open("/out/complete.json")?;
    receipt.write_all(&bytes)?;
    receipt.sync_all()
}

pub(super) fn run() -> io::Result<()> {
    // The bundled firmware can run /init itself or supervise an in-memory
    // agent as a direct child of init.krun. Never mount on an ordinary host.
    if std::env::var_os("HACK_VM_OCI_WORKER").as_deref() != Some(std::ffi::OsStr::new("1"))
        || (std::process::id() != 1
            && !(unsafe { libc::getppid() } == 1
                && fs::read_link("/proc/1/exe")
                    .is_ok_and(|p| p == Path::new("/memfd:init.krun (deleted)"))
                && std::env::current_exe().is_ok_and(|p| p == Path::new("/memfd:agent (deleted)"))))
    {
        return Err(invalid());
    }
    let result = build().map_err(|_| invalid());
    crate::poweroff_if_pid1();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_pins_only_the_supplied_layout_and_never_accepts_flags() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let cmd = client(&format!("target\tfinal\noven/bun:1.4\t{digest}\n")).unwrap();
        let args = cmd
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect::<Vec<_>>();
        assert!(args.contains(&"target=final"));
        assert!(args.contains(&"b0=/input/b0"));
        assert!(args.contains(&format!("context:oven/bun:1.4=oci-layout://b0@{digest}").as_str()));
        assert!(args.contains(&"force-network-mode=none"));
        assert!(args.contains(&"/input/policy.json"));
        assert!(client("target\t\n").is_ok());
        for bad in [
            "",
            "target\tstage,other",
            "target\t\nx\tsha256:none",
            "target\t\n--allow=network.host",
            "target\t\nx\tbad\textra",
        ] {
            assert!(client(bad).is_err());
        }
        assert!(
            client(&format!(
                "target\t\n{}",
                format!("x\t{digest}\n").repeat(33)
            ))
            .is_err()
        );
    }
}
