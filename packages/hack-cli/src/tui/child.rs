//! Private arguments for children of the terminal dashboard. Public ps
//! stays byte-compatible. A bound action only reaches its original
//! handler. There is no fallback to a replacement project.
use std::{ffi::OsString, process::Command};

pub(super) const SHELL: &str = "--hack-dashboard-shell";
const DIRECT: &str = "--hack-dashboard-direct";
const STATUS: &str = "--hack-dashboard-status";
const RETAINED: &str = "--hack-dashboard-retained";

#[derive(Clone, Copy)]
pub(crate) enum Request<'a> {
    Public,
    Status,
    Retained(&'a str),
    Direct(&'a str),
    Shell(&'a str),
}

pub(super) fn arguments(
    cmd: &mut Command,
    command: &str,
    adoption: Option<&str>,
    direct: Option<&str>,
) {
    if command == "ps" {
        cmd.arg(STATUS);
    } else if let Some(key) = direct {
        cmd.args([DIRECT, key]);
    } else if let Some(key) = adoption
        && command != "open"
    {
        cmd.args([RETAINED, key]);
    }
}

impl<'a> Request<'a> {
    pub(crate) fn parse(argv: &'a [OsString]) -> Option<(Self, &'a [OsString])> {
        match argv {
            [prefix, args @ ..] if prefix == STATUS => {
                let [mode, cmd, path, _, json] = args else {
                    return None;
                };
                (mode == "--no-interactive" && cmd == "ps" && path == "--path" && json == "--json")
                    .then_some((Self::Status, args))
            }
            [prefix, key, args @ ..] if prefix == DIRECT => {
                let [mode, cmd, path, root, rest @ ..] = args else {
                    return None;
                };
                let key = key.to_str()?;
                if mode != "--no-interactive"
                    || path != "--path"
                    || !std::path::Path::new(root).is_absolute()
                    || !valid_key(key)
                {
                    return None;
                }
                let recognized = match cmd.to_str()? {
                    "up" => rest == ["--detach"],
                    "down" | "restart" | "open" => rest.is_empty(),
                    "logs" => {
                        let [json, follow, tail, count, separator, service] = rest else {
                            return None;
                        };
                        json == "--json"
                            && follow == "--follow"
                            && tail == "--tail"
                            && count.to_str()?.parse::<u16>().is_ok_and(|n| n <= 1000)
                            && separator == "--"
                            && crate::compose::service_name(service.to_str()?)
                    }
                    _ => false,
                };
                recognized.then_some((Self::Direct(key), args))
            }
            [prefix, key, args @ ..] if prefix == RETAINED => {
                let [mode, cmd, path, _, ..] = args else {
                    return None;
                };
                let key = key.to_str()?;
                (mode == "--no-interactive"
                    && path == "--path"
                    && matches!(cmd.to_str()?, "up" | "restart" | "down" | "logs")
                    && valid_key(key))
                .then_some((Self::Retained(key), args))
            }
            [prefix, key, args @ ..] if prefix == SHELL => {
                let [cmd, path, root, service, separator, shell] = args else {
                    return None;
                };
                let key = key.to_str()?;
                (valid_key(key)
                    && cmd == "exec"
                    && path == "--path"
                    && std::path::Path::new(root).is_absolute()
                    && crate::compose::service_name(service.to_str()?)
                    && separator == "--"
                    && shell == "/bin/sh")
                    .then_some((Self::Shell(key), args))
            }
            [prefix, ..] if prefix == RETAINED || prefix == SHELL || prefix == DIRECT => None,
            _ => Some((Self::Public, argv)),
        }
    }
}

pub(super) fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_projects_only_accept_dashboard_child_shapes() {
        let key = "a".repeat(64);
        let parse = |command: &str, args: &[&str]| {
            let mut words = [
                DIRECT,
                &key,
                "--no-interactive",
                command,
                "--path",
                "/checkout",
            ]
            .map(OsString::from)
            .to_vec();
            words.extend(args.iter().map(OsString::from));
            matches!(Request::parse(&words),Some((Request::Direct(id),_)) if id==key)
        };
        assert!(parse("up", &["--detach"]));
        assert!(parse("down", &[]));
        assert!(parse("restart", &[]));
        assert!(parse("open", &[]));
        assert!(parse(
            "logs",
            &["--json", "--follow", "--tail", "1000", "--", "app"]
        ));
        assert!(!parse(
            "logs",
            &["--json", "--follow", "--tail", "3", "--", "--version"]
        ));
        assert!(!parse("down", &["--remove-data"]));
        assert!(!parse("restart", &["app"]));
        assert!(!parse("up", &[]));
        assert!(!parse("exec", &["app"]));
    }
    #[test]
    fn shell_requires_a_fixed_child_shape_and_an_exact_service_binding() {
        let pin = "a".repeat(64);
        let args = [
            SHELL,
            &pin,
            "exec",
            "--path",
            "/checkout",
            "web",
            "--",
            "/bin/sh",
        ]
        .map(OsString::from);
        assert!(matches!(Request::parse(&args),Some((Request::Shell(key),_)) if key==pin));
        for (index, invalid) in [
            (1, "short"),
            (2, "run"),
            (3, "--project"),
            (4, "relative"),
            (5, "--help"),
            (6, "-"),
            (7, "uname"),
        ] {
            let mut changed = args.clone();
            changed[index] = invalid.into();
            assert!(Request::parse(&changed).is_none());
        }
        assert!(Request::parse(&args[..1]).is_none());
        let mut extra = args.to_vec();
        extra.push("-c".into());
        assert!(Request::parse(&extra).is_none());
    }
}
