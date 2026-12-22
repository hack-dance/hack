//! One bounded operation on the OS keychain. The OS can complete a
//! mutation after the caller's deadline. Never issue a second request.
#[cfg(target_os = "linux")]
mod linux;
use crate::{output, process::interrupted_exit, settings};
use std::{
    env, io,
    process::ExitCode,
    sync::{Arc, atomic::AtomicUsize, mpsc},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
pub(super) enum Operation {
    Get,
    Set(Zeroizing<String>),
    Delete,
}
pub(super) enum Reply {
    Value(Zeroizing<Vec<u8>>),
    Stored,
    Deleted,
    Missing,
}
pub(crate) enum Failure {
    Disabled,
    Login,
    InvalidLimit,
    Unavailable,
    Timeout(&'static str),
}
impl Failure {
    pub(super) fn report(self, command: &str, machine: bool) -> io::Result<ExitCode> {
        match self {
            Self::Disabled => output::closed(
                machine,
                "Keychain access is disabled by HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK.",
            ),
            Self::Login => output::failure(
                machine,
                "E_ENV_KEY_MISSING",
                "Autostart skipped: required keychain access is unavailable without interaction.",
            ),
            Self::InvalidLimit => output::usage(
                machine,
                command,
                "HACK_KEYCHAIN_TIMEOUT_MS must be an integer from 1000 to 600000 milliseconds.",
            ),
            Self::Unavailable => output::closed(
                machine,
                "The OS keychain could not complete the request. Check the keychain and its desktop session.",
            ),
            Self::Timeout(operation) => {
                let outcome = match operation {
                    "set" => {
                        "The write may or may not have been applied; check it once the keychain responds."
                    }
                    "delete" => {
                        "The delete may or may not have been applied; check it once the keychain responds."
                    }
                    _ => "No value was read.",
                };
                output::closed(
                    machine,
                    &format!(
                        "The OS keychain did not answer a {operation} request before the deadline (HACK_KEYCHAIN_TIMEOUT_MS, default 60s). {outcome} Unlock the keychain in a desktop session. For headless use, configure the encrypted_file secrets backend with its key file in place or HACK_SECRETS_FILE_KEY set; without either it also reads its key from the keychain."
                    ),
                )
            }
        }
    }
}
fn limit(value: Option<&str>) -> Result<Duration, Failure> {
    let Some(raw) = value else {
        return Ok(Duration::from_secs(60));
    };
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Failure::InvalidLimit);
    }
    match raw.parse::<u64>() {
        Ok(n @ 1000..=600_000) => Ok(Duration::from_millis(n)),
        _ => Err(Failure::InvalidLimit),
    }
}
#[cfg(target_os = "macos")]
fn platform(service: &str, name: &str, operation: Operation) -> Option<Reply> {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    use security_framework_sys::base::errSecItemNotFound;
    let result = match operation {
        Operation::Get => {
            get_generic_password(service, name).map(|data| Reply::Value(Zeroizing::new(data)))
        }
        Operation::Set(value) => {
            return set_generic_password(service, name, value.as_bytes())
                .ok()
                .map(|_| Reply::Stored);
        }
        Operation::Delete => delete_generic_password(service, name).map(|_| Reply::Deleted),
    };
    match result {
        Ok(reply) => Some(reply),
        Err(err) if err.code() == errSecItemNotFound => Some(Reply::Missing),
        Err(_) => None,
    }
}
#[cfg(target_os = "linux")]
use linux::platform;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform(_: &str, _: &str, _: Operation) -> Option<Reply> {
    None
}

fn once(
    signal: &Arc<AtomicUsize>,
    timeout: Duration,
    operation: &'static str,
    call: impl FnOnce() -> Option<Reply> + Send + 'static,
) -> Result<Reply, Failure> {
    let deadline = Instant::now() + timeout;
    let quit = Arc::clone(signal);
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("keychain".into())
        .spawn(move || {
            if interrupted_exit(&quit).is_none() && Instant::now() < deadline {
                let _ = tx.send(call());
            }
        })
        .map_err(|_| Failure::Unavailable)?;
    // Wait here rather than in the provider. A silent desktop bus can
    // keep the blocking library call alive indefinitely, even after a signal.
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(Failure::Timeout(operation));
        };
        if interrupted_exit(signal).is_some() {
            return Err(Failure::Unavailable);
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(30))) {
            Ok(reply) if Instant::now() < deadline => return reply.ok_or(Failure::Unavailable),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) if Instant::now() < deadline => {
                return Err(Failure::Unavailable);
            }
            _ => return Err(Failure::Timeout(operation)),
        }
    }
}
pub(super) fn access(
    service: &str,
    name: &str,
    operation: Operation,
    signal: &Arc<AtomicUsize>,
) -> Result<Reply, Failure> {
    let disabled =
        settings::var("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK").ok_or(Failure::Disabled)?;
    if matches!(
        disabled.to_ascii_lowercase().as_str(),
        "1" | "yes" | "true" | "on"
    ) {
        return Err(if env::var("HACK_AUTOSTART_LOGIN").as_deref() == Ok("1") {
            Failure::Login
        } else {
            Failure::Disabled
        });
    }
    let raw = env::var_os("HACK_KEYCHAIN_TIMEOUT_MS");
    let timeout = limit(
        raw.as_deref()
            .map(|os| os.to_str().ok_or(Failure::InvalidLimit))
            .transpose()?,
    )?;
    let kind = match &operation {
        Operation::Get => "get",
        Operation::Set(_) => "set",
        Operation::Delete => "delete",
    };
    let (service, name) = (service.to_owned(), name.to_owned());
    once(signal, timeout, kind, move || {
        platform(&service, &name, operation)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deadline_is_a_bounded_decimal_number_of_milliseconds() {
        assert_eq!(limit(None).ok(), Some(Duration::from_secs(60)));
        for v in ["1000", "0001000", "600000"] {
            assert!(limit(Some(v)).is_ok());
        }
        for v in [
            "999",
            "600001",
            " 5000",
            "",
            "+1000",
            "1e3",
            "10.5",
            "1s",
            "18446744073709551616",
        ] {
            assert!(matches!(limit(Some(v)), Err(Failure::InvalidLimit)));
        }
    }
    #[test]
    fn a_canceled_call_cannot_reach_the_provider() {
        let signal = Arc::new(AtomicUsize::new(libc::SIGTERM as usize));
        let (tx, rx) = mpsc::channel();
        let result = once(&signal, Duration::from_secs(1), "delete", move || {
            let _ = tx.send(());
            Some(Reply::Deleted)
        });
        assert!(result.is_err());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}
