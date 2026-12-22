use super::*;

impl Plan {
    #[cfg(target_os = "macos")]
    pub fn observe(self, pid: Option<i64>, alive: bool, signal: &AtomicUsize) -> Observation {
        self.observe_launchd(pid, alive, |program, args| read(program, args, signal))
    }

    fn observe_launchd(
        self,
        pid: Option<i64>,
        alive: bool,
        query: impl FnOnce(&str, &[&str]) -> (i32, String, String),
    ) -> Observation {
        let installed = self.allowed && self.path.exists();
        let mut agent = Launchd {
            installed,
            loaded: false,
            running: false,
            pid: None,
            exit_status: None,
            plist_path: self.path,
        };
        if installed {
            let target = format!("gui/{}/dance.hack.hackd", unsafe { libc::getuid() });
            let (code, stdout, _) = query("/bin/launchctl", &["print", &target]);
            if code == 0 {
                let lower = stdout.to_ascii_lowercase();
                let field = |key: &str| {
                    lower.lines().find_map(|line| {
                        let (key_field, value) = line.split_once('=')?;
                        (key_field.trim() == key)
                            .then(|| value.split_whitespace().next())
                            .flatten()
                    })
                };
                agent.loaded = true;
                agent.pid = field("pid").and_then(|x| x.parse().ok());
                agent.exit_status = field("last exit code").and_then(|x| x.parse().ok());
                agent.running =
                    field("state") == Some("running") || agent.pid.is_some_and(|n| n > 0);
            }
        }
        let summary = if !installed {
            "not installed"
        } else if !agent.loaded {
            "not loaded"
        } else if agent.running {
            "loaded"
        } else {
            "loaded (not running)"
        };
        let service = Service {
            manager: "launchd",
            available: true,
            installed,
            enabled: None,
            active: agent.running,
            pid: agent.pid,
            owns_daemon: alive && agent.running && agent.pid.is_some() && agent.pid == pid,
            next_step: None,
            summary: summary.into(),
            warn: false,
        };
        Observation {
            service: Some(service),
            launchd: Some(agent),
            requires_install: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(allowed: bool) -> Plan {
        Plan {
            path: std::env::current_exe().unwrap(),
            allowed,
        }
    }

    #[test]
    fn only_a_reported_matching_launchd_pid_owns_the_daemon() {
        let fake = |program: &str, args: &[&str]| {
            assert_eq!(program, "/bin/launchctl");
            assert_eq!(
                args,
                [
                    "print",
                    &format!("gui/{}/dance.hack.hackd", unsafe { libc::getuid() })
                ]
            );
            (
                0,
                "state = running\npid = 4736\nlast exit code = -9\n".to_owned(),
                String::new(),
            )
        };
        for (pid, alive, owns) in [
            (Some(4736), true, true),
            (Some(4737), true, false),
            (Some(4736), false, false),
            (None, false, false),
        ] {
            let result = job(true).observe_launchd(pid, alive, fake);
            assert_eq!(result.service.unwrap().owns_daemon, owns);
            let agent = result.launchd.unwrap();
            assert_eq!(agent.pid, Some(4736));
            assert!(agent.loaded && agent.running);
            assert_eq!(agent.exit_status, Some(-9));
        }
        let missing =
            job(true).observe_launchd(Some(4736), true, |_, _| (113, String::new(), String::new()));
        assert!(!missing.service.unwrap().owns_daemon);
        assert!(!missing.launchd.unwrap().loaded);
        let disabled = job(false).observe_launchd(None, false, |_, _| {
            panic!("queried the manager from an isolated home")
        });
        assert!(!disabled.launchd.unwrap().installed);
    }
}
