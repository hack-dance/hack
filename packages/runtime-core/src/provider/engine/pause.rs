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

/// Settlement classification for `POST /v1.53/containers/{id}/pause` and
/// `POST /v1.53/containers/{id}/unpause`.
///
/// - `SettledOk`: HTTP 2xx reply returned by `dockerd`.
/// - `SettledRejected`: HTTP 4xx/5xx reply returned by `dockerd`, proving the
///   handler finished without applying the transition.
/// - `PreSendRefused`: rejected before any request bytes were written to the
///   engine socket (invalid ID, policy/ownership precheck, expired budget, or
///   `reqwest::Error::is_connect()`), proving no handler was queued.
/// - `Uncertain`: post-connect transport/timeout/EOF or post-dispatch ownership
///   verification failure; the engine may have accepted the POST and still
///   apply the transition after this call returns.
pub(in crate::provider) enum PauseOutcome {
    SettledOk,
    SettledRejected(CandidateError),
    PreSendRefused(CandidateError),
    Uncertain(CandidateError),
}

#[cfg(test)]
fn classify_fixture_result(result: Result<Value, CandidateError>) -> PauseOutcome {
    match result {
        Ok(_) => PauseOutcome::SettledOk,
        Err(error) if error.code == "engine_connect_refused" => PauseOutcome::PreSendRefused(error),
        Err(error) if matches!(error.code, "engine_rejected" | "engine_not_found") => {
            PauseOutcome::SettledRejected(error)
        }
        Err(error) => PauseOutcome::Uncertain(error),
    }
}

fn classify_transport_result(result: SettledTransportResult) -> PauseOutcome {
    match result {
        SettledTransportResult::Ok => PauseOutcome::SettledOk,
        SettledTransportResult::PreSendRefused(error) => PauseOutcome::PreSendRefused(error),
        SettledTransportResult::HttpRejected(error) => PauseOutcome::SettledRejected(error),
        SettledTransportResult::Uncertain(error) => PauseOutcome::Uncertain(error),
    }
}

impl Engine<'_> {
    /// Freeze an owned container via `POST /v1.53/containers/{id}/pause` and
    /// return whether the engine reply settled, failed pre-send, or remained
    /// uncertain.
    ///
    /// Requires an allocation-capable connection (refused on `cleanup_only`
    /// connections) and verifies guest ownership before and after dispatch.
    pub(in crate::provider) fn pause_container_settled(&self, id: &str) -> PauseOutcome {
        if let Err(error) = validate_container_id(id) {
            return PauseOutcome::PreSendRefused(error);
        }
        if let Err(error) = ConnectionMode::from_cleanup(self.cleanup_only).admit(&Method::POST) {
            return PauseOutcome::PreSendRefused(error);
        }
        if let Err(error) = self.guest.verify() {
            return PauseOutcome::PreSendRefused(error);
        }
        if let Err(error) = self.guest.before_effect() {
            return PauseOutcome::PreSendRefused(error);
        }
        let path = format!("/v1.53/containers/{id}/pause");
        #[cfg(test)]
        if fixture::active(self.guest.candidate()) {
            let outcome = classify_fixture_result(fixture::request(
                self.guest.candidate(),
                Method::POST,
                &path,
                None,
            ));
            if matches!(outcome, PauseOutcome::PreSendRefused(_)) {
                return outcome;
            }
            if let Err(error) = self.guest.verify() {
                return PauseOutcome::Uncertain(error);
            }
            return outcome;
        }
        let outcome =
            classify_transport_result(self.transport.request_settled(Method::POST, &path, None));
        if matches!(outcome, PauseOutcome::PreSendRefused(_)) {
            return outcome;
        }
        if let Err(error) = self.guest.verify() {
            return PauseOutcome::Uncertain(error);
        }
        outcome
    }

    /// Freeze an owned container via `POST /v1.53/containers/{id}/pause`.
    ///
    /// Requires an allocation-capable connection (refused on `cleanup_only`
    /// connections) and verifies guest ownership before and after dispatch.
    #[cfg(all(test, target_os = "macos"))]
    pub(in crate::provider) fn pause_container(&self, id: &str) -> Result<(), CandidateError> {
        match self.pause_container_settled(id) {
            PauseOutcome::SettledOk => Ok(()),
            PauseOutcome::SettledRejected(error)
            | PauseOutcome::PreSendRefused(error)
            | PauseOutcome::Uncertain(error) => Err(error),
        }
    }

    /// Thaw a paused owned container via `POST /v1.53/containers/{id}/unpause`
    /// and return whether the engine reply settled, failed pre-send, or
    /// remained uncertain.
    ///
    /// Permitted on cleanup connections (like [`Self::disarm_restart_policy`])
    /// because graph cleanup must thaw paused containers before stopping them
    /// even when allocation admission is blocked. Allocation connections still
    /// enforce [`OwnedGuest::before_effect`]. Guest ownership is verified before
    /// and after dispatch.
    pub(in crate::provider) fn unpause_container_settled(&self, id: &str) -> PauseOutcome {
        if let Err(error) = validate_container_id(id) {
            return PauseOutcome::PreSendRefused(error);
        }
        if let Err(error) = self.guest.verify() {
            return PauseOutcome::PreSendRefused(error);
        }
        if !self.cleanup_only
            && let Err(error) = self.guest.before_effect()
        {
            return PauseOutcome::PreSendRefused(error);
        }
        let path = format!("/v1.53/containers/{id}/unpause");
        #[cfg(test)]
        if fixture::active(self.guest.candidate()) {
            let outcome = classify_fixture_result(fixture::request(
                self.guest.candidate(),
                Method::POST,
                &path,
                None,
            ));
            if matches!(outcome, PauseOutcome::PreSendRefused(_)) {
                return outcome;
            }
            if let Err(error) = self.guest.verify() {
                return PauseOutcome::Uncertain(error);
            }
            return outcome;
        }
        let outcome =
            classify_transport_result(self.transport.request_settled(Method::POST, &path, None));
        if matches!(outcome, PauseOutcome::PreSendRefused(_)) {
            return outcome;
        }
        if let Err(error) = self.guest.verify() {
            return PauseOutcome::Uncertain(error);
        }
        outcome
    }

    /// Thaw a paused owned container via `POST /v1.53/containers/{id}/unpause`.
    #[cfg(all(test, target_os = "macos"))]
    pub(in crate::provider) fn unpause_container(&self, id: &str) -> Result<(), CandidateError> {
        match self.unpause_container_settled(id) {
            PauseOutcome::SettledOk => Ok(()),
            PauseOutcome::SettledRejected(error)
            | PauseOutcome::PreSendRefused(error)
            | PauseOutcome::Uncertain(error) => Err(error),
        }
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
        std::path::PathBuf::from("/tmp").join(format!(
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
            assert_eq!(
                validate_container_id(bad).unwrap_err().code,
                "engine_protocol"
            );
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
                    reply(
                        &mut stream,
                        "500 Internal Server Error",
                        "cgroup freezer error",
                    );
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

    #[test]
    fn pause_outcome_classifies_held_timeout_eof_and_http_status_accurately() {
        let id = "c".repeat(64);
        let pause_path = format!("/v1.53/containers/{id}/pause");
        let path = socket_path("pause-settle");
        let listener = UnixListener::bind(&path).unwrap();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            // 1. Accepted POST held on barrier until after the client times out.
            let (mut s1, _) = listener.accept().unwrap();
            let _ = read_request_line(&mut s1);
            accepted_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(s1);

            // 2. Accepted POST whose connection drops immediately (EOF).
            let (mut s2, _) = listener.accept().unwrap();
            let _ = read_request_line(&mut s2);
            drop(s2);

            // 3. Settled HTTP 409 Conflict.
            let (mut s3, _) = listener.accept().unwrap();
            let _ = read_request_line(&mut s3);
            reply(&mut s3, "409 Conflict", "container is already paused");

            // 4. Settled HTTP 204 No Content.
            let (mut s4, _) = listener.accept().unwrap();
            let _ = read_request_line(&mut s4);
            reply(&mut s4, "204 No Content", "");
        });

        let missing_path = socket_path("pause-missing");
        let missing_transport = Transport::new(&missing_path, Duration::from_secs(5)).unwrap();
        let missing_outcome = classify_transport_result(missing_transport.request_settled(
            Method::POST,
            &pause_path,
            None,
        ));
        assert!(matches!(missing_outcome, PauseOutcome::PreSendRefused(_)));

        let refused_path = socket_path("pause-refused");
        {
            let _bound = UnixListener::bind(&refused_path).unwrap();
        }
        let refused_transport = Transport::new(&refused_path, Duration::from_secs(5)).unwrap();
        let refused_outcome = classify_transport_result(refused_transport.request_settled(
            Method::POST,
            &pause_path,
            None,
        ));
        assert!(matches!(refused_outcome, PauseOutcome::PreSendRefused(_)));
        std::fs::remove_file(&refused_path).unwrap();

        let short_transport = Transport::new(&path, Duration::from_millis(80)).unwrap();
        let held_outcome = classify_transport_result(short_transport.request_settled(
            Method::POST,
            &pause_path,
            None,
        ));
        accepted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("server must have accepted the POST /pause before client timeout");
        assert!(matches!(held_outcome, PauseOutcome::Uncertain(_)));
        release_tx.send(()).unwrap();

        let transport = Transport::new(&path, Duration::from_secs(5)).unwrap();
        let eof_outcome =
            classify_transport_result(transport.request_settled(Method::POST, &pause_path, None));
        assert!(matches!(eof_outcome, PauseOutcome::Uncertain(_)));

        let rejected_outcome =
            classify_transport_result(transport.request_settled(Method::POST, &pause_path, None));
        assert!(matches!(rejected_outcome, PauseOutcome::SettledRejected(_)));

        let ok_outcome =
            classify_transport_result(transport.request_settled(Method::POST, &pause_path, None));
        assert!(matches!(ok_outcome, PauseOutcome::SettledOk));

        server.join().unwrap();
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
        struct Cleanup(
            std::path::PathBuf,
            Option<(std::path::PathBuf, std::path::PathBuf)>,
        );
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
        drop(
            crate::provider::state::Lock::acquire(&candidate.state_root.join("run/smolvm"))
                .unwrap(),
        );

        let id = "b".repeat(64);
        let pause_path = format!("/v1.53/containers/{id}/pause");
        let unpause_path = format!("/v1.53/containers/{id}/unpause");
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen_req = std::rc::Rc::clone(&seen);
        let (result, _writes) = fixture::with_provider(
            &candidate,
            candidate.state_root.join("unused.json"),
            move |method, path, _| {
                seen_req
                    .borrow_mut()
                    .push((method.clone(), path.to_owned()));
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
