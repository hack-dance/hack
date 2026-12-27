use super::*;
use std::os::unix::fs::symlink;

#[test]
fn pull_resolves_only_parent_aliases_and_observes_retargeting() {
    let (_base, project, home) = fixture();
    let (_second, other, other_home) = fixture();
    let parent = home.parent().unwrap();
    let alias = parent.join("link");
    symlink(parent, &alias).unwrap();
    let named = alias.join("project");
    let selected = alias.join("native");
    let args = |path: &Path| {
        CLI.parse(&["pull", "--path", path.to_str().unwrap()].map(Into::into))
            .unwrap()
    };
    let cmd = args(&named);
    let start = project.origin(&cmd);
    assert_eq!(start, project.root);
    assert_eq!(Project::select_direct(&cmd).unwrap(), project);
    assert_eq!(physical_home(&selected).unwrap(), home);

    let fresh = alias.join("new/nested/home");
    assert_eq!(
        physical_home(&fresh).unwrap(),
        parent.join("new/nested/home")
    );
    assert!(!parent.join("new").exists());

    fs::remove_file(&alias).unwrap();
    symlink(other_home.parent().unwrap(), &alias).unwrap();
    assert_ne!(project.origin(&cmd), start);
    assert_eq!(Project::select_direct(&cmd).unwrap(), other);
    assert_eq!(physical_home(&selected).unwrap(), other_home);

    let leaf = parent.join("leaf");
    symlink(&project.root, &leaf).unwrap();
    assert_ne!(project.origin(&args(&leaf)), project.root);
    for suffix in ["", "/", "/.", "/./"] {
        let named_leaf = std::path::PathBuf::from(format!("{}{suffix}", leaf.display()));
        assert!(physical_home(&named_leaf).is_none(), "home suffix {suffix}");
        assert_eq!(project.engine_origin(&args(&named_leaf)), project.root);
        assert_ne!(
            project.origin(&args(&named_leaf)),
            project.root,
            "project suffix {suffix}"
        );
        let parent_only = std::path::PathBuf::from(format!("{}{suffix}", selected.display()));
        assert_eq!(physical_home(&parent_only).unwrap(), other_home);
        let project_alias = std::path::PathBuf::from(format!("{}{suffix}", named.display()));
        assert_eq!(other.origin(&args(&project_alias)), other.root);
    }
    fs::remove_file(&leaf).unwrap();
    symlink(parent.join("missing"), &leaf).unwrap();
    assert!(physical_home(&leaf).is_none());
    assert!(physical_home(&leaf.join("new/home")).is_none());
    assert!(physical_home(&parent.join("new/../native")).is_none());
    let file = parent.join("file");
    fs::write(&file, b"").unwrap();
    assert!(physical_home(&file).is_none());
    assert!(physical_home(&file.join("native")).is_none());
}

// Rechecking at response time can discard a reply but cannot undo delivery.
#[test]
fn exec_reselects_the_checkout_after_preparing_private_input() {
    let (_base, project, home) = fixture();
    let child = project.root.join("nested");
    fs::create_dir(&child).unwrap();
    let cmd = CLI
        .parse(
            &[
                "exec",
                "--path",
                child.to_str().unwrap(),
                "web",
                "--",
                "true",
            ]
            .map(Into::into),
        )
        .unwrap();
    let mut store = Store::open(&project, &home, None, true).unwrap();
    let run = running(&mut store);
    let path = respond(
        &project.root,
        "printf x >> received; cat >/dev/null; echo '{}'",
    );
    let signal = AtomicUsize::new(0);
    let validate =
        || (project.unchanged() && Project::select_direct(&cmd)? == project).then_some(());
    let client = Client {
        project: &project,
        branch: None,
        home: &home,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &validate,
        authority: &|| Some(()),
    };
    let calls = project.root.join("received");
    let send = |confirm: fn(&Path)| -> Option<Value> {
        client.request_checked(&store, &run, "exec", json!({"service":"web"}), None, || {
            confirm(&child);
            Some(())
        })
    };
    assert!(send(|_| {}).is_some());
    assert_eq!(fs::read(&calls).unwrap(), b"x");
    assert!(
        send(|root| {
            fs::create_dir(root.join(".hack")).unwrap();
            fs::write(root.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        })
        .is_none()
    );
    assert!(project.unchanged());
    assert_eq!(Project::select_direct(&cmd).unwrap().root, child);
    assert_eq!(
        fs::read(calls).unwrap(),
        b"x",
        "sent a command to the previous checkout"
    );
}
