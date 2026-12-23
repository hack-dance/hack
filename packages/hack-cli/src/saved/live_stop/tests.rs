use super::*;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
};

struct Store(PathBuf);

impl Store {
    fn new() -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("stop-bind-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }

    fn record(&self, name: &str, value: &Value) -> Record {
        let path = self.0.join(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        Record::read(&path, RECORD_LIMIT).unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pin(file: &Record) -> Value {
    json!({
        "path":file.path,
        "dev":file.before.dev(),
        "ino":file.before.ino(),
        "sha256":format!("{:x}", Hex(Sha256::digest(&file.bytes))),
    })
}

#[test]
fn bind_requires_the_owner_and_all_three_files_then_proves_removal() {
    let store = Store::new();
    let root = &store.0;
    let run = "a".repeat(32);
    let id = Id::from(&fs::metadata(root).unwrap());
    let identity = format!(
        r#"{{"projectRoot":{0},"projectDir":{0},"nativeHome":{0},"branch":null,"directories":[{1},{1},{1}]}}"#,
        serde_json::to_string(root).unwrap(),
        serde_json::to_string(&id).unwrap()
    );
    let scope: Value = serde_json::from_str(&identity).unwrap();
    let ready = store.record("ready", &json!({"scope": scope}));
    let start = store.record("start", &json!({"start": true}));
    let source = store.record("source", &json!({"selected": true}));
    let image = json!({"dev":"1","ino":"2","path":"/fixture"});
    let control = json!({
        "kind":"native-authored-live-stop", "version":2, "mode":"no-host",
        "scope":identity,"run":run,"port":1234,"token":"a".repeat(64),
        "ready":pin(&ready),"start":pin(&start),"source":pin(&source),
        "original":{
            "platform":"darwin", "boot":"10000000-0000-0000-0000-000000000000",
            "state":"live","birth":"Mon Oct 9 13:24:15 2026","group":88, "pid":88,
            "parent":77, "session":"88","uid":501,"executable":"/fixture",
            "image":image,"selected":image
        }
    });
    for (field, bad) in [
        ("/scope", json!("another")),
        ("/run", json!("b".repeat(32))),
        ("/ready/path", json!("/unrelated")),
        ("/start/dev", json!(MAX_SAFE_INTEGER + 1)),
        ("/source/sha256", json!("invalid")),
        ("/mode", json!("hooks")),
        ("/port", json!(0)),
        ("/token", json!("a".repeat(65))),
        (
            "/original/boot",
            json!("00000000-0000-0000-0000-000000000000"),
        ),
        ("/original/session", json!("77")),
        ("/original/parent", json!(0)),
        ("/original/birth", json!("unreadable")),
        ("/original/selected/ino", json!("0")),
    ] {
        let mut bad_control = control.clone();
        *bad_control.pointer_mut(field).unwrap() = bad;
        let file = store.record("live", &bad_control);
        assert!(
            bind(&run, &ready, &start, &source, &file).is_none(),
            "{field}"
        );
    }
    let live = store.record("live", &control);
    let endpoint = bind(&run, &ready, &start, &source, &live).unwrap();
    assert_eq!(endpoint.port(), 1234);
    let request: Value = serde_json::from_slice(endpoint.request()).unwrap();
    assert!(
        request["kind"] == "native-authored-stop"
            && request["run"] == run
            && request.as_object().unwrap().len() == 3
    );
    let blocker = root.join("lock");
    let selection = Selection {
        environment: None,
        dirs: vec![Directory::hold(root, true).unwrap()],
        records: vec![ready, start, source, live],
        missing: vec![blocker.clone()],
        receipt: None,
        run: Some(run),
        detached: true,
        pending: false,
        prefix: root.join("fixture"),
    };
    assert!(selection.check().is_some());
    fs::write(&blocker, []).unwrap();
    assert!(selection.check().is_none());
    assert!(selection.removed(&endpoint).is_none());
    fs::remove_file(&blocker).unwrap();
    for path in &endpoint.retired {
        assert!(selection.removed(&endpoint).is_none());
        fs::remove_file(path).unwrap();
    }
    assert!(selection.check().is_none());
    assert!(selection.removed(&endpoint).is_some());
    fs::write(&blocker, []).unwrap();
    assert!(selection.removed(&endpoint).is_none());
    fs::remove_file(&blocker).unwrap();
    fs::write(&endpoint.retired[0], []).unwrap();
    assert!(selection.removed(&endpoint).is_none());
}
