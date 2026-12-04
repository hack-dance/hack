//! Container cgroup freeze (`pause`) and thaw (`unpause`) effects on the
//! verified private Docker Unix socket.
//!
//! Neither call is a proof of container state on its own: callers MUST
//! independently re-inspect every target after dispatch to prove
//! `State.Paused == true` (after sleep) or `State.Paused == false` (after wake
//! or cleanup thaw).
use super::*;

fn validate_container_id(id: &str) -> Result<(), CandidateError> {
    if id.len() != 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(failure(
            "Container pause/unpause requires an immutable 64-hex container ID.",
        ));
    }
    Ok(())
}

impl Engine<'_> {
    /// Whether the thread-local provider test fixture is active for this engine.
    /// Parallel graph helpers run chunks on the calling thread when active so the
    /// thread-local fixture intercepts every request deterministically.
    pub(in crate::provider) fn is_fixture_active(&self) -> bool {
        #[cfg(all(test, target_os = "macos"))]
        {
            fixture::active(self.guest.candidate())
        }
        #[cfg(not(all(test, target_os = "macos")))]
        {
            false
        }
    }

    /// Freeze an owned container via `POST /v1.53/containers/{id}/pause`.
    ///
    /// Requires an allocation-capable connection (refused on `cleanup_only`
    /// connections) and verifies guest ownership before and after dispatch.
    pub(in crate::provider) fn pause_container(&self, id: &str) -> Result<(), CandidateError> {
        validate_container_id(id)?;
        ConnectionMode::from_cleanup(self.cleanup_only).admit(&Method::POST)?;
        self.guest.verify()?;
        self.guest.before_effect()?;
        let path = format!("/v1.53/containers/{id}/pause");
        #[cfg(all(test, target_os = "macos"))]
        if fixture::active(self.guest.candidate()) {
            let result = fixture::request(Method::POST, &path, None);
            self.guest.verify()?;
            return result.map(|_| ());
        }
        let result = self.transport.request(Method::POST, &path, None);
        self.guest.verify()?;
        result.map(|_| ())
    }

    /// Thaw a paused owned container via `POST /v1.53/containers/{id}/unpause`.
    ///
    /// Permitted on cleanup connections (like [`Self::disarm_restart_policy`])
    /// because graph cleanup must thaw paused containers before stopping them
    /// even when allocation admission is blocked. Allocation connections still
    /// enforce [`OwnedGuest::before_effect`]. Guest ownership is verified before
    /// and after dispatch.
    pub(in crate::provider) fn unpause_container(&self, id: &str) -> Result<(), CandidateError> {
        validate_container_id(id)?;
        self.guest.verify()?;
        if !self.cleanup_only {
            self.guest.before_effect()?;
        }
        let path = format!("/v1.53/containers/{id}/unpause");
        #[cfg(all(test, target_os = "macos"))]
        if fixture::active(self.guest.candidate()) {
            let result = fixture::request(Method::POST, &path, None);
            self.guest.verify()?;
            return result.map(|_| ());
        }
        let result = self.transport.request(Method::POST, &path, None);
        self.guest.verify()?;
        result.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
    };

    fn socket_path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "hp-{label}-{}-{}.sock",
            std::process::id(),
            crate::node::now()
        ))
    }

    fn read_request_line(stream: &mut std::os::unix::net::UnixStream) -> String {
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
            assert!(request.len() <= 8192);
        }
        std::str::from_utf8(&request)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned()
    }

    fn reply(stream: &mut std::os::unix::net::UnixStream, status: &str, body: &str) {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    }

    #[test]
    fn pause_and_unpause_reject_invalid_or_mutable_container_ids() {
        for bad in [
            "",
            "web",
            &"a".repeat(63),
            &"a".repeat(65),
            &"A".repeat(64),
            &format!("{}g", "a".repeat(63)),
        ] {
            assert_eq!(validate_container_id(bad).unwrap_err().code, "engine_protocol");
        }
        assert!(validate_container_id(&"a".repeat(64)).is_ok());
        assert!(validate_container_id(&"0123456789abcdef".repeat(4)).is_ok());
    }

    #[test]
    fn pause_and_unpause_transport_dispatches_expected_docker_endpoints() {
        let id = "a".repeat(64);
        let path = socket_path("pause-unpause");
        let listener = UnixListener::bind(&path).unwrap();
        let expected_pause = format!("POST /v1.53/containers/{id}/pause HTTP/1.1");
        let expected_unpause = format!("POST /v1.53/containers/{id}/unpause HTTP/1.1");
        let server = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let line = read_request_line(&mut stream);
                if lines.len() < 2 {
                    reply(&mut stream, "204 No Content", "");
                } else {
                    reply(&mut stream, "500 Internal Server Error", "cgroup freezer error");
                }
                lines.push(line);
            }
            lines
        });

        let transport = Transport::new(&path, Duration::from_secs(5)).unwrap();
        assert_eq!(
            transport
                .request(Method::POST, &format!("/v1.53/containers/{id}/pause"), None)
                .unwrap(),
            Value::Null
        );
        assert_eq!(
            transport
                .request(
                    Method::POST,
                    &format!("/v1.53/containers/{id}/unpause"),
                    None
                )
                .unwrap(),
            Value::Null
        );
        let err = transport
            .request(Method::POST, &format!("/v1.53/containers/{id}/pause"), None)
            .unwrap_err();
        assert_eq!(err.code, "engine_rejected");

        let lines = server.join().unwrap();
        assert_eq!(
            lines,
            vec![expected_pause.clone(), expected_unpause, expected_pause]
        );
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cleanup_connection_refuses_pause_but_permits_unpause_through_fixture() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!(
            "hack-pause-guard-{}-{}",
            std::process::id(),
            crate::node::now()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let home = std::fs::canonicalize(&home).unwrap();
        struct Cleanup(std::path::PathBuf, Option<(std::path::PathBuf, std::path::PathBuf)>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some((link, target)) = &self.1
                    && std::fs::read_link(link).is_ok_and(|t| t == *target)
                {
                    let _ = std::fs::remove_file(link);
                }
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let mut guard = Cleanup(home.clone(), None);
        let candidate = Candidate::discover(&home).unwrap();
        let mut owner = crate::provider::state::Owner::create_with_project_share(
            &candidate,
            crate::provider::Profile::Research,
            None,
            Default::default(),
            None,
            None,
        )
        .unwrap();
        guard.1 = Some((
            owner.short_home.clone(),
            candidate.state_root.join("run/smolvm/home"),
        ));
        owner.phase = "running".into();
        owner.guest_boot_id = Some("a1234567-1234-4123-8123-a12345678901".into());
        owner.save(&candidate).unwrap();
        drop(crate::provider::state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap());

        let id = "b".repeat(64);
        let pause_path = format!("/v1.53/containers/{id}/pause");
        let unpause_path = format!("/v1.53/containers/{id}/unpause");
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen_req = std::rc::Rc::clone(&seen);
        let (result, _writes) = fixture::with_provider(
            &candidate,
            candidate.state_root.join("unused.json"),
            move |method, path, _| {
                seen_req.borrow_mut().push((method.clone(), path.to_owned()));
                match (method, path) {
                    (Method::GET, "/version") => Ok(serde_json::json!({
                        "Version": artifact::ENGINE_VERSION,
                        "Os": "linux",
                        "Arch": "arm64",
                        "ApiVersion": "1.53"
                    })),
                    (Method::POST, p) if p == pause_path || p == unpause_path => Ok(Value::Null),
                    (m, p) => panic!("unexpected fixture request {m} {p}"),
                }
            },
            |_, _, _| String::new(),
            || {
                let cleanup_engine = Engine::connect_cleanup(&candidate).unwrap();
                assert_eq!(
                    cleanup_engine.pause_container(&id).unwrap_err().code,
                    "engine_protocol"
                );
                cleanup_engine.unpause_container(&id).unwrap();
                drop(cleanup_engine);

                let alloc_engine = Engine::connect(&candidate).unwrap();
                alloc_engine.pause_container(&id).unwrap();
                alloc_engine.unpause_container(&id).unwrap();
            },
        );
        let () = result;
        let paths: Vec<String> = seen
            .borrow()
            .iter()
            .filter(|(m, _)| *m == Method::POST)
            .map(|(_, p)| p.clone())
            .collect();
        assert_eq!(
            paths,
            vec![
                format!("/v1.53/containers/{id}/unpause"),
                format!("/v1.53/containers/{id}/pause"),
                format!("/v1.53/containers/{id}/unpause"),
            ]
        );
    }
}
