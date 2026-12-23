//! Root commands use the same frozen argv in the plan and at execution.
//! The operator retains the foreground terminal for sudo authentication.
use super::*;
use std::io::Write;

fn fixed() -> Vec<String> {
    ASSETS["rootCommand"]
        .as_array()
        .expect("fixed root environment")
        .iter()
        .map(|v| v.as_str().expect("argument").to_owned())
        .collect()
}
pub(super) fn vetted(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C");
    for name in ["HOME", "USER", "LOGNAME", "TERM"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd
}
impl Operation {
    pub(super) fn privileged(&self, prefix: &str) -> Vec<String> {
        let mut args = vec![prefix.to_owned()];
        args.extend(fixed());
        args.extend_from_slice(&self.argv);
        args
    }
    pub(super) fn manual_command(&self, prefix: &str, path: &str) -> String {
        let mut args = fixed();
        if self.input.is_some() {
            args.extend(["/bin/sh", "-c", r#"exec "$@" < "$0""#, path].map(str::to_owned));
            args.extend(fixed());
        }
        args.extend(self.privileged(prefix));
        format!(
            "( unset LD_PRELOAD LD_LIBRARY_PATH LD_AUDIT LD_DEBUG LD_DEBUG_OUTPUT LD_PROFILE LD_ORIGIN_PATH LD_HWCAP_MASK GLIBC_TUNABLES GCONV_PATH LOCPATH NLSPATH BASH_ENV ENV || exit; {} )",
            shell(&args)
        )
    }
    /// Call only for a just-confirmed plan. Reject changes to the sudo path.
    pub(super) fn apply(&self, prefix: &str, signal: &AtomicUsize) -> io::Result<u8> {
        let watch = Inherited::listen()?;
        let path = Path::new(prefix);
        if interrupted_exit(signal).is_some() || sudo().as_deref() != Some(path) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut cmd = vetted(path);
        cmd.args(&self.privileged(prefix)[1..]);
        if self.input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn()?;
        let sent = if let Some(input) = &self.input {
            child
                .stdin
                .take()
                .ok_or(io::ErrorKind::BrokenPipe.into())
                .and_then(|mut pipe| pipe.write_all(input.as_bytes()))
        } else {
            Ok(())
        };
        let result = watch.wait(child)?;
        if result == 0 {
            sent?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    pub(super) fn privileged_install_binds_the_blob_not_the_user_path() {
        let op = Operation::install("/root/approved", "test".into());
        let cmd = op.privileged("/usr/bin/sudo");
        let plan = op.planned("/usr/bin/sudo", "test", "condition", "description");
        assert_eq!(plan["argv"], json!(cmd));
        assert!(cmd.contains(&sha("test")));
        assert_eq!(plan["stdin"]["bytes"], 4);
        assert_eq!(plan["stdin"]["sha256"], sha("test"));
        assert!(
            op.manual_command("/usr/bin/sudo", "/tmp/te'st/cert")
                .contains(r#"'/tmp/te'\''st/cert'"#)
        );
    }
}
