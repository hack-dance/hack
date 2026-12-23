use super::*;
use std::os::unix::fs::{DirBuilderExt, symlink};

#[test]
fn only_inspection_and_stop_can_transfer_an_unpublished_pool_start() {
    let (_root, p, h) = fixture();
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    setup(&p, "a");
    let path = respond(&h, "exit 99");
    let signal = AtomicUsize::new(0);
    let valid = std::cell::Cell::new(true);
    let client = Client {
        project: &p,
        branch: None,
        home: &h,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| valid.get().then_some(()),
        authority: &|| Some(()),
    };
    let doc = definition::settings(&p, &p.root).unwrap();
    let select = |args: &[&str]| {
        let args = args.iter().copied().map(Into::into).collect::<Vec<_>>();
        let cmd = CLI.parse(&args).unwrap();
        authored::select(&cmd, &client, &doc)
    };
    let commands: &[&[&str]] = &[&["ps"], &["status"], &["down"], &["down", "--recover"]];
    let refused = || {
        for cmd in commands {
            assert!(select(cmd).is_none(), "{cmd:?}");
        }
    };
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let internal = p.dir.join(".internal");
    let dir = internal.join("native-authored-runs");
    let key = crate::saved::instance_key(None).unwrap();
    let lease = format!("{}.https-lease.json", "4".repeat(32));
    for suffix in ["start.json", "admission.lock", "recovery", &lease] {
        let file = dir.join(format!("{key}.{suffix}"));
        fs::write(&file, b"retained").unwrap();
        for cmd in commands {
            assert!(
                matches!(select(cmd), Some(authored::Decision::Other)),
                "{suffix} {cmd:?}"
            );
        }
        for cmd in [
            &["up", "-d"][..],
            &["restart"],
            &["pull"],
            &["exec", "web", "pwd"],
            &["run", "web", "pwd"],
        ] {
            assert!(select(cmd).is_none(), "{suffix} {cmd:?}");
        }
        assert_eq!(fs::read(&file).unwrap(), b"retained");
        fs::remove_file(file).unwrap();
    }

    let start = dir.join(format!("{key}.start.json"));
    fs::write(&start, b"pending").unwrap();
    valid.set(false);
    refused();
    valid.set(true);
    let legacy = internal.join("native-runs");
    symlink(&dir, &legacy).unwrap();
    refused();
    fs::remove_file(&legacy).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&legacy).unwrap();
    for family in [&dir, &legacy] {
        for suffix in [
            "json",
            "lock",
            "restart.lock.operation",
            "down-hooks.lock",
            "down-hooks.json",
        ] {
            let owner = family.join(format!("{key}.{suffix}"));
            fs::write(&owner, b"retained").unwrap();
            refused();
            assert_eq!(fs::read(&owner).unwrap(), b"retained");
            fs::remove_file(owner).unwrap();
        }
    }
    let candidate = client.candidate().unwrap();
    let retained = candidate
        .state_root
        .join("direct/projects")
        .join(candidate.plan_with_branch(&p.root, None).unwrap().namespace);
    fs::create_dir_all(&retained).unwrap();
    refused();
    assert_eq!(fs::read(&start).unwrap(), b"pending");
    fs::remove_file(start).unwrap();
    running(&mut store);
    for cmd in commands {
        assert!(
            matches!(select(cmd), Some(authored::Decision::Direct)),
            "{cmd:?}"
        );
    }
}
