use std::{fs, path::Path};

pub(super) const WEB: &str = "examples/configs/web-postgres";
pub(super) const MULTI: &str = "scripts/fixtures/perf-multiservice";

pub(super) fn copy(source: &str, root: &Path, images: bool) {
    let files: &[&str] = if images {
        &[
            ".hack/docker-compose.yml",
            ".hack/hack.config.json",
            "api/Dockerfile",
            "api/src/server.ts",
            "migrate/migrate.ts",
            "web/server.ts",
            "worker/worker.ts",
        ]
    } else {
        &[
            ".hack/docker-compose.yml",
            ".hack/hack.config.json",
            ".hack/hack.env.default.yaml",
            "bun.lock",
            "package.json",
            "src/server.ts",
        ]
    };
    copy_files(source, root, files);
}

pub(super) fn copy_files(source: &str, root: &Path, files: &[&str]) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(source);
    for name in files {
        let target = root.join(name);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let source = path.join(name);
        assert!(source.symlink_metadata().unwrap().is_file());
        fs::copy(source, target).unwrap();
    }
}
// Exercise the image path independently from local Dockerfile admission.
pub(super) fn use_prebuilt_api(root: &Path) {
    let path = root.join(".hack/docker-compose.yml");
    let mut doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_slice(&fs::read(&path).unwrap()).unwrap();
    let api = &mut doc["services"]["api"];
    api.as_mapping_mut().unwrap().remove("build");
    api["image"] = "oven/bun:1.4.4-slim".into();
    api["working_dir"] = "/srv".into();
    api["volumes"] = serde_yaml_ng::from_str("[\"../api:/srv:ro\"]").unwrap();
    api["command"] = serde_yaml_ng::from_str("[bun, /srv/src/server.ts]").unwrap();
    fs::write(path, serde_yaml_ng::to_string(&doc).unwrap()).unwrap();
}

/// The smallest useful stack without builds, volumes or bind mounts.
#[allow(dead_code)]
pub(super) fn images_only(root: &Path) {
    let dir = root.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("hack.config.json"), r#"{"name":"images"}"#).unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  cache:\n    image: redis:7-alpine\n  web:\n    image: oven/bun:1.4.4-slim\n    depends_on: [cache]\n    command: [bun, --version]\n    ports: [\"41000:3000\"]\n",
    )
    .unwrap();
}
