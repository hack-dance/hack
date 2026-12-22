use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(token().unwrap());
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn binding() -> Binding {
        Binding {
            engine_id: "engine".into(),
            proxy_id: "a".repeat(64),
            network_id: "b".repeat(64),
        }
    }
    fn owner(name: &str) -> Owner {
        Owner {
            compose_project: name.into(),
            owner_token: "c".repeat(32),
        }
    }
    fn store(&self, name: &str) -> Store {
        Store::open(&self.0, Self::binding(), Self::owner(name)).unwrap()
    }
    fn scope(&self) -> PathBuf {
        self.0.join("compose-routing").join(digest(b"engine"))
    }
    fn path(&self, host: &str) -> PathBuf {
        self.scope()
            .join("claims")
            .join(format!("{}.json", digest(host.as_bytes())))
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
fn sites() -> Vec<String> {
    vec!["a.site.test".into(), "b.site.test".into()]
}
const ID: &str = "12345678123456781234567812345678";

#[test]
fn arm_requires_live_ownership_and_recovery_requires_exact_proof() {
    let root = Root::new();
    let mut s = root.store("first");
    let a = s.acquire(ID, &sites()).unwrap();
    assert!(s.reopen(&a.reference, &sites(), true).is_none());
    assert!(root.store("second").acquire(ID, &sites()).is_none());
    s.arm(&a).unwrap();
    assert!(s.arm(&a).is_none());
    assert!(s.rollback(&a).is_none());
    assert!(s.complete(&a, || false).is_none());
    s.retain(&a).unwrap();
    assert!(s.complete(&a, || true).is_none());
    drop(s);
    let mut next = root.store("first");
    let r = &a.reference;
    next.reopen(r, &sites(), false).unwrap();
    assert!(next.reopen(r, &sites(), true).is_none());
    assert!(
        next.retire(Retirement::Verify(std::slice::from_ref(r)), |_| true)
            .is_none()
    );
    assert!(next.retire(Retirement::Release(&[]), |_| true).is_none());
    let mut wrong = r.clone();
    wrong.intent.ino += 1;
    assert!(
        next.retire(Retirement::Recover(&[wrong]), |_| true)
            .is_none()
    );
    assert!(
        next.retire(Retirement::Recover(std::slice::from_ref(r)), |_| false)
            .is_none()
    );
    assert!(root.store("second").acquire(ID, &sites()).is_none());
    next.retire(Retirement::Recover(std::slice::from_ref(r)), |v| {
        v == sites()
    })
    .unwrap();
    root.store("second").acquire(ID, &sites()).unwrap();
    next.retire(Retirement::Release(&[]), |v| v.is_empty())
        .unwrap();
    assert!(root.path(&sites()[0]).exists());
}

#[test]
fn completed_transition_and_pre_effect_failure_preserve_existing_claims() {
    let root = Root::new();
    let mut s = root.store("first");
    let hosts = sites();
    let a = s.acquire(ID, &hosts[..1]).unwrap();
    let json = serde_json::to_vec(&a.reference).unwrap();
    let r: Reference = serde_json::from_slice(&json).unwrap();
    assert!(r.identifies(ID));
    s.arm(&a).unwrap();
    s.complete(&a, || true).unwrap();
    let first = root.path(&hosts[0]);
    let bytes = fs::read(&first).unwrap();
    let mut next = root.store("first");
    next.reopen(&r, &hosts[..1], true).unwrap();
    assert!(next.reopen(&r, &hosts, true).is_none());
    let second = next.acquire(&token().unwrap(), &hosts).unwrap();
    next.rollback(&second).unwrap();
    assert!(next.arm(&second).is_none());
    assert_eq!(bytes, fs::read(&first).unwrap());
    assert!(!root.path(&hosts[1]).exists());
    let third = next.acquire(&token().unwrap(), &hosts).unwrap();
    next.arm(&third).unwrap();
    next.complete(&third, || true).unwrap();
    next.retire(Retirement::Release(&hosts[1..]), |v| v == &hosts[..1])
        .unwrap();
    assert!(!first.exists());
    assert!(root.path(&hosts[1]).exists());
    next.retire(Retirement::Verify(&[third.reference]), |v| v == &hosts[1..])
        .unwrap();
    assert!(root.path(&hosts[1]).exists());
}
#[test]
fn replaced_claims_cannot_authorize_completion_or_release() {
    for after in [false, true] {
        let root = Root::new();
        let mut s = root.store("first");
        let hosts = sites();
        let a = s.acquire(ID, &hosts).unwrap();
        s.arm(&a).unwrap();
        let replace = || {
            let p = root.path(&hosts[1]);
            let other = root.0.join("other");
            fs::copy(&p, &other).unwrap();
            fs::rename(other, p).unwrap();
            true
        };
        if after {
            s.complete(&a, || true).unwrap();
            assert!(s.retire(Retirement::Release(&[]), |_| replace()).is_none());
        } else {
            assert!(s.complete(&a, replace).is_none());
        }
        assert!(s.inventory().is_none());
        assert!(
            root.store("first")
                .reopen(&a.reference, &hosts, false)
                .is_none()
        );
        assert!(hosts.iter().all(|h| root.path(h).exists()));
    }
}
#[test]
fn rejects_foreign_or_unsafe_claim_paths_and_reordered_or_invalid_names() {
    let root = Root::new();
    let mut s = root.store("first");
    let mut names = sites();
    names.reverse();
    assert!(s.acquire(ID, &names).is_none());
    assert!(s.acquire(ID, &["*.example.test".into()]).is_none());
    assert!(s.acquire(ID, &["single".into()]).is_none());
    let p = root.path(&names[0]);
    symlink(root.0.join("absent"), &p).unwrap();
    assert!(s.acquire(ID, &sites()).is_none());
    assert!(!root.path(&names[1]).exists());
    let d = root.scope().join("claims");
    fs::rename(&d, root.0.join("old")).unwrap();
    fs::create_dir(&d).unwrap();
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(s.acquire(ID, &sites()).is_none());
}

#[test]
#[ignore = "needs the repository's pinned Bun to run the TypeScript owner"]
fn claims_round_trip_through_the_typescript_owner() {
    use std::process::Command;
    let root = Root::new();
    let mut s = root.store("first");
    let hosts = sites();
    let a = s.acquire(ID, &hosts[..1]).unwrap();
    s.arm(&a).unwrap();
    s.complete(&a, || true).unwrap();
    let file = root.0.join("exchange.json");
    fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({
            "owner":Root::owner("first"),"binding":Root::binding(),"reference":a.reference,
            "hostnames":hosts,"generationIdentity":token().unwrap()
        }))
        .unwrap(),
    )
    .unwrap();
    let output=Command::new("bun")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env_clear()
        .env("PATH",std::env::var_os("PATH").unwrap())
        .env("HOME",&root.0)
        .args(["--no-install","-e",r#"
            import {openNativeComposeRouteClaims} from "./src/lib/native-compose-route-claims.ts";
            const file=Bun.env.HOME+"/exchange.json";
            const {owner,binding,reference,hostnames,generationIdentity}=await Bun.file(file).json();
            const store=await openNativeComposeRouteClaims({root:Bun.env.HOME+"/compose-routing",owner,binding});
            try {
                const first=await store.assertHeld(reference);
                if (first.phase!=="complete"||first.hostnames.join()!==hostnames[0]) throw Error("Rust reservation");
                const attempt=await store.acquire({hostnames,generationIdentity});
                await store.markEffectsPossible(attempt);
                await store.complete({attempt,assertTransition:async()=>{}});
                await store.release({keepHostnames:hostnames.slice(1),assertAbsent:async({hostnames:names})=>{
                    if (names.join()!==hostnames[0]) throw Error("unexpected retirement");
                }});
                await Bun.write(file,JSON.stringify(attempt.reference));
            } finally {await store.close();}
        "#]).output().unwrap();
    assert!(
        output.status.success(),
        "TypeScript failed to reopen or transition the Rust claim"
    );
    let next: Reference = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(!root.path(&hosts[0]).exists());
    assert!(root.path(&hosts[1]).exists());
    s.reopen(&next, &hosts, true).unwrap();
    s.retire(Retirement::Release(&[]), |v| v == &hosts[1..])
        .unwrap();
    assert!(!root.path(&hosts[1]).exists());
}
