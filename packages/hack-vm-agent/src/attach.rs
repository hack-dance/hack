//! One connection, one generation-bound launch. No command data goes into
//! diagnostics, a second dispatcher, or a reusable guest session.
use super::{
    Agent, FdExchange,
    container::{AttachedCommand, ContainerExecInput, validate_container_exec_input},
};
use hack_vm_protocol::{AttachInput, AttachOutput, Frame, Response, read_frame, write_frame};
use std::time::{Duration, Instant};

pub(super) fn serve(
    agent: &Agent,
    io: &mut FdExchange<'_>,
    channel: u32,
    id: String,
    pid: u32,
    one_off: bool,
) {
    let Some(_guard) = agent.try_enter_admission() else {
        return;
    };
    let Ok(generation) = agent.containers.attachment_generation(&id, pid, one_off) else {
        let _ = write_frame(io, channel, true, &Response::Conflict {});
        return;
    };
    if pid == 0
        || write_frame(
            &mut *io,
            channel,
            true,
            &Response::ContainerAttached {
                id: id.clone(),
                pid,
                generation,
            },
        )
        .is_err()
    {
        return;
    }
    // The host can now recheck the checkout, managed sources, boot and
    // terminal. Waiting for that check has a deadline and is cancellable.
    io.deadline = Instant::now() + Duration::from_secs(30);
    let Ok(Frame {
        channel: 0,
        end: true,
        message:
            AttachInput::Launch {
                generation: admitted,
                argv,
                env,
                workdir,
                cols,
                rows,
            },
    }) = read_frame(&mut *io)
    else {
        return;
    };
    if admitted != generation || agent.is_shutting_down() {
        return;
    }
    let terminal = match (cols, rows) {
        (0, 0) => None,
        (0, _) | (_, 0) => return,
        size => Some(size),
    };
    // Only buffered exec uses timeout and retention. An attached command
    // remains live until it exits, the peer leaves, or shutdown cancels it.
    let command = ContainerExecInput {
        id,
        argv,
        env,
        workdir,
        timeout_ms: 600_000,
        max_output_bytes: 0,
    };
    if validate_container_exec_input(&command).is_err() {
        return;
    }
    let request = AttachedCommand {
        command,
        generation,
        one_off,
        terminal,
    };
    let result = match agent.containers.attach(&request, io.fd) {
        Ok(exit_code) => AttachOutput::Exit { exit_code },
        Err(_) => AttachOutput::Failed {},
    };
    io.deadline = Instant::now() + Duration::from_secs(5);
    let _ = write_frame(io, 0, true, &result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        container::{ContainerOps, ContainerRunInput, ContainerRunOutcome},
        serve_connection,
        system::OsSystem,
    };
    use hack_vm_protocol::{
        Error, Request,
        client::{GuestClient, Session},
    };
    use std::{
        io,
        net::Shutdown,
        os::{fd::BorrowedFd, unix::net::UnixStream},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    #[derive(Default)]
    struct Services(AtomicUsize);
    impl ContainerOps for Services {
        fn run_container(&self, _: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            unreachable!()
        }
        fn attachment_generation(&self, id: &str, pid: u32, one_off: bool) -> io::Result<u64> {
            if id != "web" || pid != 17 || !one_off {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(7)
        }
        fn attach(&self, request: &AttachedCommand, _: BorrowedFd<'_>) -> io::Result<i32> {
            assert_eq!(request.generation, 7);
            assert!(request.one_off);
            assert_eq!(request.terminal, Some((120, 30)));
            assert_eq!(request.command.id, "web");
            assert_eq!(request.command.argv, ["test", "two words"]);
            assert_eq!(request.command.env.len(), 1);
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(23)
        }
    }

    fn scenario(pid: u32, first: Option<AttachInput>) -> usize {
        let ops = Arc::new(Services::default());
        let agent = Agent::new(
            "12345678-0000-4000-a000-000000000023".into(),
            "12345678-0000-4000-a000-000000000024".into(),
            "6.12.0".into(),
            Arc::new(OsSystem),
        )
        .with_containers(ops.clone());
        let (guest, host) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let server = thread::spawn(move || serve_connection(guest, &agent));
        let mut s = Session::ready(&host, Duration::from_secs(2)).unwrap();
        let reply = s
            .execute(&Request::ContainerAttach {
                id: "web".into(),
                pid,
                one_off: true,
            })
            .unwrap();
        assert!(matches!(s.execute(&Request::Facts {}), Err(Error::Closed)));
        if pid != 17 {
            assert_eq!(reply, Response::Conflict {});
        } else {
            assert_eq!(
                reply,
                Response::ContainerAttached {
                    id: "web".into(),
                    pid,
                    generation: 7
                }
            );
            if let Some(m) = first {
                write_frame(&host, 0, true, &m).unwrap();
                // Even a duplicate launch on the same connection has no second dispatch.
                if matches!(
                    m,
                    AttachInput::Launch {
                        generation: 7,
                        rows: 30,
                        ..
                    }
                ) {
                    assert!(matches!(
                        read_frame::<AttachOutput>(&host),
                        Ok(Frame {
                            channel: 0,
                            end: true,
                            message: AttachOutput::Exit { exit_code: 23 }
                        })
                    ));
                    let _ = write_frame(&host, 0, true, &m);
                }
            }
        }
        let _ = host.shutdown(Shutdown::Write);
        server.join().unwrap();
        ops.0.load(Ordering::SeqCst)
    }

    #[test]
    fn requires_a_single_fresh_launch_and_never_reuses_the_control_session() {
        let launch = |generation, rows| {
            Some(AttachInput::Launch {
                generation,
                argv: vec!["test".into(), "two words".into()],
                env: vec!["DEMO=example".into()],
                workdir: String::new(),
                cols: 120,
                rows,
            })
        };
        assert_eq!(scenario(17, launch(7, 30)), 1);
        assert_eq!(scenario(18, None), 0);
        assert_eq!(scenario(17, launch(8, 30)), 0);
        assert_eq!(scenario(17, launch(7, 0)), 0);
        assert_eq!(scenario(17, None), 0);
        assert_eq!(scenario(17, Some(AttachInput::Cancel {})), 0);
    }
}
