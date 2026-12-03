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
            *stdin = vec![0; 32769]
        }
    });
    let mut max = start();
    if let Request::Start { argv, stdin, .. } = &mut max {
        *argv = vec!["a".repeat(4096); 7];
        argv.push(String::new());
        *stdin = vec![0; 32768];
    }
    let missing = MAX_FRAME + 4 - encoded(&max).len();
    if let Request::Start { argv, .. } = &mut max {
        argv.last_mut().unwrap().push_str(&"x".repeat(missing));
    }
    let wire = encoded(&max);
    assert_eq!(wire.len(), MAX_FRAME + 4);
    assert_eq!(read_frame::<Request>(&wire[..]).unwrap().message, max);
    if let Request::Start { argv, .. } = &mut max {
        argv.last_mut().unwrap().push('x');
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
