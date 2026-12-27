#![cfg(unix)]
use hack_vm_protocol::{
    ALL_CAPABILITIES, CAP_BOOTSTRAP, CAP_DAEMON, CAP_FS_NOTIFY, CAP_MEMORY, CAP_POWER, CAP_SOCKETS,
    DaemonKind, DaemonLifecycle, Error, Frame, Handle, Request, Response, VERSION,
    client::{
        DaemonState, Exchange, GuestClient, MemoryReclaimed, MemoryStats, Session, SocketReady,
    },
    read_frame, write_frame,
};
use std::{
    io::Write,
    os::unix::net::UnixStream,
    thread,
    time::{Duration, Instant},
};

const UUID: &str = "12345678-0000-4000-a000-000000000001";
fn welcome(s: &mut UnixStream, version: u16) {
    welcome_with_caps(s, version, 0);
}
fn welcome_with_caps(s: &mut UnixStream, version: u16, capabilities: u64) {
    let hello = read_frame::<Request>(&mut *s).unwrap();
    assert!(matches!(
        hello,
        Frame {
            channel: 0,
            end: true,
            message: Request::Hello {
                min: 1,
                max: VERSION,
                ..
            }
        }
    ));
    write_frame(
        s,
        0,
        true,
        &Response::Welcome {
            version,
            capabilities,
            max_frame: 65536,
            max_jobs: 16,
            output_retention: 65536,
            boot: UUID.into(),
            incarnation: UUID.into(),
        },
    )
    .unwrap();
}
#[test]
fn multiple_channels_fenced_handles_and_buffered_close() {
    let (host, mut guest) = UnixStream::pair().unwrap();
    host.set_read_timeout(Some(Duration::from_secs(9))).unwrap();
    let old_read = host.read_timeout().unwrap();
    let old_write = host.write_timeout().unwrap();
    let server = thread::spawn(move || {
        welcome(&mut guest, 1);
        for channel in [1, 2] {
            let req = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                req,
                Frame {
                    channel,
                    end: true,
                    message: Request::List {}
                }
            );
            write_frame(
                &mut guest,
                channel,
                true,
                &Response::Handles { handles: vec![] },
            )
            .unwrap();
        }
    });
    let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
    let stale = Handle {
        boot: UUID.into(),
        incarnation: "12345678-0000-4000-a000-000000000002".into(),
        id: "0".repeat(32),
    };
    assert_eq!(
        s.execute(&Request::Inspect {
            handle: stale.clone()
        }),
        Err(Error::StaleHandle)
    );
    let prior_boot = Handle {
        boot: stale.incarnation,
        incarnation: UUID.into(),
        id: stale.id,
    };
    assert_eq!(
        s.execute(&Request::Release { handle: prior_boot }),
        Err(Error::StaleHandle)
    );
    for _ in 0..2 {
        assert_eq!(
            s.execute(&Request::List {}),
            Ok(Response::Handles { handles: vec![] })
        );
    }
    server.join().unwrap();
    assert_eq!(host.read_timeout().unwrap(), old_read);
    assert_eq!(host.write_timeout().unwrap(), old_write);
}
#[test]
fn closed_peer_with_pending_bytes_is_readable() {
    let (host, mut guest) = UnixStream::pair().unwrap();
    write_frame(&mut guest, 27, true, &Response::Exited { code: 37 }).unwrap();
    drop(guest);
    let mut io = Exchange {
        stream: &host,
        deadline: Instant::now() + Duration::from_secs(1),
    };
    assert_eq!(
        read_frame::<Response>(&mut io).unwrap().message,
        Response::Exited { code: 37 }
    );
    assert_eq!(read_frame::<Response>(&mut io), Err(Error::Closed));
}
#[test]
fn stalled_and_partial_frames_have_distinct_errors() {
    let (host, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(&[0, 0]).unwrap();
    let mut io = Exchange {
        stream: &host,
        deadline: Instant::now() + Duration::from_millis(30),
    };
    assert_eq!(read_frame::<Response>(&mut io), Err(Error::Deadline));
    peer.write_all(&[0, 0, 0, 12, 2]).unwrap();
    drop(peer);
    io.deadline = Instant::now() + Duration::from_secs(1);
    assert_eq!(read_frame::<Response>(&mut io), Err(Error::Truncated));
    assert_eq!(
        Error::from(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
        Error::Refused
    );
}
#[test]
fn incompatible_selection_or_reply_channel_is_refused() {
    for version in [1, VERSION + 1] {
        let (host, mut peer) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome(&mut peer, version);
            if version == 1 {
                read_frame::<Request>(&mut peer).unwrap();
                write_frame(&mut peer, 99, true, &Response::Ack {}).unwrap();
            }
        });
        let session = Session::offer(&host, Duration::from_secs(2), (1, VERSION + 1), u64::MAX);
        if version == 1 {
            let mut session = session.unwrap();
            assert_eq!(session.execute(&Request::List {}), Err(Error::Invalid));
            assert!(!session.is_idle());
            assert_eq!(session.execute(&Request::List {}), Err(Error::Closed));
        } else {
            assert!(matches!(session, Err(Error::Invalid)));
        }
        server.join().unwrap();
    }
}

#[test]
fn stalled_reader_cannot_hold_a_write_past_the_deadline() {
    use std::os::fd::AsRawFd;
    let (sender, peer) = UnixStream::pair().unwrap();
    let size: libc::c_int = 4096;
    // SAFETY: sender is open and size is a properly sized socket option.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                sender.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&size as *const libc::c_int).cast(),
                std::mem::size_of_val(&size) as libc::socklen_t,
            )
        },
        0
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = thread::spawn(move || {
        let mut io = Exchange {
            stream: &sender,
            deadline: Instant::now() + Duration::from_millis(150),
        };
        let result = io.write_all(&vec![0; 1024 * 1024]).map_err(|e| e.kind());
        let _ = tx.send(result);
    });
    let result = rx.recv_timeout(Duration::from_secs(5));
    drop(peer);
    writer.join().unwrap();
    assert_eq!(result.unwrap(), Err(std::io::ErrorKind::TimedOut));
}

#[test]
fn readiness_requires_facts_from_the_negotiated_guest() {
    const OTHER: &str = "12345678-0000-4000-a000-000000000002";
    let facts = |boot: &str, incarnation: &str| Response::Facts {
        arch: "aarch64".into(),
        kernel: "linux".into(),
        agent_version: "1".into(),
        unix_ms: 0,
        boot: boot.into(),
        incarnation: incarnation.into(),
    };
    for (reply, ready) in [
        (facts(UUID, UUID), true),
        (facts(OTHER, UUID), false),
        (facts(UUID, OTHER), false),
        (Response::Ack {}, false),
    ] {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome(&mut guest, 1);
            let request = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                request,
                Frame {
                    channel: 1,
                    end: true,
                    message: Request::Facts {}
                }
            );
            write_frame(&mut guest, 1, true, &reply).unwrap();
            if ready {
                let next = read_frame::<Request>(&mut guest).unwrap();
                assert_eq!(
                    next,
                    Frame {
                        channel: 2,
                        end: true,
                        message: Request::List {}
                    }
                );
                write_frame(&mut guest, 2, true, &Response::Handles { handles: vec![] }).unwrap();
            }
        });
        let session = Session::ready(&host, Duration::from_secs(2));
        if ready {
            assert_eq!(
                session.unwrap().execute(&Request::List {}),
                Ok(Response::Handles { handles: vec![] })
            );
        } else {
            assert!(matches!(session, Err(Error::Invalid)));
        }
        server.join().unwrap();
    }
}

#[test]
fn owned_session_keeps_its_channel_and_rejects_idle_disconnect_or_data() {
    for extra_data in [false, true] {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            welcome(&mut guest, 1);
            let facts = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(facts.channel, 1);
            assert_eq!(facts.message, Request::Facts {});
            write_frame(
                &mut guest,
                1,
                true,
                &Response::Facts {
                    arch: "aarch64".into(),
                    kernel: "linux".into(),
                    agent_version: "1".into(),
                    unix_ms: 0,
                    boot: UUID.into(),
                    incarnation: UUID.into(),
                },
            )
            .unwrap();
            let next = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(next.channel, 2);
            assert_eq!(next.message, Request::List {});
            write_frame(&mut guest, 2, true, &Response::Handles { handles: vec![] }).unwrap();
            if extra_data {
                guest.write_all(&[1]).unwrap();
                tx.send(Some(guest)).unwrap();
            } else {
                drop(guest);
                tx.send(None).unwrap();
            }
        });
        let mut session = Session::ready_owned(host, Duration::from_secs(2)).unwrap();
        assert!(session.is_idle());
        let session = thread::spawn(move || {
            assert_eq!(
                session.execute(&Request::List {}),
                Ok(Response::Handles { handles: vec![] })
            );
            session
        })
        .join()
        .unwrap();
        let peer = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!session.is_idle());
        drop(peer);
        server.join().unwrap();
    }
}

#[test]
fn v2_client_negotiates_v1_and_refuses_v2_rpcs_before_sending() {
    let (host, mut guest) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || {
        // v1 server ignores offered v2 capabilities and replies with version 1, capabilities 0.
        welcome(&mut guest, 1);
        // Client refuses all v2 calls locally without sending frames; only List arrives on channel 1.
        let req = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(
            req,
            Frame {
                channel: 1,
                end: true,
                message: Request::List {}
            }
        );
        write_frame(&mut guest, 1, true, &Response::Handles { handles: vec![] }).unwrap();
    });
    let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
    assert_eq!(session.version, 1);
    assert_eq!(session.capabilities, 0);
    assert!(!session.has_capability(CAP_MEMORY));
    assert!(!session.has_capability(CAP_POWER));

    assert_eq!(session.memory_stats(), Err(Error::Invalid));
    assert_eq!(session.memory_reclaim(true, 3, true), Err(Error::Invalid));
    assert_eq!(
        session.sync_clock(1_700_000_000_000_000_000),
        Err(Error::Invalid)
    );
    assert_eq!(session.shutdown(true), Err(Error::Invalid));

    // Session remained intact and consumed no channels for locally rejected v2 requests.
    assert_eq!(
        session.execute(&Request::List {}),
        Ok(Response::Handles { handles: vec![] })
    );
    server.join().unwrap();
}

#[test]
fn v2_session_capability_gating_and_typed_rpcs() {
    // 1. Server advertising only CAP_MEMORY allows memory RPCs and refuses power RPCs before send.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_MEMORY);
            let r1 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                r1,
                Frame {
                    channel: 1,
                    end: true,
                    message: Request::MemoryStats {}
                }
            );
            write_frame(
                &mut guest,
                1,
                true,
                &Response::MemoryStats {
                    total_kib: 8_388_608,
                    available_kib: 6_291_456,
                    free_kib: 4_194_304,
                    buffers_kib: 131_072,
                    cached_kib: 1_572_864,
                    reclaimable_kib: 262_144,
                    psi_some_avg10_x100: 125,
                    psi_full_avg10_x100: 5,
                },
            )
            .unwrap();
            let r2 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                r2,
                Frame {
                    channel: 2,
                    end: true,
                    message: Request::MemoryReclaim {
                        sync_first: true,
                        drop_caches: 3,
                        compact: true,
                    }
                }
            );
            write_frame(
                &mut guest,
                2,
                true,
                &Response::MemoryReclaimed {
                    reclaimed_kib: 524_288,
                    available_after_kib: 6_815_744,
                },
            )
            .unwrap();
        });
        let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(session.version, 2);
        assert!(session.has_capability(CAP_MEMORY));
        assert!(!session.has_capability(CAP_POWER));

        // Power calls and invalid drop_caches are rejected locally before consuming a channel.
        assert_eq!(session.sync_clock(1234), Err(Error::Invalid));
        assert_eq!(session.shutdown(false), Err(Error::Invalid));
        assert_eq!(session.memory_reclaim(true, 4, false), Err(Error::Invalid));

        assert_eq!(
            session.memory_stats().unwrap(),
            MemoryStats {
                total_kib: 8_388_608,
                available_kib: 6_291_456,
                free_kib: 4_194_304,
                buffers_kib: 131_072,
                cached_kib: 1_572_864,
                reclaimable_kib: 262_144,
                psi_some_avg10_x100: 125,
                psi_full_avg10_x100: 5,
            }
        );
        assert_eq!(
            session.memory_reclaim(true, 3, true).unwrap(),
            MemoryReclaimed {
                reclaimed_kib: 524_288,
                available_after_kib: 6_815_744,
            }
        );
        server.join().unwrap();
    }

    // 2. Server advertising CAP_POWER allows sync_clock and shutdown while refusing memory RPCs.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_POWER);
            let r1 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                r1,
                Frame {
                    channel: 1,
                    end: true,
                    message: Request::SyncClock {
                        host_unix_ns: 1_765_000_000_000_000_000
                    }
                }
            );
            write_frame(
                &mut guest,
                1,
                true,
                &Response::ClockSynced {
                    guest_unix_ns: 1_765_000_000_000_000_123,
                },
            )
            .unwrap();
            let r2 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                r2,
                Frame {
                    channel: 2,
                    end: true,
                    message: Request::Shutdown { sync_first: true }
                }
            );
            write_frame(&mut guest, 2, true, &Response::ShuttingDown {}).unwrap();
        });
        let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert!(!session.has_capability(CAP_MEMORY));
        assert!(session.has_capability(CAP_POWER));

        assert_eq!(session.memory_stats(), Err(Error::Invalid));
        assert_eq!(
            session.sync_clock(1_765_000_000_000_000_000),
            Ok(1_765_000_000_000_000_123)
        );
        assert_eq!(session.shutdown(true), Ok(()));
        server.join().unwrap();
    }

    // 3. Server advertising unoffered capabilities is rejected at handshake.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_MEMORY | CAP_POWER);
        });
        let result = Session::offer(&host, Duration::from_secs(2), (1, 2), CAP_MEMORY);
        assert!(matches!(result, Err(Error::Invalid)));
        server.join().unwrap();
    }
}

#[test]
fn v2_control_plane_typed_client_rpcs_and_capability_gating() {
    // 1. All capabilities negotiated: verify every new typed method and fail-before-send validation.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, ALL_CAPABILITIES);

            let expect =
                |guest: &mut UnixStream, channel: u32, expected: Request, reply: Response| {
                    let frame = read_frame::<Request>(&mut *guest).unwrap();
                    assert_eq!(
                        frame,
                        Frame {
                            channel,
                            end: true,
                            message: expected,
                        }
                    );
                    write_frame(guest, channel, true, &reply).unwrap();
                };

            expect(
                &mut guest,
                1,
                Request::ConfigureMount {
                    tag: "engine".into(),
                    guest_path: "/opt/hack-engine".into(),
                    readonly: true,
                },
                Response::BootstrapOk {
                    detail: "mounted".into(),
                },
            );
            expect(
                &mut guest,
                2,
                Request::ConfigureNetwork {
                    mtu: 1500,
                    nameservers: vec!["1.1.1.1".into()],
                    search_domains: vec!["hack.internal".into()],
                },
                Response::BootstrapOk {
                    detail: "network-configured".into(),
                },
            );
            expect(
                &mut guest,
                3,
                Request::EnableRosetta {
                    binfmt_path: "/mnt/rosetta/rosetta".into(),
                },
                Response::BootstrapOk {
                    detail: "rosetta-enabled".into(),
                },
            );
            expect(
                &mut guest,
                4,
                Request::VerifyOwner {
                    expected_token: "owner-123".into(),
                },
                Response::BootstrapOk {
                    detail: "owner-verified".into(),
                },
            );
            expect(
                &mut guest,
                5,
                Request::DaemonStart {
                    kind: DaemonKind::Dockerd,
                    socket_path: "/run/hack-local/docker.sock".into(),
                    data_root: "/var/lib/docker".into(),
                    args: vec!["--bridge=none".into()],
                },
                Response::DaemonState {
                    state: DaemonLifecycle::Starting,
                    pid: 4242,
                },
            );
            expect(
                &mut guest,
                6,
                Request::DaemonStatus {
                    kind: DaemonKind::Dockerd,
                },
                Response::DaemonState {
                    state: DaemonLifecycle::Running,
                    pid: 4242,
                },
            );
            expect(
                &mut guest,
                7,
                Request::DaemonQuiesce {
                    kind: DaemonKind::Dockerd,
                    timeout_ms: 5000,
                },
                Response::DaemonState {
                    state: DaemonLifecycle::Stopped,
                    pid: 0,
                },
            );
            expect(
                &mut guest,
                8,
                Request::ExposeUnixSocket {
                    guest_path: "/run/hack-local/docker.sock".into(),
                    vsock_port: 2375,
                    mode: 0o600,
                },
                Response::SocketReady {
                    guest_path: "/run/hack-local/docker.sock".into(),
                    mode: 0o600,
                },
            );
            expect(
                &mut guest,
                9,
                Request::MountUnixSocket {
                    guest_path: "/run/hack-local/host.sock".into(),
                    vsock_port: 5000,
                    mode: 0o660,
                },
                Response::SocketReady {
                    guest_path: "/run/hack-local/host.sock".into(),
                    mode: 0o660,
                },
            );
            expect(
                &mut guest,
                10,
                Request::RemoveSocket {
                    guest_path: "/run/hack-local/host.sock".into(),
                },
                Response::Ack {},
            );
            expect(
                &mut guest,
                11,
                Request::InvalidatePaths {
                    mount_tag: "workspace".into(),
                    paths: vec!["src/lib.rs".into()],
                },
                Response::Invalidated { count: 1 },
            );
        });

        let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(session.capabilities, ALL_CAPABILITIES);

        // Locally invalid inputs fail before sending and consume no channel!
        assert_eq!(
            session.configure_network(500, vec![], vec![]),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.expose_unix_socket("/run/s.sock", 2375, 0o777),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.invalidate_paths("workspace", vec!["../escape".into()]),
            Err(Error::Invalid)
        );

        assert_eq!(
            session.configure_mount("engine", "/opt/hack-engine", true),
            Ok("mounted".into())
        );
        assert_eq!(
            session.configure_network(1500, vec!["1.1.1.1".into()], vec!["hack.internal".into()]),
            Ok("network-configured".into())
        );
        assert_eq!(
            session.enable_rosetta("/mnt/rosetta/rosetta"),
            Ok("rosetta-enabled".into())
        );
        assert_eq!(
            session.verify_owner("owner-123"),
            Ok("owner-verified".into())
        );
        assert_eq!(
            session.daemon_start(
                DaemonKind::Dockerd,
                "/run/hack-local/docker.sock",
                "/var/lib/docker",
                vec!["--bridge=none".into()],
            ),
            Ok(DaemonState {
                state: DaemonLifecycle::Starting,
                pid: 4242,
            })
        );
        assert_eq!(
            session.daemon_status(DaemonKind::Dockerd),
            Ok(DaemonState {
                state: DaemonLifecycle::Running,
                pid: 4242,
            })
        );
        assert_eq!(
            session.daemon_quiesce(DaemonKind::Dockerd, 5000),
            Ok(DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            })
        );
        assert_eq!(
            session.expose_unix_socket("/run/hack-local/docker.sock", 2375, 0o600),
            Ok(SocketReady {
                guest_path: "/run/hack-local/docker.sock".into(),
                mode: 0o600,
            })
        );
        assert_eq!(
            session.mount_unix_socket("/run/hack-local/host.sock", 5000, 0o660),
            Ok(SocketReady {
                guest_path: "/run/hack-local/host.sock".into(),
                mode: 0o660,
            })
        );
        assert_eq!(session.remove_socket("/run/hack-local/host.sock"), Ok(()));
        assert_eq!(
            session.invalidate_paths("workspace", vec!["src/lib.rs".into()]),
            Ok(1)
        );
        server.join().unwrap();
    }

    // 2. Peer without CAP_BOOTSTRAP/CAP_DAEMON/CAP_SOCKETS/CAP_FS_NOTIFY: all gated locally.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_MEMORY | CAP_POWER);
            // Only List arrives on channel 1 because all unnegotiated calls fail locally.
            let frame = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(frame.channel, 1);
            assert_eq!(frame.message, Request::List {});
            write_frame(&mut guest, 1, true, &Response::Handles { handles: vec![] }).unwrap();
        });
        let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert!(!session.has_capability(CAP_BOOTSTRAP));
        assert!(!session.has_capability(CAP_DAEMON));
        assert!(!session.has_capability(CAP_SOCKETS));
        assert!(!session.has_capability(CAP_FS_NOTIFY));

        assert_eq!(
            session.configure_mount("tag", "/mnt/x", true),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.configure_network(1500, vec![], vec![]),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.enable_rosetta("/mnt/rosetta/rosetta"),
            Err(Error::Invalid)
        );
        assert_eq!(session.verify_owner("tok"), Err(Error::Invalid));
        assert_eq!(
            session.daemon_start(DaemonKind::Dockerd, "/run/d.sock", "/var/lib/d", vec![]),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.daemon_status(DaemonKind::Containerd),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.daemon_quiesce(DaemonKind::Buildkitd, 1000),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.expose_unix_socket("/run/d.sock", 2375, 0o600),
            Err(Error::Invalid)
        );
        assert_eq!(
            session.mount_unix_socket("/run/h.sock", 5000, 0o600),
            Err(Error::Invalid)
        );
        assert_eq!(session.remove_socket("/run/h.sock"), Err(Error::Invalid));
        assert_eq!(
            session.invalidate_paths("work", vec!["a".into()]),
            Err(Error::Invalid)
        );

        assert_eq!(
            session.execute(&Request::List {}),
            Ok(Response::Handles { handles: vec![] })
        );
        server.join().unwrap();
    }
}

#[test]
fn persistent_container_and_tcp_forward_session_methods() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_PERSIST, ContainerSummary,
        client::{
            ContainerExecResult, ContainerExecSpec, ContainerFreezeResult, ContainerStartSpec,
            ContainerStarted, ContainerStopKeepStateOutcome, ContainerStopped, ContainerThawResult,
            TcpForwardStarted, TcpForwardStopped,
        },
    };

    let (host, mut guest) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || {
        welcome_with_caps(
            &mut guest,
            2,
            CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_SOCKETS,
        );

        let f1 = read_frame::<Request>(&mut guest).unwrap();
        assert!(matches!(f1.message, Request::ContainerStart { .. }));
        write_frame(
            &mut guest,
            f1.channel,
            true,
            &Response::ContainerStarted {
                id: "web".into(),
                pid: 100,
                erofs_mount_us: 200,
                overlay_mount_us: 150,
                start_us: 900,
            },
        )
        .unwrap();

        let f2 = read_frame::<Request>(&mut guest).unwrap();
        assert!(matches!(f2.message, Request::ContainerExec { .. }));
        write_frame(
            &mut guest,
            f2.channel,
            true,
            &Response::ContainerExecResult {
                exit_code: 0,
                stdout: b"exec-setns-ok\n".to_vec(),
                stderr: Vec::new(),
                exec_us: 400,
            },
        )
        .unwrap();

        let f3 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(f3.message, Request::ContainerPs {});
        write_frame(
            &mut guest,
            f3.channel,
            true,
            &Response::ContainerPsResult {
                containers: vec![ContainerSummary {
                    id: "web".into(),
                    pid: 100,
                    state: "running".into(),
                    exit_code: 0,
                    memory_current_bytes: 8_388_608,
                }],
            },
        )
        .unwrap();

        let f4 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(f4.message, Request::ContainerFreeze { id: "web".into() });
        write_frame(
            &mut guest,
            f4.channel,
            true,
            &Response::ContainerFreezeResult {
                id: "web".into(),
                frozen: true,
                elapsed_us: 250,
            },
        )
        .unwrap();

        let f5 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(f5.message, Request::ContainerThaw { id: "web".into() });
        write_frame(
            &mut guest,
            f5.channel,
            true,
            &Response::ContainerThawResult {
                id: "web".into(),
                frozen: false,
                elapsed_us: 180,
            },
        )
        .unwrap();

        let f6 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(
            f6.message,
            Request::TcpForwardStart {
                vsock_port: 8080,
                guest_port: 8080,
            }
        );
        write_frame(
            &mut guest,
            f6.channel,
            true,
            &Response::TcpForwardStarted {
                vsock_port: 8080,
                guest_port: 8080,
                active: true,
            },
        )
        .unwrap();

        let f7 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(f7.message, Request::TcpForwardStop { vsock_port: 8080 });
        write_frame(
            &mut guest,
            f7.channel,
            true,
            &Response::TcpForwardStopped {
                vsock_port: 8080,
                stopped: true,
            },
        )
        .unwrap();

        let f8 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(
            f8.message,
            Request::ContainerStopKeepState {
                id: "web".into(),
                grace_ms: 500,
            }
        );
        write_frame(
            &mut guest,
            f8.channel,
            true,
            &Response::ContainerStopped {
                id: "web".into(),
                exit_code: 0,
                stop_us: 450,
            },
        )
        .unwrap();

        let f8b = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(
            f8b.message,
            Request::ContainerStopKeepState {
                id: "absent".into(),
                grace_ms: 0,
            }
        );
        write_frame(&mut guest, f8b.channel, true, &Response::Absent {}).unwrap();

        let f8c = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(
            f8c.message,
            Request::ContainerStopKeepState {
                id: "busy".into(),
                grace_ms: 0,
            }
        );
        write_frame(&mut guest, f8c.channel, true, &Response::Conflict {}).unwrap();

        let f9 = read_frame::<Request>(&mut guest).unwrap();
        assert_eq!(
            f9.message,
            Request::ContainerStop {
                id: "web".into(),
                grace_ms: 1000,
            }
        );
        write_frame(
            &mut guest,
            f9.channel,
            true,
            &Response::ContainerStopped {
                id: "web".into(),
                exit_code: 0,
                stop_us: 750,
            },
        )
        .unwrap();
    });

    let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
    assert_eq!(
        session.container_start(ContainerStartSpec {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 256,
        }),
        Ok(ContainerStarted {
            id: "web".into(),
            pid: 100,
            erofs_mount_us: 200,
            overlay_mount_us: 150,
            start_us: 900,
        })
    );
    assert_eq!(
        session.container_exec(ContainerExecSpec {
            id: "web".into(),
            argv: vec!["/bin/sh".into(), "-c".into(), "echo exec-setns-ok".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 5_000,
            max_output_bytes: 16_384,
        }),
        Ok(ContainerExecResult {
            exit_code: 0,
            stdout: b"exec-setns-ok\n".to_vec(),
            stderr: Vec::new(),
            exec_us: 400,
        })
    );
    assert_eq!(
        session.container_ps(),
        Ok(vec![ContainerSummary {
            id: "web".into(),
            pid: 100,
            state: "running".into(),
            exit_code: 0,
            memory_current_bytes: 8_388_608,
        }])
    );
    assert_eq!(
        session.container_freeze("web"),
        Ok(ContainerFreezeResult {
            id: "web".into(),
            frozen: true,
            elapsed_us: 250,
        })
    );
    assert_eq!(
        session.container_thaw("web"),
        Ok(ContainerThawResult {
            id: "web".into(),
            frozen: false,
            elapsed_us: 180,
        })
    );
    assert_eq!(
        session.tcp_forward_start(8080, 8080),
        Ok(TcpForwardStarted {
            vsock_port: 8080,
            guest_port: 8080,
            active: true,
        })
    );
    assert_eq!(
        session.tcp_forward_stop(8080),
        Ok(TcpForwardStopped {
            vsock_port: 8080,
            stopped: true,
        })
    );
    assert_eq!(
        session.container_stop_keep_state("web", 500),
        Ok(ContainerStopKeepStateOutcome::Stopped(ContainerStopped {
            id: "web".into(),
            exit_code: 0,
            stop_us: 450,
        }))
    );
    assert_eq!(
        session.container_stop_keep_state("absent", 0),
        Ok(ContainerStopKeepStateOutcome::Absent)
    );
    assert_eq!(
        session.container_stop_keep_state("busy", 0),
        Ok(ContainerStopKeepStateOutcome::Conflict)
    );
    assert_eq!(
        session.container_stop("web", 1000),
        Ok(ContainerStopped {
            id: "web".into(),
            exit_code: 0,
            stop_us: 750,
        })
    );
    // Verify local refusal of port 5000 before sending.
    assert_eq!(session.tcp_forward_start(5000, 80), Err(Error::Invalid));
    assert_eq!(session.tcp_forward_stop(5000), Err(Error::Invalid));
    server.join().unwrap();

    // Verify ContainerStopKeepState is refused locally when peer negotiated CAP_CONTAINER
    // without CAP_CONTAINER_PERSIST.
    let (host_no_persist, mut guest_no_persist) = UnixStream::pair().unwrap();
    let no_persist_server = thread::spawn(move || {
        welcome_with_caps(&mut guest_no_persist, 2, CAP_CONTAINER);
    });
    let mut no_persist_session =
        Session::negotiate(&host_no_persist, Duration::from_secs(2)).unwrap();
    assert_eq!(
        no_persist_session.container_stop_keep_state("web", 500),
        Err(Error::Invalid)
    );
    no_persist_server.join().unwrap();
}

#[test]
fn negotiate_rejects_v1_welcome_with_v2_capabilities_and_invalid_max_frame() {
    // 1. v1 Welcome carrying a v2 capability bit must be rejected even though the client offered it.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 1, CAP_MEMORY);
        });
        assert_eq!(
            Session::negotiate(&host, Duration::from_secs(2)).err(),
            Some(Error::Invalid)
        );
        server.join().unwrap();
    }

    // Helper to synthesize a raw Welcome frame with an arbitrary max_frame u32 value.
    let send_raw_welcome = |mut guest: UnixStream, max_frame: u32| {
        let _ = read_frame::<Request>(&mut guest).unwrap();
        let mut body = Vec::new();
        // Header: channel 0 (u32), flags END=1 (u8), opcode Welcome=1 (u16).
        body.extend_from_slice(&0u32.to_be_bytes());
        body.push(1u8);
        body.extend_from_slice(&1u16.to_be_bytes());
        // Welcome fields: version=2, capabilities=CAP_MEMORY, max_frame, max_jobs=16, retention=65536, boot, incarnation.
        body.extend_from_slice(&2u16.to_be_bytes());
        body.extend_from_slice(&CAP_MEMORY.to_be_bytes());
        body.extend_from_slice(&max_frame.to_be_bytes());
        body.extend_from_slice(&16u16.to_be_bytes());
        body.extend_from_slice(&65536u32.to_be_bytes());
        body.extend_from_slice(&(UUID.len() as u16).to_be_bytes());
        body.extend_from_slice(UUID.as_bytes());
        body.extend_from_slice(&(UUID.len() as u16).to_be_bytes());
        body.extend_from_slice(UUID.as_bytes());
        guest.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
        guest.write_all(&body).unwrap();
    };

    // 2. max_frame below MIN_USABLE_FRAME is rejected.
    {
        let (host, guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || send_raw_welcome(guest, 64));
        assert_eq!(
            Session::negotiate(&host, Duration::from_secs(2)).err(),
            Some(Error::Invalid)
        );
        server.join().unwrap();
    }

    // 3. max_frame above MAX_FRAME is rejected.
    {
        let (host, guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            send_raw_welcome(guest, (hack_vm_protocol::MAX_FRAME as u32) + 1)
        });
        assert_eq!(
            Session::negotiate(&host, Duration::from_secs(2)).err(),
            Some(Error::Invalid)
        );
        server.join().unwrap();
    }
}

#[test]
fn container_start_gen_and_wait_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_WAIT,
        client::{ContainerStartSpec, ContainerStartedGen, ContainerWaitOutcome},
    };

    // 1. Without CAP_CONTAINER_WAIT, both methods fail locally with Error::Invalid before sending.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_CONTAINER);
            // Expect clean close without receiving unnegotiated requests.
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_gen(ContainerStartSpec {
                id: "init".into(),
                erofs_devices: vec!["/dev/vdb".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 0,
            }),
            Err(Error::Invalid)
        );
        assert_eq!(s.container_wait("init", 1, 100), Err(Error::Invalid));
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // 2. With CAP_CONTAINER | CAP_CONTAINER_WAIT, typed outcomes roundtrip and mismatched
    //    generation replies are rejected as Error::Invalid.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_CONTAINER | CAP_CONTAINER_WAIT);

            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert!(matches!(f1.message, Request::ContainerStartGen { .. }));
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "init".into(),
                    pid: 512,
                    generation: 3,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();

            let f2 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                f2.message,
                Request::ContainerWait {
                    id: "init".into(),
                    generation: 3,
                    timeout_ms: 500,
                }
            );
            write_frame(
                &mut guest,
                f2.channel,
                true,
                &Response::ContainerWaitResult {
                    id: "init".into(),
                    generation: 3,
                    exited: true,
                    exit_code: 0,
                    wait_us: 45,
                },
            )
            .unwrap();

            let f3 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(&mut guest, f3.channel, true, &Response::Conflict {}).unwrap();

            let f4 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(&mut guest, f4.channel, true, &Response::Full {}).unwrap();

            // Mismatched generation in response must be rejected by client.
            let f5 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f5.channel,
                true,
                &Response::ContainerWaitResult {
                    id: "init".into(),
                    generation: 99,
                    exited: true,
                    exit_code: 0,
                    wait_us: 10,
                },
            )
            .unwrap();

            // Mismatched ID in ContainerStartedGen must be rejected by client.
            let f6 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f6.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "other-svc".into(),
                    pid: 513,
                    generation: 4,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();

            // Zero PID in ContainerStartedGen must be rejected by client.
            let f7 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f7.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "init".into(),
                    pid: 0,
                    generation: 5,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();
        });

        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        let started = s
            .container_start_gen(ContainerStartSpec {
                id: "init".into(),
                erofs_devices: vec!["/dev/vdb".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 0,
            })
            .unwrap();
        assert_eq!(
            started,
            ContainerStartedGen {
                id: "init".into(),
                pid: 512,
                generation: 3,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            }
        );
        assert_eq!(
            s.container_wait("init", 3, 500).unwrap(),
            ContainerWaitOutcome::Exited {
                id: "init".into(),
                generation: 3,
                exit_code: 0,
                wait_us: 45,
            }
        );
        assert_eq!(
            s.container_wait("init", 2, 500).unwrap(),
            ContainerWaitOutcome::Conflict
        );
        assert_eq!(
            s.container_wait("init", 3, 500).unwrap(),
            ContainerWaitOutcome::Full
        );
        assert_eq!(s.container_wait("init", 3, 500), Err(Error::Invalid));
        assert_eq!(
            s.container_start_gen(ContainerStartSpec {
                id: "init".into(),
                erofs_devices: vec!["/dev/vdb".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 0,
            }),
            Err(Error::Invalid)
        );
        assert_eq!(
            s.container_start_gen(ContainerStartSpec {
                id: "init".into(),
                erofs_devices: vec!["/dev/vdb".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 0,
            }),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}

#[test]
fn stop_report_checks_the_target_and_requires_a_plausible_guest_measurement() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_STOP_REPORT, CAP_CONTAINER_STOP_SIGNAL, ContainerStopSignal,
    };
    let (host, mut guest) = UnixStream::pair().unwrap();
    let cases = [
        (2_000, Some(2_001), Some(2_001)),
        (2_000, None, None),
        (0, Some(1), None),
        (2_000, Some(1_999), None),
        (2_000, Some(2_501), None),
    ];
    let server = thread::spawn(move || {
        welcome_with_caps(
            &mut guest,
            2,
            CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL | CAP_CONTAINER_STOP_REPORT,
        );
        for (grace_ms, kill_timeout_ms, _) in cases {
            let frame = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                frame.message,
                Request::ContainerStopReport {
                    id: "pg".into(),
                    grace_ms,
                    signal: ContainerStopSignal::Int,
                }
            );
            write_frame(
                &mut guest,
                frame.channel,
                true,
                &Response::ContainerStopReported {
                    id: "pg".into(),
                    exit_code: 137,
                    stop_us: 2_500_000,
                    kill_timeout_ms,
                },
            )
            .unwrap();
        }
        let frame = read_frame::<Request>(&mut guest).unwrap();
        write_frame(
            &mut guest,
            frame.channel,
            true,
            &Response::ContainerStopReported {
                id: "other".into(),
                exit_code: 137,
                stop_us: 2_500_000,
                kill_timeout_ms: Some(2_002),
            },
        )
        .unwrap();
    });
    let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
    for (grace_ms, _, expected) in cases {
        let result = session
            .container_stop_report("pg", grace_ms, ContainerStopSignal::Int)
            .unwrap();
        assert_eq!(result.stopped.exit_code, 137);
        assert_eq!(result.kill_timeout_ms, expected);
    }
    assert_eq!(
        session.container_stop_report("pg", 2_000, ContainerStopSignal::Int),
        Err(Error::Invalid)
    );
    server.join().unwrap();
}

#[test]
fn container_stop_with_signal_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_PERSIST, CAP_CONTAINER_STOP_SIGNAL, ContainerStopSignal,
        client::{ContainerStopKeepStateOutcome, ContainerStopped},
    };

    // 1. Without CAP_CONTAINER_STOP_SIGNAL, both methods fail locally before sending.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_CONTAINER | CAP_CONTAINER_PERSIST);
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_stop_with_signal("pg", 1_000, ContainerStopSignal::Int),
            Err(Error::Invalid)
        );
        assert_eq!(
            s.container_stop_keep_state_with_signal("pg", 1_000, ContainerStopSignal::Int),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // 2. With CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL (no PERSIST), stop succeeds while
    //    keep-state stop fails locally before sending.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL);
            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                f1.message,
                Request::ContainerStopWithSignal {
                    id: "pg".into(),
                    grace_ms: 2_000,
                    signal: ContainerStopSignal::Int,
                }
            );
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerStopped {
                    id: "pg".into(),
                    exit_code: 0,
                    stop_us: 120,
                },
            )
            .unwrap();
            // Mismatched response id must be rejected.
            let f2 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f2.channel,
                true,
                &Response::ContainerStopped {
                    id: "other".into(),
                    exit_code: 0,
                    stop_us: 10,
                },
            )
            .unwrap();
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_stop_report("pg", 2_000, ContainerStopSignal::Int),
            Err(Error::Invalid)
        );
        assert_eq!(
            s.container_stop_keep_state_with_signal("pg", 1_000, ContainerStopSignal::Int),
            Err(Error::Invalid)
        );
        assert_eq!(
            s.container_stop_with_signal("pg", 2_000, ContainerStopSignal::Int),
            Ok(ContainerStopped {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 120,
            })
        );
        assert_eq!(
            s.container_stop_with_signal("pg", 2_000, ContainerStopSignal::Int),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // 3. With CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL, keep-state
    //    roundtrips Stopped/Absent/Conflict and rejects mismatched response id.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL,
            );
            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert_eq!(
                f1.message,
                Request::ContainerStopKeepStateWithSignal {
                    id: "pg".into(),
                    grace_ms: 3_000,
                    signal: ContainerStopSignal::Int,
                }
            );
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerStopped {
                    id: "pg".into(),
                    exit_code: 0,
                    stop_us: 80,
                },
            )
            .unwrap();
            let f2 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(&mut guest, f2.channel, true, &Response::Absent {}).unwrap();
            let f3 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(&mut guest, f3.channel, true, &Response::Conflict {}).unwrap();
            let f4 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f4.channel,
                true,
                &Response::ContainerStopped {
                    id: "wrong".into(),
                    exit_code: 0,
                    stop_us: 10,
                },
            )
            .unwrap();
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_stop_keep_state_with_signal("pg", 3_000, ContainerStopSignal::Int),
            Ok(ContainerStopKeepStateOutcome::Stopped(ContainerStopped {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 80,
            }))
        );
        assert_eq!(
            s.container_stop_keep_state_with_signal("pg", 3_000, ContainerStopSignal::Int),
            Ok(ContainerStopKeepStateOutcome::Absent)
        );
        assert_eq!(
            s.container_stop_keep_state_with_signal("pg", 3_000, ContainerStopSignal::Int),
            Ok(ContainerStopKeepStateOutcome::Conflict)
        );
        assert_eq!(
            s.container_stop_keep_state_with_signal("pg", 3_000, ContainerStopSignal::Int),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}

#[test]
fn container_wait_ready_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_WAIT, CAP_CONTAINER_WAIT_READY,
        client::{ContainerWaitReadyOutcome, ContainerWaitReadySpec},
    };

    let sample_spec = || ContainerWaitReadySpec {
        id: "pg".into(),
        generation: 5,
        argv: vec!["pg_isready".into()],
        env: vec![],
        workdir: "/".into(),
        timeout_ms: 1_000,
        interval_ms: 20,
        probe_timeout_ms: 500,
    };

    // 1. Missing CAP_CONTAINER_WAIT_READY or CAP_CONTAINER_WAIT fails locally before sending.
    for caps in [
        CAP_CONTAINER | CAP_CONTAINER_WAIT,
        CAP_CONTAINER | CAP_CONTAINER_WAIT_READY,
    ] {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, caps);
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(s.container_wait_ready(sample_spec()), Err(Error::Invalid));
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // 2. With all 3 bits, typed outcomes roundtrip and mismatched/impossible replies are rejected.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY,
            );
            let replies = [
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 5,
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 2,
                    wait_us: 30_000,
                },
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 5,
                    ready: false,
                    container_exited: false,
                    exit_code: 1,
                    attempts: 4,
                    wait_us: 100_000,
                },
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 5,
                    ready: false,
                    container_exited: true,
                    exit_code: 137,
                    attempts: 1,
                    wait_us: 5_000,
                },
                Response::Absent {},
                Response::Conflict {},
                Response::Full {},
                Response::Unknown {},
                // Mismatched id -> Error::Invalid
                Response::ContainerWaitReadyResult {
                    id: "other".into(),
                    generation: 5,
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 1,
                    wait_us: 10,
                },
                // Mismatched generation -> Error::Invalid
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 6,
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 1,
                    wait_us: 10,
                },
                // Impossible state (ready && container_exited) -> Error::Invalid
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 5,
                    ready: true,
                    container_exited: true,
                    exit_code: 0,
                    attempts: 1,
                    wait_us: 10,
                },
                // Contradictory ready=true with non-zero exit_code -> Error::Invalid
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 5,
                    ready: true,
                    container_exited: false,
                    exit_code: 1,
                    attempts: 1,
                    wait_us: 10,
                },
                // Contradictory ready=true with zero attempts -> Error::Invalid
                Response::ContainerWaitReadyResult {
                    id: "pg".into(),
                    generation: 5,
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 0,
                    wait_us: 10,
                },
            ];
            for rep in replies {
                let f = read_frame::<Request>(&mut guest).unwrap();
                write_frame(&mut guest, f.channel, true, &rep).unwrap();
            }
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::Ready {
                attempts: 2,
                wait_us: 30_000,
            })
        );
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::TimedOut {
                last_exit_code: 1,
                attempts: 4,
                wait_us: 100_000,
            })
        );
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::ContainerExited {
                exit_code: 137,
                attempts: 1,
                wait_us: 5_000,
            })
        );
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::Absent)
        );
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::Conflict)
        );
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::Full)
        );
        assert_eq!(
            s.container_wait_ready(sample_spec()),
            Ok(ContainerWaitReadyOutcome::Unknown)
        );
        assert_eq!(s.container_wait_ready(sample_spec()), Err(Error::Invalid));
        assert_eq!(s.container_wait_ready(sample_spec()), Err(Error::Invalid));
        assert_eq!(s.container_wait_ready(sample_spec()), Err(Error::Invalid));
        assert_eq!(s.container_wait_ready(sample_spec()), Err(Error::Invalid));
        assert_eq!(s.container_wait_ready(sample_spec()), Err(Error::Invalid));
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}

#[test]
fn container_start_init_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_INIT, CAP_CONTAINER_WAIT,
        client::{ContainerStartSpec, ContainerStartedGen},
    };

    let sample_spec = || ContainerStartSpec {
        id: "web".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["/usr/local/bin/bun".into(), "server.ts".into()],
        env: vec![],
        workdir: "/".into(),
        memory_max_mib: 256,
    };

    // 1. Missing any of CAP_CONTAINER, CAP_CONTAINER_WAIT, CAP_CONTAINER_INIT fails locally.
    for caps in [
        CAP_CONTAINER | CAP_CONTAINER_WAIT,
        CAP_CONTAINER | CAP_CONTAINER_INIT,
    ] {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, caps);
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_init(sample_spec(), true),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // 2. With all 3 bits, ContainerStartInit roundtrips and validates echoed id/pid/generation.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT,
            );
            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert!(matches!(
                f1.message,
                Request::ContainerStartInit { init: true, .. }
            ));
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "web".into(),
                    pid: 42,
                    generation: 7,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();

            // Mismatched id -> Error::Invalid
            let f2 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f2.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "other".into(),
                    pid: 42,
                    generation: 7,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();

            // Zero pid -> Error::Invalid
            let f3 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f3.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "web".into(),
                    pid: 0,
                    generation: 7,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_init(sample_spec(), true),
            Ok(ContainerStartedGen {
                id: "web".into(),
                pid: 42,
                generation: 7,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            })
        );
        assert_eq!(
            s.container_start_init(sample_spec(), false),
            Err(Error::Invalid)
        );
        assert_eq!(
            s.container_start_init(sample_spec(), true),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}

#[test]
fn container_start_with_mounts_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_INIT, CAP_CONTAINER_MOUNTS, CAP_CONTAINER_WAIT,
        ContainerBindMount,
        client::{ContainerStartSpec, ContainerStartedGen},
    };

    let sample_spec = || ContainerStartSpec {
        id: "web".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["/usr/local/bin/bun".into(), "server.ts".into()],
        env: vec![],
        workdir: "/app".into(),
        memory_max_mib: 256,
    };
    let sample_mounts = || {
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/app".into(),
            readonly: true,
        }]
    };

    // 1. Missing CAP_CONTAINER_MOUNTS fails locally; missing CAP_CONTAINER_INIT fails when init=true
    //    but succeeds when init=false.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT,
            );
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_with_mounts(sample_spec(), false, sample_mounts()),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS,
            );
            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert!(matches!(
                f1.message,
                Request::ContainerStartWithMounts { init: false, .. }
            ));
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "web".into(),
                    pid: 55,
                    generation: 3,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_with_mounts(sample_spec(), false, sample_mounts()),
            Ok(ContainerStartedGen {
                id: "web".into(),
                pid: 55,
                generation: 3,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            })
        );
        assert_eq!(
            s.container_start_with_mounts(sample_spec(), true, sample_mounts()),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}

#[test]
fn container_start_v2_and_logs_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_CONFIG, CAP_CONTAINER_LOGS, CAP_CONTAINER_WAIT,
        client::{ContainerLogs, ContainerStartSpec, ContainerStartedGen},
    };

    let sample_spec = || ContainerStartSpec {
        id: "db".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["postgres".into()],
        env: vec![],
        workdir: "/tmp".into(),
        memory_max_mib: 256,
    };

    // Missing CAP_CONTAINER_CONFIG or CAP_CONTAINER_LOGS fails locally before sending.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_CONTAINER | CAP_CONTAINER_WAIT);
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_v2(
                sample_spec(),
                false,
                vec![],
                Some("70:70".into()),
                vec!["db".into()]
            ),
            Err(Error::Invalid)
        );
        assert_eq!(s.container_logs("db", 50, 4096), Err(Error::Invalid));
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // With CAP_CONTAINER_CONFIG + CAP_CONTAINER_LOGS negotiated, both roundtrip + handle Absent/mismatch.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG | CAP_CONTAINER_LOGS,
            );
            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert!(matches!(f1.message, Request::ContainerStartV2 { .. }));
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerStartedGen {
                    id: "db".into(),
                    pid: 88,
                    generation: 4,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                },
            )
            .unwrap();
            let f2 = read_frame::<Request>(&mut guest).unwrap();
            assert!(matches!(f2.message, Request::ContainerLogs { .. }));
            write_frame(
                &mut guest,
                f2.channel,
                true,
                &Response::ContainerLogsResult {
                    id: "db".into(),
                    stdout: b"hello\n".to_vec(),
                    stderr: b"warn\n".to_vec(),
                    stdout_truncated: false,
                    stderr_truncated: true,
                    stdout_dropped_bytes: 0,
                    stderr_dropped_bytes: 128,
                },
            )
            .unwrap();
            let f3 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(&mut guest, f3.channel, true, &Response::Absent {}).unwrap();
            let f4 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f4.channel,
                true,
                &Response::ContainerLogsResult {
                    id: "wrong".into(),
                    stdout: vec![],
                    stderr: vec![],
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_dropped_bytes: 0,
                    stderr_dropped_bytes: 0,
                },
            )
            .unwrap();
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_start_v2(
                sample_spec(),
                false,
                vec![],
                Some("postgres".into()),
                vec!["db".into(), "web".into()]
            ),
            Ok(ContainerStartedGen {
                id: "db".into(),
                pid: 88,
                generation: 4,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            })
        );
        assert_eq!(
            s.container_logs("db", 50, 4096),
            Ok(Some(ContainerLogs {
                id: "db".into(),
                stdout: b"hello\n".to_vec(),
                stderr: b"warn\n".to_vec(),
                stdout_truncated: false,
                stderr_truncated: true,
                stdout_dropped_bytes: 0,
                stderr_dropped_bytes: 128,
            }))
        );
        assert_eq!(s.container_logs("missing", 50, 4096), Ok(None));
        assert_eq!(s.container_logs("db", 50, 4096), Err(Error::Invalid));
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}

#[test]
fn container_health_probe_session_gating_and_reply_validation() {
    use hack_vm_protocol::{
        CAP_CONTAINER, CAP_CONTAINER_HEALTH_TIMING, CAP_CONTAINER_WAIT,
        client::{ContainerHealthProbeOutcome, ContainerHealthProbeSpec},
    };

    let sample_probe = || ContainerHealthProbeSpec {
        id: "db".into(),
        generation: 3,
        argv: vec!["pg_isready".into()],
        env: vec![],
        workdir: "/".into(),
        timeout_ms: 13_000,
    };

    // Missing CAP_CONTAINER_HEALTH_TIMING fails locally before sending.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(&mut guest, 2, CAP_CONTAINER | CAP_CONTAINER_WAIT);
            assert_eq!(read_frame::<Request>(&mut guest).err(), Some(Error::Closed));
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_health_probe(sample_probe()),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }

    // With capability negotiated, validate completed, timed_out, container_exited, Conflict/Absent,
    // and reject mismatched generation or contradictory flags.
    {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            welcome_with_caps(
                &mut guest,
                2,
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING,
            );
            let f1 = read_frame::<Request>(&mut guest).unwrap();
            assert!(matches!(f1.message, Request::ContainerHealthProbe { .. }));
            write_frame(
                &mut guest,
                f1.channel,
                true,
                &Response::ContainerHealthProbeResult {
                    id: "db".into(),
                    generation: 3,
                    exit_code: 124,
                    timed_out: false,
                    container_exited: false,
                    exec_us: 150,
                },
            )
            .unwrap();
            let f2 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f2.channel,
                true,
                &Response::ContainerHealthProbeResult {
                    id: "db".into(),
                    generation: 3,
                    exit_code: 124,
                    timed_out: true,
                    container_exited: false,
                    exec_us: 13_000_000,
                },
            )
            .unwrap();
            let f3 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f3.channel,
                true,
                &Response::ContainerHealthProbeResult {
                    id: "db".into(),
                    generation: 3,
                    exit_code: 137,
                    timed_out: false,
                    container_exited: true,
                    exec_us: 80,
                },
            )
            .unwrap();
            let f4 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(&mut guest, f4.channel, true, &Response::Conflict {}).unwrap();
            // Contradictory timed_out + container_exited must be rejected as Invalid.
            let f5 = read_frame::<Request>(&mut guest).unwrap();
            write_frame(
                &mut guest,
                f5.channel,
                true,
                &Response::ContainerHealthProbeResult {
                    id: "db".into(),
                    generation: 3,
                    exit_code: 124,
                    timed_out: true,
                    container_exited: true,
                    exec_us: 10,
                },
            )
            .unwrap();
        });
        let mut s = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(
            s.container_health_probe(sample_probe()),
            Ok(ContainerHealthProbeOutcome::Completed {
                exit_code: 124,
                timed_out: false,
                exec_us: 150,
            })
        );
        assert_eq!(
            s.container_health_probe(sample_probe()),
            Ok(ContainerHealthProbeOutcome::Completed {
                exit_code: 124,
                timed_out: true,
                exec_us: 13_000_000,
            })
        );
        assert_eq!(
            s.container_health_probe(sample_probe()),
            Ok(ContainerHealthProbeOutcome::ContainerExited {
                exit_code: 137,
                exec_us: 80,
            })
        );
        assert_eq!(
            s.container_health_probe(sample_probe()),
            Ok(ContainerHealthProbeOutcome::Conflict)
        );
        assert_eq!(
            s.container_health_probe(sample_probe()),
            Err(Error::Invalid)
        );
        drop(s);
        drop(host);
        server.join().unwrap();
    }
}
