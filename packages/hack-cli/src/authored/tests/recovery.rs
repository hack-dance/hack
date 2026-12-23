use super::*;
use crate::saved::recovery::pool;

fn identity(path: &Path) -> Value {
    let info = fs::metadata(path).unwrap();
    json!({"dev":info.dev(),"ino":info.ino(),"sha256":format!("{:x}", Hex(Sha256::digest(fs::read(path).unwrap())))})
}

#[test]
fn recovery_requires_the_original_pool_checkout_mapping_and_lock() {
    for branch in [None, Some("topic")] {
        let f = Store::for_branch(branch);
        f.save();
        let prefix = f.record.with_extension("");
        let journal = prefix.with_extension("json.recovery.json");
        let lock = prefix.with_extension("lock");
        let owner = lock.join("owner");
        mkdir(&lock);
        write(&owner, b"owner");
        let meta = lock.metadata().unwrap();
        let check = |starting| pool(&f.project, &f.home, branch, &prefix, starting);
        let scope = &f.wire["scope"];
        // TypeScript saves JSON.stringify(store.identity) as a string.
        let encoded = format!(
            r#"{{"projectRoot":{},"projectDir":{},"nativeHome":{},"branch":{},"directories":{}}}"#,
            scope["projectRoot"],
            scope["projectDir"],
            scope["nativeHome"],
            scope["branch"],
            scope["directories"]
        );
        let mut intent = json!({"scope":encoded, "record":{
            "version":1, "kind":"native-authored-project-recovery", "phase":"prepared",
            "ready":{"identity":identity(&f.record),"record":f.wire["record"]},
            "mutation":{"directory":{"dev":meta.dev(),"ino":meta.ino()},"file":identity(&owner)},
            "next_lease":null, "next_mutation":null, "lease_releasing":false, "mutation_releasing":false
        }});
        assert!(check(false).is_none());
        write(&journal, &serde_json::to_vec(&intent).unwrap());
        assert_eq!(check(false), Some(()));
        assert!(check(true).is_none());
        assert!(pool(&f.project, &f.home, Some("other"), &prefix, false).is_none());
        fs::write(&owner, b"changed").unwrap();
        assert!(check(false).is_none());
        fs::write(&owner, b"owner").unwrap();
        assert_eq!(check(false), Some(()));
        fs::write(&f.record, b"{}").unwrap();
        assert!(check(false).is_none());
        fs::remove_file(&f.record).unwrap();
        fs::remove_file(&owner).unwrap();
        assert!(check(false).is_none());
        intent["record"]["mutation_releasing"] = json!(true);
        fs::write(&journal, serde_json::to_vec(&intent).unwrap()).unwrap();
        assert_eq!(check(false), Some(()));
        let other = lock.join("unrelated");
        write(&other, b"unrelated");
        assert!(check(false).is_none());
        fs::remove_file(other).unwrap();
        intent["record"]["mutation_releasing"] = json!(false);
        fs::remove_dir(&lock).unwrap();
        assert!(check(true).is_none());
        let save =
            |intent: &Value| fs::write(&journal, serde_json::to_vec(intent).unwrap()).unwrap();
        intent["record"]["phase"] = json!("complete");
        save(&intent);
        assert!(check(true).is_none());
        intent["record"]["lease_releasing"] = json!(true);
        intent["record"]["mutation_releasing"] = json!(true);
        save(&intent);
        assert_eq!(check(true), Some(()));
        assert_eq!(check(false), Some(()));
        write(
            &prefix.with_extension("json.recovery.json.pending"),
            b"pending",
        );
        assert!(check(true).is_none());
        assert!(check(false).is_none());
    }
}
