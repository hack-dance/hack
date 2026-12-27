use hack_vm_protocol::*;
const UUID: &str = "12345678-0000-4000-a000-000000000001";

fn check<T: Message + PartialEq>(value: T) {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, 7, true, &value).unwrap();
    assert!(read_frame::<T>(&bytes[..]).unwrap().message == value);
    for end in 0..bytes.len() {
        assert!(read_frame::<T>(&bytes[..end]).is_err());
        if end >= 4 {
            let mut shorter = bytes[..end].to_vec();
            shorter[..4].copy_from_slice(&((end - 4) as u32).to_be_bytes());
            assert!(read_frame::<T>(&shorter[..]).is_err());
        }
    }
}

fn handle() -> Handle {
    Handle {
        boot: UUID.into(),
        incarnation: UUID.into(),
        id: "a".repeat(32),
    }
}

#[test]
fn requests_and_replies() {
    use Request::*;
    check(Hello {
        min: 1,
        max: 2,
        capabilities: 0,
    });
    check(Facts {});
    check(List {});
    check(Start {
        handle: handle(),
        argv: vec!["true".into()],
        env: vec![("K".into(), "V".into())],
        cwd: "/".into(),
        stdin: vec![0, 255],
    });
    check(Inspect { handle: handle() });
    for signal in [
        hack_vm_protocol::Signal::Interrupt,
        hack_vm_protocol::Signal::Terminate,
        hack_vm_protocol::Signal::Kill,
    ] {
        check(Signal {
            handle: handle(),
            signal,
        });
    }
    for stream in [Stream::Stdout, Stream::Stderr] {
        check(Output {
            handle: handle(),
            stream,
            offset: u64::MAX,
        });
    }
    check(Release { handle: handle() });
    check(MemoryStats {});
    for drop_caches in 0..=3 {
        check(MemoryReclaim {
            sync_first: drop_caches % 2 == 1,
            drop_caches,
            compact: drop_caches >= 2,
        });
    }
    check(Shutdown { sync_first: true });
    check(Shutdown { sync_first: false });
    check(SyncClock {
        host_unix_ns: 1_765_432_109_876_543_210,
    });
    for reply in [
        Response::Welcome {
            version: 1,
            capabilities: 0,
            max_frame: 65536,
            max_jobs: 16,
            output_retention: 65536,
            boot: UUID.into(),
            incarnation: UUID.into(),
        },
        Response::Welcome {
            version: 2,
            capabilities: CAP_MEMORY | CAP_POWER,
            max_frame: 65536,
            max_jobs: 16,
            output_retention: 65536,
            boot: UUID.into(),
            incarnation: UUID.into(),
        },
        Response::Facts {
            arch: "arch".into(),
            kernel: "kernel".into(),
            agent_version: "1".into(),
            unix_ms: 3,
            boot: UUID.into(),
            incarnation: UUID.into(),
        },
        Response::Absent {},
        Response::Running {},
        Response::SpawnFailed {},
        Response::Released {},
        Response::Exited { code: 37 },
        Response::Signaled { signal: 15 },
        Response::Output {
            start_offset: 0,
            bytes: vec![0, 255],
            eof: true,
            truncated: false,
        },
        Response::Ack {},
        Response::Unknown {},
        Response::Conflict {},
        Response::Full {},
        Response::Invalid {},
        Response::Handles {
            handles: vec![handle()],
        },
        Response::MemoryStats {
            total_kib: 16_384_000,
            available_kib: 12_288_000,
            free_kib: 8_192_000,
            buffers_kib: 512_000,
            cached_kib: 3_072_000,
            reclaimable_kib: 256_000,
            psi_some_avg10_x100: 1_234,
            psi_full_avg10_x100: 10_000,
        },
        Response::MemoryReclaimed {
            reclaimed_kib: 1_048_576,
            available_after_kib: 13_336_576,
        },
        Response::ShuttingDown {},
        Response::ClockSynced {
            guest_unix_ns: 1_765_432_109_876_543_210,
        },
    ] {
        check(reply);
    }
}

fn start() -> Request {
    Request::Start {
        handle: handle(),
        argv: vec!["cmd".into()],
        env: vec![],
        cwd: "/".into(),
        stdin: vec![],
    }
}
fn encoded(v: &impl Message) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, 7, true, v).unwrap();
    out
}
fn bad_body(body: &[u8]) {
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(body);
    assert!(read_frame::<Request>(&frame[..]).is_err());
}
#[test]
fn malformed_payloads_and_versions() {
    for body in [
        b"".as_slice(),
        &[1, 255],
        &[2, 2],
        &[1, 2, 1, 2],
        &[1, 1, 0, 1, 0, 1, 0, 1],
    ] {
        bad_body(body);
    }
    let mut bytes = encoded(&start());
    let pos = bytes.windows(3).position(|w| w == b"cmd").unwrap();
    bytes[pos] = 255;
    assert!(read_frame::<Request>(&bytes[..]).is_err());
    for size in [0, 65537, u32::MAX] {
        assert_eq!(
            read_frame::<Request>(&size.to_be_bytes()[..]),
            Err(Error::Size)
        );
    }
    for (local, peer, want) in [
        ((1, 1), (1, 2), Some(1)),
        ((1, 2), (1, 1), Some(1)),
        ((1, 2), (2, 2), Some(2)),
        ((2, 2), (1, 1), None),
        ((1, 1), (2, 2), None),
        ((2, 1), (1, 2), None),
    ] {
        assert_eq!(common_version(local, peer), want);
    }
}
#[test]
fn limit_checks_apply_before_writing() {
    fn refuses(edit: impl FnOnce(&mut Request)) {
        let mut r = start();
        edit(&mut r);
        let mut out = Vec::new();
        assert!(write_frame(&mut out, 7, true, &r).is_err());
        assert!(out.is_empty());
    }
    for n in [0, 129] {
        refuses(|r| {
            if let Request::Start { argv, .. } = r {
                *argv = vec!["x".into(); n]
            }
        });
    }
    refuses(|r| {
        if let Request::Start { argv, .. } = r {
            argv[0] = "a".repeat(4097)
        }
    });
    refuses(|r| {
        if let Request::Start { env, .. } = r {
            *env = vec![("n".into(), "v".into()); 129]
        }
    });
    for bad in [
        vec![("".into(), "".into())],
        vec![("N=".into(), "".into())],
        vec![("N".into(), "a".repeat(4097))],
        vec![("N".repeat(256), "".into())],
        vec![("N".into(), "".into()); 2],
    ] {
        refuses(|r| {
            if let Request::Start { env, .. } = r {
                *env = bad
            }
        });
    }
    refuses(|r| {
        if let Request::Start { handle, .. } = r {
            handle.id = "x".repeat(32)
        }
    });
    refuses(|r| {
        if let Request::Start { handle, .. } = r {
            handle.boot = "b".repeat(37)
        }
    });
    refuses(|r| {
        if let Request::Start { handle, .. } = r {
            handle.incarnation = UUID.to_uppercase()
        }
    });
    refuses(|r| {
        if let Request::Start { stdin, .. } = r {
            *stdin = vec![0; MAX_FRAME]
        }
    });
    let mut max = start();
    if let Request::Start { argv, stdin, .. } = &mut max {
        *argv = vec!["a".repeat(4096); 6];
        *stdin = vec![0; 32769];
    }
    let missing = MAX_FRAME + 4 - encoded(&max).len();
    if let Request::Start { stdin, .. } = &mut max {
        stdin.resize(stdin.len() + missing, 0);
    }
    let wire = encoded(&max);
    assert_eq!(wire.len(), MAX_FRAME + 4);
    assert_eq!(read_frame::<Request>(&wire[..]).unwrap().message, max);
    if let Request::Start { stdin, .. } = &mut max {
        stdin.push(0);
    }
    assert_eq!(write_frame(Vec::new(), 7, true, &max), Err(Error::Size));
}

#[test]
fn wire_fixtures_and_redaction() {
    assert_eq!(
        encoded(&Request::Hello {
            min: 1,
            max: 2,
            capabilities: 0
        }),
        [
            0, 0, 0, 19, 1, 1, 1, 0, 0, 0, 7, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0
        ]
    );
    assert_eq!(
        encoded(&Response::Output {
            start_offset: 0,
            bytes: vec![0, 255],
            eof: true,
            truncated: false
        }),
        [
            0, 0, 0, 21, 2, 9, 1, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 255, 1, 0
        ]
    );
    let mut request = start();
    if let Request::Start { env, .. } = &mut request {
        env.push(("TEST".into(), "redaction-test".into()));
    }
    assert_eq!(format!("{request:?}"), "Start");
    let mut frame = encoded(&request);
    // Keep the outer frame intact while truncating each inner field.
    for end in 4..frame.len() {
        frame[..4].copy_from_slice(&((end - 4) as u32).to_be_bytes());
        assert!(read_frame::<Request>(&frame[..end]).is_err());
    }
}

#[test]
fn invalid_nested_fields_are_refused_on_decode() {
    let mut seed = start();
    if let Request::Start { env, .. } = &mut seed {
        *env = vec![("A".into(), "one".into()), ("B".into(), "two".into())];
    }
    let valid = encoded(&seed);
    let argv_count = 11 + 38 + 38 + 34;
    let env_count = argv_count + 2 + 2 + 3;
    for offset in [argv_count, env_count] {
        let mut frame = valid.clone();
        frame[offset..offset + 2].copy_from_slice(&129_u16.to_be_bytes());
        assert_eq!(read_frame::<Request>(&frame[..]), Err(Error::Size));
    }
    let mut duplicate = valid.clone();
    let pos = duplicate.iter().position(|&x| x == b'B').unwrap();
    duplicate[pos] = b'A';
    assert_eq!(read_frame::<Request>(&duplicate[..]), Err(Error::Invalid));
    let mut bad_id = valid;
    bad_id[argv_count - 1] = b'!';
    assert_eq!(read_frame::<Request>(&bad_id[..]), Err(Error::Invalid));
    let mut signal = encoded(&Request::Signal {
        handle: handle(),
        signal: Signal::Kill,
    });
    *signal.last_mut().unwrap() = 255;
    assert_eq!(read_frame::<Request>(&signal[..]), Err(Error::Invalid));
    let mut frame = encoded(&Response::Output {
        start_offset: 123,
        bytes: vec![],
        eof: true,
        truncated: true,
    });
    *frame.last_mut().unwrap() = 2;
    assert_eq!(read_frame::<Response>(&frame[..]), Err(Error::Invalid));
    frame[6] = 2;
    assert_eq!(read_frame::<Response>(&frame[..]), Err(Error::Invalid));
    for r in [
        Response::Exited { code: 256 },
        Response::Signaled { signal: -1 },
    ] {
        assert_eq!(write_frame(Vec::new(), 1, true, &r), Err(Error::Invalid));
    }
}

#[test]
fn welcome_retention_is_bounded_on_both_sides_of_the_wire() {
    for n in [0, 1, 65536, 65537, u32::MAX] {
        let welcome = |output_retention| Response::Welcome {
            version: 1,
            capabilities: 0,
            max_frame: 65536,
            max_jobs: 16,
            output_retention,
            boot: UUID.into(),
            incarnation: UUID.into(),
        };
        let valid = (1..=65536).contains(&n);
        assert_eq!(write_frame(Vec::new(), 0, true, &welcome(n)).is_ok(), valid);
        let mut frame = encoded(&welcome(1));
        // Prefix, routed header, version, capability mask, frame limit, job limit.
        let offset = 4 + 7 + 2 + 8 + 4 + 2;
        frame[offset..offset + 4].copy_from_slice(&n.to_be_bytes());
        assert_eq!(read_frame::<Response>(&frame[..]).is_ok(), valid);
    }
}

#[test]
fn v2_capabilities_version_negotiation_and_bounds() {
    assert_eq!(VERSION, 2);
    assert_eq!(CAP_BOOTSTRAP, 1 << 0);
    assert_eq!(CAP_DAEMON, 1 << 1);
    assert_eq!(CAP_SOCKETS, 1 << 2);
    assert_eq!(CAP_MEMORY, 1 << 3);
    assert_eq!(CAP_POWER, 1 << 4);
    assert_eq!(CAP_FS_NOTIFY, 1 << 5);

    assert_eq!(negotiate(1, 1), Some(1));
    assert_eq!(negotiate(1, 2), Some(2));
    assert_eq!(negotiate(2, 2), Some(2));
    assert_eq!(negotiate(1, 9), Some(2));
    assert_eq!(negotiate(3, 5), None);

    assert_eq!(Request::List {}.required_capability(), 0);
    assert_eq!(Request::MemoryStats {}.required_capability(), CAP_MEMORY);
    assert_eq!(
        Request::MemoryReclaim {
            sync_first: true,
            drop_caches: 3,
            compact: false,
        }
        .required_capability(),
        CAP_MEMORY
    );
    assert_eq!(
        Request::Shutdown { sync_first: true }.required_capability(),
        CAP_POWER
    );
    assert_eq!(
        Request::SyncClock { host_unix_ns: 1 }.required_capability(),
        CAP_POWER
    );

    // drop_caches must be strictly 0..=3 on both encode and decode.
    for drop_caches in [4u8, 5, 127, 255] {
        let mut out = Vec::new();
        assert_eq!(
            write_frame(
                &mut out,
                7,
                true,
                &Request::MemoryReclaim {
                    sync_first: true,
                    drop_caches,
                    compact: false,
                }
            ),
            Err(Error::Invalid)
        );
        assert!(out.is_empty());

        let mut frame = encoded(&Request::MemoryReclaim {
            sync_first: true,
            drop_caches: 3,
            compact: false,
        });
        // Prefix (4) + header (7) + sync_first (1) -> drop_caches byte at index 12.
        frame[12] = drop_caches;
        assert_eq!(read_frame::<Request>(&frame[..]), Err(Error::Invalid));
    }

    // Invalid Flag bytes in MemoryReclaim and Shutdown are refused on decode.
    let mut reclaim = encoded(&Request::MemoryReclaim {
        sync_first: true,
        drop_caches: 1,
        compact: true,
    });
    reclaim[11] = 2;
    assert_eq!(read_frame::<Request>(&reclaim[..]), Err(Error::Invalid));
    reclaim[11] = 1;
    reclaim[13] = 2;
    assert_eq!(read_frame::<Request>(&reclaim[..]), Err(Error::Invalid));

    let mut shutdown = encoded(&Request::Shutdown { sync_first: true });
    shutdown[11] = 2;
    assert_eq!(read_frame::<Request>(&shutdown[..]), Err(Error::Invalid));

    // PSI fixed-point percentages must be bounded to 0..=10_000 on both sides of the wire.
    for bad_psi in [10_001u32, 100_000, u32::MAX] {
        let stats = Response::MemoryStats {
            total_kib: 1024,
            available_kib: 512,
            free_kib: 256,
            buffers_kib: 64,
            cached_kib: 128,
            reclaimable_kib: 32,
            psi_some_avg10_x100: bad_psi,
            psi_full_avg10_x100: 0,
        };
        let mut out = Vec::new();
        assert_eq!(write_frame(&mut out, 7, true, &stats), Err(Error::Invalid));
        assert!(out.is_empty());

        let mut frame = encoded(&Response::MemoryStats {
            total_kib: 1024,
            available_kib: 512,
            free_kib: 256,
            buffers_kib: 64,
            cached_kib: 128,
            reclaimable_kib: 32,
            psi_some_avg10_x100: 100,
            psi_full_avg10_x100: 50,
        });
        // Prefix (4) + header (7) + 6 * u64 (48) = offset 59 for psi_some, 63 for psi_full.
        frame[59..63].copy_from_slice(&bad_psi.to_be_bytes());
        assert_eq!(read_frame::<Response>(&frame[..]), Err(Error::Invalid));
        frame[59..63].copy_from_slice(&100u32.to_be_bytes());
        frame[63..67].copy_from_slice(&bad_psi.to_be_bytes());
        assert_eq!(read_frame::<Response>(&frame[..]), Err(Error::Invalid));
    }

    // Wire byte fixtures & Debug redaction for v2 messages.
    assert_eq!(
        encoded(&Request::MemoryReclaim {
            sync_first: true,
            drop_caches: 3,
            compact: false,
        }),
        [0, 0, 0, 10, 1, 10, 1, 0, 0, 0, 7, 1, 3, 0]
    );
    assert_eq!(
        encoded(&Request::SyncClock {
            host_unix_ns: 0x0102_0304_0506_0708,
        }),
        [0, 0, 0, 15, 1, 12, 1, 0, 0, 0, 7, 1, 2, 3, 4, 5, 6, 7, 8]
    );
    assert_eq!(
        format!("{:?}", Request::SyncClock { host_unix_ns: 42 }),
        "SyncClock"
    );
    assert_eq!(format!("{:?}", Response::ShuttingDown {}), "ShuttingDown");
}

#[test]
fn v2_control_plane_roundtrip_and_required_capabilities() {
    assert_eq!(CAP_CONTAINER, 1 << 6);
    assert_eq!(CAP_CONTAINER_PERSIST, 1 << 7);
    assert_eq!(CAP_CONTAINER_WAIT, 1 << 8);
    assert_eq!(CAP_CONTAINER_STOP_SIGNAL, 1 << 9);
    assert_eq!(CAP_CONTAINER_WAIT_READY, 1 << 10);
    assert_eq!(CAP_CONTAINER_INIT, 1 << 11);
    assert_eq!(CAP_CONTAINER_MOUNTS, 1 << 12);
    assert_eq!(CAP_CONTAINER_LOGS, 1 << 13);
    assert_eq!(CAP_CONTAINER_CONFIG, 1 << 14);
    assert_eq!(CAP_CONTAINER_HEALTH_TIMING, 1 << 15);
    assert_eq!(
        ALL_CAPABILITIES,
        CAP_BOOTSTRAP
            | CAP_DAEMON
            | CAP_SOCKETS
            | CAP_MEMORY
            | CAP_POWER
            | CAP_FS_NOTIFY
            | CAP_CONTAINER
            | CAP_CONTAINER_PERSIST
            | CAP_CONTAINER_WAIT
            | CAP_CONTAINER_STOP_SIGNAL
            | CAP_CONTAINER_WAIT_READY
            | CAP_CONTAINER_INIT
            | CAP_CONTAINER_MOUNTS
            | CAP_CONTAINER_LOGS
            | CAP_CONTAINER_CONFIG
            | CAP_CONTAINER_HEALTH_TIMING
            | CAP_CONTAINER_ATTACH
            | CAP_CONTAINER_STOP_REPORT
    );

    let requests = [
        (
            Request::ConfigureMount {
                tag: "hack-engine".into(),
                guest_path: "/opt/hack-engine".into(),
                readonly: true,
            },
            CAP_BOOTSTRAP,
            13u8,
            "ConfigureMount",
        ),
        (
            Request::ConfigureNetwork {
                mtu: 1500,
                nameservers: vec!["1.1.1.1".into(), "2606:4700:4700::1111".into()],
                search_domains: vec!["hack.internal".into(), "svc.local.".into()],
            },
            CAP_BOOTSTRAP,
            14u8,
            "ConfigureNetwork",
        ),
        (
            Request::EnableRosetta {
                binfmt_path: "/mnt/rosetta/rosetta".into(),
            },
            CAP_BOOTSTRAP,
            15u8,
            "EnableRosetta",
        ),
        (
            Request::VerifyOwner {
                expected_token: "owner-secret-token-abc123".into(),
            },
            CAP_BOOTSTRAP,
            16u8,
            "VerifyOwner",
        ),
        (
            Request::DaemonStart {
                kind: DaemonKind::Dockerd,
                socket_path: "/run/hack-local/docker.sock".into(),
                data_root: "/var/lib/docker".into(),
                args: vec!["--bridge=none".into(), "--log-level=warn".into()],
            },
            CAP_DAEMON,
            17u8,
            "DaemonStart",
        ),
        (
            Request::DaemonStart {
                kind: DaemonKind::Containerd,
                socket_path: "/run/containerd/containerd.sock".into(),
                data_root: "/var/lib/containerd".into(),
                args: vec![],
            },
            CAP_DAEMON,
            17u8,
            "DaemonStart",
        ),
        (
            Request::DaemonStart {
                kind: DaemonKind::Buildkitd,
                socket_path: "/run/buildkit/buildkitd.sock".into(),
                data_root: "/var/lib/buildkit".into(),
                args: vec!["--oci-worker=true".into()],
            },
            CAP_DAEMON,
            17u8,
            "DaemonStart",
        ),
        (
            Request::DaemonStatus {
                kind: DaemonKind::Dockerd,
            },
            CAP_DAEMON,
            18u8,
            "DaemonStatus",
        ),
        (
            Request::DaemonQuiesce {
                kind: DaemonKind::Buildkitd,
                timeout_ms: 30_000,
            },
            CAP_DAEMON,
            19u8,
            "DaemonQuiesce",
        ),
        (
            Request::ExposeUnixSocket {
                guest_path: "/run/hack-local/docker.sock".into(),
                vsock_port: 2375,
                mode: 0o600,
            },
            CAP_SOCKETS,
            20u8,
            "ExposeUnixSocket",
        ),
        (
            Request::MountUnixSocket {
                guest_path: "/run/hack-local/host.sock".into(),
                vsock_port: 5000,
                mode: 0o660,
            },
            CAP_SOCKETS,
            21u8,
            "MountUnixSocket",
        ),
        (
            Request::RemoveSocket {
                guest_path: "/run/hack-local/host.sock".into(),
            },
            CAP_SOCKETS,
            22u8,
            "RemoveSocket",
        ),
        (
            Request::InvalidatePaths {
                mount_tag: "workspace_0".into(),
                paths: vec!["src/main.rs".into(), "dir/a..b/file.txt".into(), ".".into()],
            },
            CAP_FS_NOTIFY,
            23u8,
            "InvalidatePaths",
        ),
    ];

    for (req, expected_cap, expected_opcode, expected_debug) in requests {
        assert_eq!(req.required_capability(), expected_cap);
        assert_eq!(format!("{req:?}"), expected_debug);
        let wire = encoded(&req);
        assert_eq!(wire[4], 1);
        assert_eq!(wire[5], expected_opcode);
        check(req);
    }

    let responses = [
        (
            Response::BootstrapOk {
                detail: "mounted".into(),
            },
            20u8,
            "BootstrapOk",
        ),
        (
            Response::DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            },
            21u8,
            "DaemonState",
        ),
        (
            Response::DaemonState {
                state: DaemonLifecycle::Starting,
                pid: 42,
            },
            21u8,
            "DaemonState",
        ),
        (
            Response::DaemonState {
                state: DaemonLifecycle::Running,
                pid: 42,
            },
            21u8,
            "DaemonState",
        ),
        (
            Response::DaemonState {
                state: DaemonLifecycle::Quiescing,
                pid: 42,
            },
            21u8,
            "DaemonState",
        ),
        (
            Response::SocketReady {
                guest_path: "/run/hack-local/docker.sock".into(),
                mode: 0o770,
            },
            22u8,
            "SocketReady",
        ),
        (Response::Invalidated { count: 3 }, 23u8, "Invalidated"),
    ];

    for (resp, expected_opcode, expected_debug) in responses {
        assert_eq!(format!("{resp:?}"), expected_debug);
        let wire = encoded(&resp);
        assert_eq!(wire[4], 2);
        assert_eq!(wire[5], expected_opcode);
        check(resp);
    }
}

#[test]
fn v2_control_plane_rejects_malformed_and_boundary_inputs() {
    fn refuses_req(req: &Request, expected: Error) {
        let mut out = Vec::new();
        assert_eq!(write_frame(&mut out, 1, true, req), Err(expected));
        assert!(out.is_empty());
    }

    // 1. ConfigureMount bounds.
    refuses_req(
        &Request::ConfigureMount {
            tag: "".into(),
            guest_path: "/mnt/a".into(),
            readonly: false,
        },
        Error::Invalid,
    );
    refuses_req(
        &Request::ConfigureMount {
            tag: "bad/tag".into(),
            guest_path: "/mnt/a".into(),
            readonly: false,
        },
        Error::Invalid,
    );
    refuses_req(
        &Request::ConfigureMount {
            tag: "a".repeat(65),
            guest_path: "/mnt/a".into(),
            readonly: false,
        },
        Error::Size,
    );
    refuses_req(
        &Request::ConfigureMount {
            tag: "valid".into(),
            guest_path: "relative/path".into(),
            readonly: false,
        },
        Error::Invalid,
    );

    // 2. ConfigureNetwork MTU, IP, and domain bounds (encode & decode).
    for bad_mtu in [0u16, 68, 575] {
        refuses_req(
            &Request::ConfigureNetwork {
                mtu: bad_mtu,
                nameservers: vec![],
                search_domains: vec![],
            },
            Error::Invalid,
        );
        let mut frame = encoded(&Request::ConfigureNetwork {
            mtu: 576,
            nameservers: vec![],
            search_domains: vec![],
        });
        frame[11..13].copy_from_slice(&bad_mtu.to_be_bytes());
        assert_eq!(read_frame::<Request>(&frame[..]), Err(Error::Invalid));
    }
    check(Request::ConfigureNetwork {
        mtu: 576,
        nameservers: vec![],
        search_domains: vec![],
    });
    check(Request::ConfigureNetwork {
        mtu: 65535,
        nameservers: vec!["8.8.8.8".into(); 8],
        search_domains: vec!["a.example".into(); 8],
    });
    refuses_req(
        &Request::ConfigureNetwork {
            mtu: 1500,
            nameservers: vec!["1.1.1.1".into(); 9],
            search_domains: vec![],
        },
        Error::Size,
    );
    for bad_ip in ["", "not-an-ip", "1.1.1.1\nnameserver 2.2.2.2", "1.1.1.1:53"] {
        refuses_req(
            &Request::ConfigureNetwork {
                mtu: 1500,
                nameservers: vec![bad_ip.into()],
                search_domains: vec![],
            },
            Error::Invalid,
        );
    }
    refuses_req(
        &Request::ConfigureNetwork {
            mtu: 1500,
            nameservers: vec![],
            search_domains: vec!["a.example".into(); 9],
        },
        Error::Size,
    );
    for bad_domain in [
        "",
        ".",
        "..",
        "-bad.example",
        "bad-.example",
        "a..b.example",
        "bad domain",
        "bad\nnameserver 9.9.9.9",
        &"a".repeat(64),
    ] {
        refuses_req(
            &Request::ConfigureNetwork {
                mtu: 1500,
                nameservers: vec![],
                search_domains: vec![bad_domain.into()],
            },
            Error::Invalid,
        );
    }

    // 3. EnableRosetta and VerifyOwner bounds.
    for bad_path in [
        "mnt/rosetta",
        "/mnt/rosetta:bad",
        "/mnt/rosetta\nfoo",
        "/mnt/../etc/passwd",
    ] {
        refuses_req(
            &Request::EnableRosetta {
                binfmt_path: bad_path.into(),
            },
            Error::Invalid,
        );
    }
    refuses_req(
        &Request::VerifyOwner {
            expected_token: "".into(),
        },
        Error::Invalid,
    );
    refuses_req(
        &Request::VerifyOwner {
            expected_token: "line1\nline2".into(),
        },
        Error::Invalid,
    );
    refuses_req(
        &Request::VerifyOwner {
            expected_token: "x".repeat(129),
        },
        Error::Size,
    );

    // 4. DaemonKind / DaemonLifecycle wire code bounds and DaemonArgs limit.
    let mut status_frame = encoded(&Request::DaemonStatus {
        kind: DaemonKind::Dockerd,
    });
    for bad_kind in [0u8, 4, 255] {
        status_frame[11] = bad_kind;
        assert_eq!(
            read_frame::<Request>(&status_frame[..]),
            Err(Error::Invalid)
        );
    }
    let mut state_frame = encoded(&Response::DaemonState {
        state: DaemonLifecycle::Running,
        pid: 100,
    });
    for bad_state in [0u8, 5, 255] {
        state_frame[11] = bad_state;
        assert_eq!(
            read_frame::<Response>(&state_frame[..]),
            Err(Error::Invalid)
        );
    }
    refuses_req(
        &Request::DaemonStart {
            kind: DaemonKind::Dockerd,
            socket_path: "/run/docker.sock".into(),
            data_root: "/var/lib/docker".into(),
            args: vec!["--flag".into(); 129],
        },
        Error::Size,
    );

    // 5. Socket FileMode (0o600..=0o770, never world-accessible) and VsockPort bounds.
    for good_mode in [0o600u32, 0o640, 0o660, 0o700, 0o750, 0o770] {
        check(Request::ExposeUnixSocket {
            guest_path: "/run/s.sock".into(),
            vsock_port: 1024,
            mode: good_mode,
        });
        check(Request::MountUnixSocket {
            guest_path: "/run/s.sock".into(),
            vsock_port: 1024,
            mode: good_mode,
        });
        check(Response::SocketReady {
            guest_path: "/run/s.sock".into(),
            mode: good_mode,
        });
    }
    for bad_mode in [
        0u32, 0o400, 0o500, 0o602, 0o604, 0o606, 0o644, 0o666, 0o755, 0o775, 0o777, 0o1770, 0o4600,
    ] {
        refuses_req(
            &Request::ExposeUnixSocket {
                guest_path: "/run/s.sock".into(),
                vsock_port: 1024,
                mode: bad_mode,
            },
            Error::Invalid,
        );
        refuses_req(
            &Request::MountUnixSocket {
                guest_path: "/run/s.sock".into(),
                vsock_port: 1024,
                mode: bad_mode,
            },
            Error::Invalid,
        );
        assert_eq!(
            write_frame(
                Vec::new(),
                1,
                true,
                &Response::SocketReady {
                    guest_path: "/run/s.sock".into(),
                    mode: bad_mode,
                }
            ),
            Err(Error::Invalid)
        );
        // Verify decode also refuses corrupted wire mode bytes.
        let mut frame = encoded(&Request::MountUnixSocket {
            guest_path: "/run/s.sock".into(),
            vsock_port: 1024,
            mode: 0o600,
        });
        let mode_offset = frame.len() - 4;
        frame[mode_offset..].copy_from_slice(&bad_mode.to_be_bytes());
        assert_eq!(read_frame::<Request>(&frame[..]), Err(Error::Invalid));
    }
    for bad_port in [0u32, u32::MAX] {
        refuses_req(
            &Request::ExposeUnixSocket {
                guest_path: "/run/s.sock".into(),
                vsock_port: bad_port,
                mode: 0o600,
            },
            Error::Invalid,
        );
        let mut frame = encoded(&Request::ExposeUnixSocket {
            guest_path: "/run/s.sock".into(),
            vsock_port: 1024,
            mode: 0o600,
        });
        let port_offset = frame.len() - 8;
        frame[port_offset..port_offset + 4].copy_from_slice(&bad_port.to_be_bytes());
        assert_eq!(read_frame::<Request>(&frame[..]), Err(Error::Invalid));
    }

    // 6. InvalidatePaths rejects traversal, absolute paths, NUL bytes, and oversized lists.
    for bad_rel in [
        "",
        "/etc/passwd",
        "..",
        "../secret",
        "a/../b",
        "a/b/..",
        "a\0b",
    ] {
        refuses_req(
            &Request::InvalidatePaths {
                mount_tag: "work".into(),
                paths: vec![bad_rel.into()],
            },
            Error::Invalid,
        );
    }
    refuses_req(
        &Request::InvalidatePaths {
            mount_tag: "work".into(),
            paths: vec!["a".into(); 129],
        },
        Error::Size,
    );
    // Corrupt valid InvalidatePaths path on wire to contain ".." and verify decode rejects it.
    let mut inv = encoded(&Request::InvalidatePaths {
        mount_tag: "work".into(),
        paths: vec!["ab".into()],
    });
    let len = inv.len();
    inv[len - 2] = b'.';
    inv[len - 1] = b'.';
    assert_eq!(read_frame::<Request>(&inv[..]), Err(Error::Invalid));
}

#[test]
fn mount_disk_wire_roundtrip_and_refusals() {
    for fstype in ["erofs", "ext4", "xfs", "squashfs", "iso9660"] {
        let req = Request::MountDisk {
            device: "/dev/vda".into(),
            guest_path: "/mnt/layer".into(),
            fstype: fstype.into(),
            readonly: true,
        };
        assert_eq!(req.required_capability(), CAP_BOOTSTRAP);
        check(req);
    }

    for bad_dev in [
        "",
        "vda",
        "/dev/",
        "/etc/passwd",
        "/dev/../vda",
        "/dev/vda\0",
    ] {
        let mut out = Vec::new();
        assert_eq!(
            write_frame(
                &mut out,
                1,
                true,
                &Request::MountDisk {
                    device: bad_dev.into(),
                    guest_path: "/mnt/layer".into(),
                    fstype: "erofs".into(),
                    readonly: true,
                }
            ),
            Err(Error::Invalid)
        );
    }

    for bad_fs in ["", "proc", "tmpfs", "virtiofs", "overlay", "erofs\0"] {
        let mut out = Vec::new();
        assert_eq!(
            write_frame(
                &mut out,
                1,
                true,
                &Request::MountDisk {
                    device: "/dev/vda".into(),
                    guest_path: "/mnt/layer".into(),
                    fstype: bad_fs.into(),
                    readonly: true,
                }
            ),
            Err(Error::Invalid)
        );
    }
}

#[test]
fn container_run_and_memory_trim_wire_roundtrip_and_refusals() {
    let run_some = Request::ContainerRun {
        id: "ctr-alpine_01".into(),
        erofs_devices: vec!["/dev/vda".into(), "/dev/vdb".into()],
        argv: vec!["/bin/sh".into(), "-c".into(), "echo hello".into()],
        env: vec!["PATH=/bin:/usr/bin".into(), "FOO=bar=baz".into()],
        workdir: "/app".into(),
        memory_max_bytes: Some(128 * 1024 * 1024),
        timeout_ms: 15_000,
        max_output_bytes: 32_768,
    };
    assert_eq!(run_some.required_capability(), CAP_CONTAINER);
    assert_eq!(format!("{run_some:?}"), "ContainerRun");
    let wire_some = encoded(&run_some);
    assert_eq!(wire_some[4], 1);
    assert_eq!(wire_some[5], 25);
    check(run_some);

    let run_none = Request::ContainerRun {
        id: "ctr_minimal".into(),
        erofs_devices: vec!["/dev/vdz".into()],
        argv: vec!["/bin/true".into()],
        env: vec![],
        workdir: "/".into(),
        memory_max_bytes: None,
        timeout_ms: 1,
        max_output_bytes: 0,
    };
    check(run_none);

    let run_result = Response::ContainerRunResult {
        id: "ctr-alpine_01".into(),
        exit_code: 0,
        stdout: "hello\n".into(),
        stderr: "".into(),
        erofs_mount_us: 410,
        overlay_mount_us: 230,
        exec_us: 1_850,
        total_us: 2_900,
    };
    assert_eq!(format!("{run_result:?}"), "ContainerRunResult");
    let wire_res = encoded(&run_result);
    assert_eq!(wire_res[4], 2);
    assert_eq!(wire_res[5], 24);
    check(run_result);

    // Negative / signaled exit code is also representable within -128..=255.
    check(Response::ContainerRunResult {
        id: "ctr-sig".into(),
        exit_code: -9,
        stdout: String::new(),
        stderr: "killed\n".into(),
        erofs_mount_us: 100,
        overlay_mount_us: 100,
        exec_us: 5000,
        total_us: 5300,
    });

    let trim_req = Request::MemoryTrim {
        drop_caches: true,
        compact_memory: false,
    };
    assert_eq!(trim_req.required_capability(), CAP_MEMORY);
    assert_eq!(format!("{trim_req:?}"), "MemoryTrim");
    let wire_trim = encoded(&trim_req);
    assert_eq!(wire_trim[4], 1);
    assert_eq!(wire_trim[5], 26);
    check(trim_req);

    let trim_res = Response::MemoryTrimResult {
        before_available_kb: 1_500_000,
        after_available_kb: 1_750_000,
        before_cached_kb: 300_000,
        after_cached_kb: 50_000,
        elapsed_us: 1_234,
    };
    assert_eq!(format!("{trim_res:?}"), "MemoryTrimResult");
    let wire_trim_res = encoded(&trim_res);
    assert_eq!(wire_trim_res[4], 2);
    assert_eq!(wire_trim_res[5], 25);
    check(trim_res);

    fn refuses_req(req: &Request, expected: Error) {
        let mut out = Vec::new();
        assert_eq!(write_frame(&mut out, 1, true, req), Err(expected));
        assert!(out.is_empty());
    }

    let valid = || Request::ContainerRun {
        id: "ok-1".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["/bin/true".into()],
        env: vec!["A=1".into()],
        workdir: "/".into(),
        memory_max_bytes: None,
        timeout_ms: 5_000,
        max_output_bytes: 16_384,
    };

    // Invalid IDs.
    for bad_id in ["", "../escape", "a/b", "has space", "bad.dot", "nul\0id"] {
        let mut req = valid();
        if let Request::ContainerRun { id, .. } = &mut req {
            *id = bad_id.into();
        }
        refuses_req(&req, Error::Invalid);
    }
    let mut long_id = valid();
    if let Request::ContainerRun { id, .. } = &mut long_id {
        *id = "a".repeat(65);
    }
    refuses_req(&long_id, Error::Size);

    // Invalid EROFS device lists.
    let mut empty_devs = valid();
    if let Request::ContainerRun { erofs_devices, .. } = &mut empty_devs {
        *erofs_devices = vec![];
    }
    refuses_req(&empty_devs, Error::Invalid);

    for bad_dev in [
        "",
        "/dev/vd",
        "/dev/vd1",
        "/dev/vda1",
        "/dev/vdA",
        "/dev/sda",
        "/etc/passwd",
        "/dev/vda\0",
    ] {
        let mut req = valid();
        if let Request::ContainerRun { erofs_devices, .. } = &mut req {
            *erofs_devices = vec![bad_dev.into()];
        }
        refuses_req(&req, Error::Invalid);
    }

    // Invalid argv, env, workdir, timeout_ms, max_output_bytes.
    let mut empty_argv = valid();
    if let Request::ContainerRun { argv, .. } = &mut empty_argv {
        *argv = vec![];
    }
    refuses_req(&empty_argv, Error::Invalid);

    for bad_env in ["NO_EQUALS", "=emptykey", "A\0=1"] {
        let mut req = valid();
        if let Request::ContainerRun { env, .. } = &mut req {
            *env = vec![bad_env.into()];
        }
        refuses_req(&req, Error::Invalid);
    }

    for bad_wd in ["relative", "/a/../b", "/bad\nline"] {
        let mut req = valid();
        if let Request::ContainerRun { workdir, .. } = &mut req {
            *workdir = bad_wd.into();
        }
        refuses_req(&req, Error::Invalid);
    }

    for bad_timeout in [0u32, 600_001] {
        let mut req = valid();
        if let Request::ContainerRun { timeout_ms, .. } = &mut req {
            *timeout_ms = bad_timeout;
        }
        refuses_req(&req, Error::Invalid);
    }

    let mut huge_out = valid();
    if let Request::ContainerRun {
        max_output_bytes, ..
    } = &mut huge_out
    {
        *max_output_bytes = (MAX_FRAME as u32) + 1;
    }
    refuses_req(&huge_out, Error::Invalid);

    // Corrupt OptU64 tag byte on the wire (2 instead of 0/1) and verify decode rejects cleanly.
    let mut raw = encoded(&Request::ContainerRun {
        id: "ok".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["/bin/sh".into()],
        env: vec![],
        workdir: "/".into(),
        memory_max_bytes: None,
        timeout_ms: 1_000,
        max_output_bytes: 1_024,
    });
    // Last 9 bytes are: OptU64(1 byte = 0) + timeout_ms(4 bytes) + max_output_bytes(4 bytes).
    let opt_idx = raw.len() - 9;
    assert_eq!(raw[opt_idx], 0);
    raw[opt_idx] = 2;
    assert_eq!(read_frame::<Request>(&raw[..]), Err(Error::Invalid));

    // Corrupt MemoryTrim flag byte on the wire.
    let mut bad_trim = encoded(&Request::MemoryTrim {
        drop_caches: true,
        compact_memory: true,
    });
    bad_trim[11] = 2;
    assert_eq!(read_frame::<Request>(&bad_trim[..]), Err(Error::Invalid));
}

#[test]
fn persistent_containers_and_tcp_forward_wire_roundtrip_and_refusals() {
    let requests = [
        (
            Request::ContainerStart {
                id: "web-01".into(),
                erofs_devices: vec!["/dev/vda".into(), "/dev/vdb".into()],
                argv: vec!["/bin/sh".into(), "-c".into(), "exec httpd".into()],
                env: vec!["PORT=8080".into()],
                workdir: "/".into(),
                memory_max_mib: 256,
            },
            CAP_CONTAINER,
            27u8,
            "ContainerStart",
        ),
        (
            Request::ContainerExec {
                id: "web-01".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "echo ok".into()],
                env: vec!["FOO=bar".into()],
                workdir: "/tmp".into(),
                timeout_ms: 5_000,
                max_output_bytes: 16_384,
            },
            CAP_CONTAINER,
            28u8,
            "ContainerExec",
        ),
        (Request::ContainerPs {}, CAP_CONTAINER, 29u8, "ContainerPs"),
        (
            Request::ContainerFreeze {
                id: "web-01".into(),
            },
            CAP_CONTAINER,
            30u8,
            "ContainerFreeze",
        ),
        (
            Request::ContainerThaw {
                id: "web-01".into(),
            },
            CAP_CONTAINER,
            31u8,
            "ContainerThaw",
        ),
        (
            Request::ContainerStop {
                id: "web-01".into(),
                grace_ms: 5_000,
            },
            CAP_CONTAINER,
            32u8,
            "ContainerStop",
        ),
        (
            Request::TcpForwardStart {
                vsock_port: 8080,
                guest_port: 8080,
            },
            CAP_SOCKETS,
            33u8,
            "TcpForwardStart",
        ),
        (
            Request::TcpForwardStop { vsock_port: 8080 },
            CAP_SOCKETS,
            34u8,
            "TcpForwardStop",
        ),
        (
            Request::ContainerStopKeepState {
                id: "web-01".into(),
                grace_ms: 5_000,
            },
            CAP_CONTAINER | CAP_CONTAINER_PERSIST,
            35u8,
            "ContainerStopKeepState",
        ),
    ];

    for (req, expected_cap, expected_opcode, expected_debug) in requests {
        assert_eq!(req.required_capability(), expected_cap);
        assert_eq!(format!("{req:?}"), expected_debug);
        let wire = encoded(&req);
        assert_eq!(wire[4], 1);
        assert_eq!(wire[5], expected_opcode);
        check(req);
    }

    let responses = [
        (
            Response::ContainerStarted {
                id: "web-01".into(),
                pid: 42,
                erofs_mount_us: 320,
                overlay_mount_us: 190,
                start_us: 1_200,
            },
            26u8,
            "ContainerStarted",
        ),
        (
            Response::ContainerExecResult {
                exit_code: 0,
                stdout: b"exec-setns-ok\n\x00\xff".to_vec(),
                stderr: b"".to_vec(),
                exec_us: 850,
            },
            27u8,
            "ContainerExecResult",
        ),
        (
            Response::ContainerPsResult {
                containers: vec![
                    ContainerSummary {
                        id: "web-01".into(),
                        pid: 42,
                        state: "running".into(),
                        exit_code: 0,
                        memory_current_bytes: 12_582_912,
                    },
                    ContainerSummary {
                        id: "worker-01".into(),
                        pid: 43,
                        state: "frozen".into(),
                        exit_code: 0,
                        memory_current_bytes: 4_194_304,
                    },
                    ContainerSummary {
                        id: "job-01".into(),
                        pid: 44,
                        state: "exited".into(),
                        exit_code: 137,
                        memory_current_bytes: 0,
                    },
                ],
            },
            28u8,
            "ContainerPsResult",
        ),
        (
            Response::ContainerFreezeResult {
                id: "web-01".into(),
                frozen: true,
                elapsed_us: 450,
            },
            29u8,
            "ContainerFreezeResult",
        ),
        (
            Response::ContainerThawResult {
                id: "web-01".into(),
                frozen: false,
                elapsed_us: 210,
            },
            30u8,
            "ContainerThawResult",
        ),
        (
            Response::ContainerStopped {
                id: "web-01".into(),
                exit_code: 0,
                stop_us: 1_100,
            },
            31u8,
            "ContainerStopped",
        ),
        (
            Response::TcpForwardStarted {
                vsock_port: 8080,
                guest_port: 8080,
                active: true,
            },
            32u8,
            "TcpForwardStarted",
        ),
        (
            Response::TcpForwardStopped {
                vsock_port: 8080,
                stopped: true,
            },
            33u8,
            "TcpForwardStopped",
        ),
    ];

    for (resp, expected_opcode, expected_debug) in responses {
        assert_eq!(format!("{resp:?}"), expected_debug);
        let wire = encoded(&resp);
        assert_eq!(wire[4], 2);
        assert_eq!(wire[5], expected_opcode);
        check(resp);
    }

    fn refuses_req(req: &Request, expected: Error) {
        let mut out = Vec::new();
        assert_eq!(write_frame(&mut out, 1, true, req), Err(expected));
        assert!(out.is_empty());
    }

    // ContainerStop grace_ms must be 0..=60_000 on encode and decode.
    check(Request::ContainerStop {
        id: "web".into(),
        grace_ms: 0,
    });
    check(Request::ContainerStop {
        id: "web".into(),
        grace_ms: 60_000,
    });
    refuses_req(
        &Request::ContainerStop {
            id: "web".into(),
            grace_ms: 60_001,
        },
        Error::Invalid,
    );
    let mut stop_wire = encoded(&Request::ContainerStop {
        id: "web".into(),
        grace_ms: 1000,
    });
    let len = stop_wire.len();
    stop_wire[len - 4..].copy_from_slice(&60_001u32.to_be_bytes());
    assert_eq!(read_frame::<Request>(&stop_wire[..]), Err(Error::Invalid));

    // ContainerStopKeepState grace_ms must also be 0..=60_000 on encode and decode.
    check(Request::ContainerStopKeepState {
        id: "web".into(),
        grace_ms: 0,
    });
    check(Request::ContainerStopKeepState {
        id: "web".into(),
        grace_ms: 60_000,
    });
    refuses_req(
        &Request::ContainerStopKeepState {
            id: "web".into(),
            grace_ms: 60_001,
        },
        Error::Invalid,
    );

    // TcpForwardStart / TcpForwardStop must refuse ports < 1024, > 65535, port 5000, and guest_port == 0.
    for bad_vsock in [0u32, 1, 1023, 5000, 65536, u32::MAX] {
        refuses_req(
            &Request::TcpForwardStart {
                vsock_port: bad_vsock,
                guest_port: 80,
            },
            Error::Invalid,
        );
        refuses_req(
            &Request::TcpForwardStop {
                vsock_port: bad_vsock,
            },
            Error::Invalid,
        );
        let mut fwd_wire = encoded(&Request::TcpForwardStart {
            vsock_port: 8080,
            guest_port: 80,
        });
        // vsock_port is right after 4-byte length + 7-byte header = offset 11..15.
        fwd_wire[11..15].copy_from_slice(&bad_vsock.to_be_bytes());
        assert_eq!(read_frame::<Request>(&fwd_wire[..]), Err(Error::Invalid));
    }
    refuses_req(
        &Request::TcpForwardStart {
            vsock_port: 8080,
            guest_port: 0,
        },
        Error::Invalid,
    );
    check(Request::TcpForwardStart {
        vsock_port: 1024,
        guest_port: 1,
    });
    check(Request::TcpForwardStart {
        vsock_port: 65535,
        guest_port: 65535,
    });

    // ContainerPsResult refuses invalid state strings and > 64 entries.
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Response::ContainerPsResult {
                containers: vec![ContainerSummary {
                    id: "bad".into(),
                    pid: 1,
                    state: "paused".into(),
                    exit_code: 0,
                    memory_current_bytes: 0,
                }],
            }
        ),
        Err(Error::Invalid)
    );
    let too_many: Vec<ContainerSummary> = (0..65)
        .map(|i| ContainerSummary {
            id: format!("c-{i}"),
            pid: i + 1,
            state: "running".into(),
            exit_code: 0,
            memory_current_bytes: 0,
        })
        .collect();
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Response::ContainerPsResult {
                containers: too_many,
            }
        ),
        Err(Error::Size)
    );
}

#[test]
fn container_wait_and_start_gen_wire_roundtrip_and_refusals() {
    let start_gen = Request::ContainerStartGen {
        id: "migrate".into(),
        erofs_devices: vec!["/dev/vdb".into()],
        argv: vec!["/bin/sh".into(), "-c".into(), "exit 0".into()],
        env: vec!["A=1".into()],
        workdir: "/app".into(),
        memory_max_mib: 128,
    };
    assert_eq!(
        start_gen.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT
    );
    let mut wire = Vec::new();
    write_frame(&mut wire, 5, true, &start_gen).unwrap();
    let decoded = read_frame::<Request>(&wire[..]).unwrap();
    assert_eq!(decoded.message, start_gen);

    let wait_req = Request::ContainerWait {
        id: "migrate".into(),
        generation: 7,
        timeout_ms: 1_000,
    };
    assert_eq!(
        wait_req.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT
    );
    wire.clear();
    write_frame(&mut wire, 6, true, &wait_req).unwrap();
    let decoded_wait = read_frame::<Request>(&wire[..]).unwrap();
    assert_eq!(decoded_wait.message, wait_req);

    // Invalid generation (0) and out-of-range timeout_ms (0, 30_001) are refused before writing.
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Request::ContainerWait {
                id: "migrate".into(),
                generation: 0,
                timeout_ms: 100,
            }
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Request::ContainerWait {
                id: "migrate".into(),
                generation: 1,
                timeout_ms: 0,
            }
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Request::ContainerWait {
                id: "migrate".into(),
                generation: 1,
                timeout_ms: 30_001,
            }
        ),
        Err(Error::Invalid)
    );

    // Response roundtrips + generation == 0 refusal.
    let started_resp = Response::ContainerStartedGen {
        id: "migrate".into(),
        pid: 4242,
        generation: 7,
        erofs_mount_us: 100,
        overlay_mount_us: 50,
        start_us: 250,
    };
    wire.clear();
    write_frame(&mut wire, 5, true, &started_resp).unwrap();
    assert_eq!(
        read_frame::<Response>(&wire[..]).unwrap().message,
        started_resp
    );

    let wait_resp = Response::ContainerWaitResult {
        id: "migrate".into(),
        generation: 7,
        exited: true,
        exit_code: 0,
        wait_us: 120,
    };
    wire.clear();
    write_frame(&mut wire, 6, true, &wait_resp).unwrap();
    assert_eq!(
        read_frame::<Response>(&wire[..]).unwrap().message,
        wait_resp
    );

    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Response::ContainerWaitResult {
                id: "migrate".into(),
                generation: 0,
                exited: true,
                exit_code: 0,
                wait_us: 10,
            }
        ),
        Err(Error::Invalid)
    );
}

#[test]
fn negotiated_stop_report_roundtrips_with_and_without_escalation() {
    assert_eq!(CAP_CONTAINER_STOP_REPORT, 1 << 17);
    let request = Request::ContainerStopReport {
        id: "postgres".into(),
        grace_ms: 5000,
        signal: ContainerStopSignal::Int,
    };
    assert_eq!(
        request.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL | CAP_CONTAINER_STOP_REPORT
    );
    check(request);
    for kill_timeout_ms in [None, Some(5_002)] {
        check(Response::ContainerStopReported {
            id: "postgres".into(),
            exit_code: 137,
            stop_us: 5_010_000,
            kill_timeout_ms,
        });
    }
}

#[test]
fn container_stop_signal_wire_roundtrip_name_parsing_and_refusals() {
    let all_signals = [
        (ContainerStopSignal::Term, "SIGTERM", "TERM"),
        (ContainerStopSignal::Int, "SIGINT", "INT"),
        (ContainerStopSignal::Quit, "SIGQUIT", "QUIT"),
        (ContainerStopSignal::Hup, "SIGHUP", "HUP"),
        (ContainerStopSignal::Usr1, "SIGUSR1", "USR1"),
        (ContainerStopSignal::Usr2, "SIGUSR2", "USR2"),
    ];
    for (sig, full, short) in all_signals {
        assert_eq!(ContainerStopSignal::parse_oci_name(full), Some(sig));
        assert_eq!(ContainerStopSignal::parse_oci_name(short), Some(sig));
        assert_eq!(sig.as_oci_name(), full);

        let stop_req = Request::ContainerStopWithSignal {
            id: "postgres".into(),
            grace_ms: 5_000,
            signal: sig,
        };
        assert_eq!(
            stop_req.required_capability(),
            CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL
        );
        check(stop_req);

        let keep_req = Request::ContainerStopKeepStateWithSignal {
            id: "postgres".into(),
            grace_ms: 5_000,
            signal: sig,
        };
        assert_eq!(
            keep_req.required_capability(),
            CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL
        );
        check(keep_req);
    }

    // Disallowed/unsafe/numeric/non-canonical names must be rejected.
    for bad in [
        "", "SIGKILL", "KILL", "SIGSTOP", "STOP", "9", "15", "2", "sigint", " SIGINT", "SIGINT ",
        "SIGFOO",
    ] {
        assert_eq!(
            ContainerStopSignal::parse_oci_name(bad),
            None,
            "unexpectedly accepted stop signal {bad:?}"
        );
    }

    // Corrupting the wire signal byte to out-of-allowlist values (0, 7, 9/SIGKILL, 19/SIGSTOP, 255)
    // must be rejected on decode.
    let mut base = Vec::new();
    write_frame(
        &mut base,
        7,
        true,
        &Request::ContainerStopWithSignal {
            id: "db".into(),
            grace_ms: 1_000,
            signal: ContainerStopSignal::Int,
        },
    )
    .unwrap();
    let last_idx = base.len() - 1;
    assert_eq!(base[last_idx], 2);
    for bad_code in [0u8, 7, 9, 15, 19, 255] {
        let mut bad_frame = base.clone();
        bad_frame[last_idx] = bad_code;
        assert_eq!(
            read_frame::<Request>(&bad_frame[..]),
            Err(Error::Invalid),
            "wire code {bad_code} must be rejected"
        );
    }
}

#[test]
fn container_wait_ready_wire_roundtrip_and_refusals() {
    let req = Request::ContainerWaitReady {
        id: "postgres".into(),
        generation: 4,
        argv: vec!["pg_isready".into(), "-U".into(), "postgres".into()],
        env: vec!["PGPASSWORD=secret".into()],
        workdir: "/".into(),
        timeout_ms: 1_000,
        interval_ms: 20,
        probe_timeout_ms: 500,
    };
    assert_eq!(
        req.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY
    );
    check(req);

    // Boundary refusals: generation 0, timeout 0/30_001, interval 9/1_001, probe_timeout 49/5_001.
    let bad_requests = [
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 0,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            interval_ms: 20,
            probe_timeout_ms: 500,
        },
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 1,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 0,
            interval_ms: 20,
            probe_timeout_ms: 500,
        },
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 1,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 30_001,
            interval_ms: 20,
            probe_timeout_ms: 500,
        },
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 1,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            interval_ms: 9,
            probe_timeout_ms: 500,
        },
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 1,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            interval_ms: 1_001,
            probe_timeout_ms: 500,
        },
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 1,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            interval_ms: 20,
            probe_timeout_ms: 49,
        },
        Request::ContainerWaitReady {
            id: "postgres".into(),
            generation: 1,
            argv: vec!["pg_isready".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            interval_ms: 20,
            probe_timeout_ms: 5_001,
        },
    ];
    for bad in bad_requests {
        assert_eq!(write_frame(Vec::new(), 1, true, &bad), Err(Error::Invalid));
    }

    let resp = Response::ContainerWaitReadyResult {
        id: "postgres".into(),
        generation: 4,
        ready: true,
        container_exited: false,
        exit_code: 0,
        attempts: 3,
        wait_us: 45_000,
    };
    check(resp);
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Response::ContainerWaitReadyResult {
                id: "postgres".into(),
                generation: 0,
                ready: true,
                container_exited: false,
                exit_code: 0,
                attempts: 1,
                wait_us: 10,
            }
        ),
        Err(Error::Invalid)
    );
}

#[test]
fn container_start_init_wire_roundtrip_and_refusals() {
    for init in [false, true] {
        let req = Request::ContainerStartInit {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/usr/local/bin/bun".into(), "server.ts".into()],
            env: vec!["PORT=3000".into()],
            workdir: "/app".into(),
            memory_max_mib: 512,
            init,
        };
        assert_eq!(
            req.required_capability(),
            CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT
        );
        assert_eq!(format!("{req:?}"), "ContainerStartInit");
        check(req);
    }

    // Wire Flag byte must strictly be 0 or 1.
    let mut base = Vec::new();
    write_frame(
        &mut base,
        1,
        true,
        &Request::ContainerStartInit {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 0,
            init: true,
        },
    )
    .unwrap();
    let last_idx = base.len() - 1;
    assert_eq!(base[last_idx], 1);
    for bad_flag in [2u8, 255] {
        let mut bad = base.clone();
        bad[last_idx] = bad_flag;
        assert_eq!(read_frame::<Request>(&bad[..]), Err(Error::Invalid));
    }
}

#[test]
fn container_start_with_mounts_wire_roundtrip_and_refusals() {
    let sample_mounts = vec![
        ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/app".into(),
            readonly: true,
        },
        ContainerBindMount {
            source: "/mnt/shares/data/pg".into(),
            target: "/var/lib/postgresql/data".into(),
            readonly: false,
        },
    ];

    let req_no_init = Request::ContainerStartWithMounts {
        id: "pg".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["postgres".into()],
        env: vec![],
        workdir: "/".into(),
        memory_max_mib: 256,
        init: false,
        mounts: sample_mounts.clone(),
    };
    assert_eq!(
        req_no_init.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS
    );
    assert_eq!(format!("{req_no_init:?}"), "ContainerStartWithMounts");
    check(req_no_init);

    let req_with_init = Request::ContainerStartWithMounts {
        id: "web".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["bun".into(), "server.ts".into()],
        env: vec![],
        workdir: "/app".into(),
        memory_max_mib: 256,
        init: true,
        mounts: sample_mounts,
    };
    assert_eq!(
        req_with_init.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT | CAP_CONTAINER_MOUNTS
    );
    check(req_with_init);

    // Invalid sources, invalid/reserved targets, duplicate targets, and > MAX_CONTAINER_MOUNTS.
    let bad_mount_lists: Vec<Vec<ContainerBindMount>> = vec![
        // Root source or trailing slash or traversal
        vec![ContainerBindMount {
            source: "/".into(),
            target: "/app".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app/".into(),
            target: "/app".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/../etc".into(),
            target: "/app".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "relative/path".into(),
            target: "/app".into(),
            readonly: true,
        }],
        // Reserved or non-canonical targets
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/proc".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/proc/self".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/dev".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/dev/shm".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/sys/fs".into(),
            readonly: true,
        }],
        vec![ContainerBindMount {
            source: "/mnt/shares/app".into(),
            target: "/app//sub".into(),
            readonly: true,
        }],
        // Duplicate targets
        vec![
            ContainerBindMount {
                source: "/mnt/shares/a".into(),
                target: "/app".into(),
                readonly: true,
            },
            ContainerBindMount {
                source: "/mnt/shares/b".into(),
                target: "/app".into(),
                readonly: false,
            },
        ],
    ];

    for mounts in bad_mount_lists {
        let bad = Request::ContainerStartWithMounts {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 0,
            init: false,
            mounts,
        };
        assert_eq!(write_frame(Vec::new(), 1, true, &bad), Err(Error::Invalid));
    }

    // Exceeding MAX_CONTAINER_MOUNTS (33) returns Error::Size.
    let too_many = Request::ContainerStartWithMounts {
        id: "web".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["/bin/sh".into()],
        env: vec![],
        workdir: "/".into(),
        memory_max_mib: 0,
        init: false,
        mounts: (0..=MAX_CONTAINER_MOUNTS)
            .map(|i| ContainerBindMount {
                source: format!("/mnt/shares/s{i}"),
                target: format!("/mnt/t{i}"),
                readonly: true,
            })
            .collect(),
    };
    assert_eq!(
        write_frame(Vec::new(), 1, true, &too_many),
        Err(Error::Size)
    );
}

#[test]
fn container_start_v2_and_logs_wire_roundtrip_and_refusals() {
    let start = Request::ContainerStartV2 {
        id: "db".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["postgres".into()],
        env: vec!["PGDATA=/var/lib/postgresql/data".into()],
        workdir: "/tmp".into(),
        memory_max_mib: 512,
        init: true,
        mounts: vec![ContainerBindMount {
            source: "/mnt/pgdata".into(),
            target: "/var/lib/postgresql/data".into(),
            readonly: false,
        }],
        user: "70:70".into(),
        hosts: vec!["db".into(), "web".into(), "api.internal".into()],
    };
    assert_eq!(
        start.required_capability(),
        CAP_CONTAINER
            | CAP_CONTAINER_WAIT
            | CAP_CONTAINER_CONFIG
            | CAP_CONTAINER_INIT
            | CAP_CONTAINER_MOUNTS
    );
    check(start);

    // Without init or mounts, only CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG required.
    let minimal = Request::ContainerStartV2 {
        id: "redis".into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["redis-server".into()],
        env: vec![],
        workdir: "/data".into(),
        memory_max_mib: 0,
        init: false,
        mounts: vec![],
        user: String::new(),
        hosts: vec!["cache".into()],
    };
    assert_eq!(
        minimal.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG
    );
    check(minimal);

    // Invalid user specs (root, 0, u32::MAX Linux sentinel -1, bad syntax) must be rejected.
    for bad_user in [
        "0",
        "0:0",
        "4294967295",
        "4294967295:70",
        "70:4294967295",
        "root",
        "ROOT",
        "70:0",
        "70:root",
        ":70",
        "70:",
        "a:b:c",
        "bad user",
    ] {
        let bad = Request::ContainerStartV2 {
            id: "db".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 0,
            init: false,
            mounts: vec![],
            user: bad_user.into(),
            hosts: vec![],
        };
        assert_eq!(
            write_frame(Vec::new(), 1, true, &bad),
            Err(Error::Invalid),
            "user '{bad_user}' must be refused"
        );
    }

    // Invalid or duplicate hosts must be rejected.
    for bad_hosts in [
        vec!["".into()],
        vec!["-bad".into()],
        vec!["bad-".into()],
        vec!["a..b".into()],
        vec!["bad host".into()],
        vec!["db".into(), "DB".into()],
    ] {
        let bad = Request::ContainerStartV2 {
            id: "db".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 0,
            init: false,
            mounts: vec![],
            user: String::new(),
            hosts: bad_hosts,
        };
        assert_eq!(write_frame(Vec::new(), 1, true, &bad), Err(Error::Invalid));
    }

    // ContainerLogs request and response roundtrip + bounds checks.
    let exec_inherit_wd = Request::ContainerExec {
        id: "web".into(),
        argv: vec!["pwd".into()],
        env: vec![],
        workdir: String::new(),
        timeout_ms: 5_000,
        max_output_bytes: 4096,
    };
    assert_eq!(
        exec_inherit_wd.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_CONFIG
    );
    check(exec_inherit_wd);

    let logs_req = Request::ContainerLogs {
        id: "db".into(),
        tail_lines: 100,
        max_bytes: 32_768,
    };
    assert_eq!(
        logs_req.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_LOGS
    );
    check(logs_req);

    check(Response::ContainerLogsResult {
        id: "db".into(),
        stdout: b"ready to accept connections\n".to_vec(),
        stderr: b"LOG: listening\n".to_vec(),
        stdout_truncated: false,
        stderr_truncated: true,
        stdout_dropped_bytes: 0,
        stderr_dropped_bytes: 4096,
    });

    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Request::ContainerLogs {
                id: "db".into(),
                tail_lines: MAX_CONTAINER_LOG_TAIL_LINES + 1,
                max_bytes: 1024,
            }
        ),
        Err(Error::Invalid)
    );
    // ContainerHealthProbe request/response roundtrip + capability/bounds checks.
    let probe_req = Request::ContainerHealthProbe {
        id: "db".into(),
        generation: 7,
        argv: vec!["pg_isready".into(), "-U".into(), "postgres".into()],
        env: vec!["PGHOST=127.0.0.1".into()],
        workdir: String::new(),
        timeout_ms: 13_000,
    };
    assert_eq!(
        probe_req.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING
    );
    check(probe_req);
    check(Response::ContainerHealthProbeResult {
        id: "db".into(),
        generation: 7,
        exit_code: 124,
        timed_out: false,
        container_exited: false,
        exec_us: 4_200,
    });
    check(Response::ContainerHealthProbeResult {
        id: "db".into(),
        generation: 7,
        exit_code: 124,
        timed_out: true,
        container_exited: false,
        exec_us: 13_000_000,
    });
    for bad in [
        Request::ContainerHealthProbe {
            id: "db".into(),
            generation: 0,
            argv: vec!["true".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1000,
        },
        Request::ContainerHealthProbe {
            id: "db".into(),
            generation: 1,
            argv: vec!["true".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 0,
        },
        Request::ContainerHealthProbe {
            id: "db".into(),
            generation: 1,
            argv: vec!["true".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 600_001,
        },
    ] {
        assert_eq!(write_frame(Vec::new(), 1, true, &bad), Err(Error::Invalid));
    }
    assert_eq!(
        write_frame(
            Vec::new(),
            1,
            true,
            &Request::ContainerLogs {
                id: "db".into(),
                tail_lines: 0,
                max_bytes: 0,
            }
        ),
        Err(Error::Invalid)
    );
}

#[test]
fn attached_command_wire_is_private_bounded_and_generation_scoped() {
    assert_eq!(CAP_CONTAINER_ATTACH, 1 << 16);
    let attach = Request::ContainerAttach {
        id: "web".into(),
        pid: 4,
        one_off: true,
    };
    assert_eq!(
        attach.required_capability(),
        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_ATTACH
    );
    check(attach);
    check(Response::ContainerAttached {
        id: "web".into(),
        pid: 4,
        generation: 5,
    });
    let launch = AttachInput::Launch {
        generation: 5,
        argv: vec!["app".into(), "two words".into()],
        env: vec!["EXAMPLE=value".into()],
        workdir: String::new(),
        cols: 120,
        rows: 30,
    };
    assert_eq!(format!("{launch:?}"), "Launch");
    check(launch);
    check(AttachInput::Data {
        bytes: vec![0, 3, 255],
    });
    check(AttachInput::Eof {});
    check(AttachInput::Resize {
        cols: 110,
        rows: 27,
    });
    check(AttachInput::Cancel {});
    check(AttachOutput::Data {
        stream: Stream::Stderr,
        bytes: vec![0, 4, 126],
    });
    check(AttachOutput::Exit { exit_code: 127 });
    check(AttachOutput::Failed {});
    assert!(
        write_frame(
            Vec::new(),
            0,
            true,
            &AttachInput::Data {
                bytes: vec![0; 32769]
            }
        )
        .is_err()
    );
}
