//! The benchmark generator and archive installer run during fixture setup.
//! Project commands use the standalone CLI with a restricted executable path.
use super::*;

pub(super) fn generate(root: &Path) {
    let ok = Command::new("bun")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .args(["-e", r#"
            import { materializeMultiFileTree } from "./scripts/lib/native-perf-bench.ts";
            // Only this child writes the disposable guest inputs.
            process.umask(0o022);
            const base = process.argv[1];
            for (const [path, dirCount, filesPerDir] of [
                ["shared/generated", 30, 50], ["api/src/generated", 10, 30]
            ]) {
                const result = materializeMultiFileTree({rootDir: base + "/" + path, dirCount, filesPerDir});
                if (result.totalFiles !== dirCount * filesPerDir + 1) process.exit(1);
            }
        "#])
        .arg(root)
        .status().unwrap();
    assert!(ok.success());
}

pub(super) fn prepare(project: &Project) {
    let archive =
        PathBuf::from(env::var_os("HACK_TEST_DIRECT_BUILDKIT").expect("pinned BuildKit archive"));
    assert!(archive.is_absolute() && archive.symlink_metadata().unwrap().is_file());
    let binary = installed_assets(&project.hack).join("native/hack-native");
    // Use the same offline installer and verification as an operator. A
    // project start may use an installed archive but must not fetch it.
    for args in [
        &["direct-vmm", "prepare-home", "--json"][..],
        &[
            "runtime",
            "prepare-oci-builder",
            "--archive",
            archive.to_str().unwrap(),
            "--json",
        ],
    ] {
        let output = project
            .command_at(&binary, &["--candidate-root"])
            .arg(project.root.join("n"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} failed: {}",
            args[1],
            output.status
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["prepared"],
            true
        );
    }
}

#[derive(PartialEq)]
pub(super) struct Receipt {
    path: PathBuf,
    inode: u64,
    changed: (i64, i64),
    bytes: Vec<u8>,
}

impl Receipt {
    pub(super) fn read(project: &Project) -> Self {
        let root = project.root.join("n/.hack-local/artifacts/direct-builds");
        let mut files = fs::read_dir(root)
            .unwrap()
            .map(|item| item.unwrap().path().join("image.json"))
            .filter(|file| file.try_exists().unwrap());
        let path = files.next().expect("expected a local build receipt");
        assert!(files.next().is_none(), "unexpected extra build receipt");
        let meta = path.symlink_metadata().unwrap();
        assert!(meta.is_file() && meta.len() <= 1024);
        let bytes = fs::read(&path).unwrap();
        let receipt = serde_json::from_slice::<Value>(&bytes).unwrap();
        for field in ["config", "manifest"] {
            let id = receipt[field]
                .as_str()
                .unwrap()
                .strip_prefix("sha256:")
                .unwrap();
            assert!(id.len() == 64 && id != "0".repeat(64));
        }
        Self {
            path,
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            bytes,
        }
    }

    pub(super) fn unchanged(&self, project: &Project) {
        assert!(
            *self == Self::read(project),
            "a warm operation replaced the build receipt"
        );
    }

    pub(super) fn refuse_live_change(&self, project: &Project, name: &str, boot: &str) {
        let extra = project.root.join("project/api/src/changed.ts");
        fs::File::create_new(&extra).unwrap();
        let result = project.command(&["restart", "--json"]).output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(1),
            "restart accepted a changed build input"
        );
        let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(reply["error"]["code"], "E_UNEXPECTED");
        assert_eq!(confirmed_boot(project, name), boot);
        fs::remove_file(extra).unwrap();
        self.unchanged(project);
    }
}
