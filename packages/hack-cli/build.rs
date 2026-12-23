use std::{env, fs, io};

/// Cargo can build the CLI without a JavaScript runtime or a package install.
/// Packaging may replace the source version with an exact release tag.
fn main() -> io::Result<()> {
    // During the migration, the CLI is also built against release lines
    // whose paired runtime predates the Direct VMM project protocol.
    println!("cargo:rustc-check-cfg=cfg(direct_project)");
    println!("cargo:rustc-check-cfg=cfg(direct_authored)");
    println!("cargo:rustc-check-cfg=cfg(direct_authored_builds)");
    println!("cargo:rustc-check-cfg=cfg(direct_stream)");
    println!("cargo:rustc-check-cfg=cfg(direct_finite)");
    println!("cargo:rustc-check-cfg=cfg(direct_processes)");
    println!("cargo:rerun-if-changed=../runtime-core/src/provider/mod.rs");
    // When switching back to a runtime without this protocol, the
    // disappearance of the implementation must invalidate the cached cfg.
    // Watching a missing file on older release lines would force a rebuild.
    let direct = "../runtime-core/src/provider/direct_project/mod.rs";
    if std::path::Path::new(direct).is_file() {
        println!("cargo:rerun-if-changed={direct}");
        println!("cargo:rustc-cfg=direct_project");
        let authored = "../runtime-core/src/provider/direct_project/authored.rs";
        if std::path::Path::new(authored).is_file() {
            println!("cargo:rerun-if-changed={authored}");
            println!("cargo:rustc-cfg=direct_authored");
            println!("cargo:rerun-if-changed=../runtime-core/src/project/native.rs");
            if std::path::Path::new("../runtime-core/src/project/native/builds.rs").is_file() {
                println!("cargo:rustc-cfg=direct_authored_builds");
            }
            // The host protocols landed after image-only authored projects.
            // Watch the declarations so a change of paired runtime in either
            // direction invalidates the capability checks in the same build.
            let selection = "../runtime-core/src/provider/graph/native/selection.rs";
            println!("cargo:rerun-if-changed={selection}");
            let source = fs::read_to_string(selection)?;
            let provides = |name: &str| {
                let signature = format!("pub fn preview_direct_{name}(");
                source.lines().any(|line| line.starts_with(&signature))
            };
            if provides("finite") {
                println!("cargo:rustc-cfg=direct_finite");
                if provides("processes") {
                    println!("cargo:rustc-cfg=direct_processes");
                }
            }
            let attach = "../runtime-core/src/provider/direct_project/attach.rs";
            let runner = "../hack-vmm/src/stack_runner/attach.rs";
            println!("cargo:rerun-if-changed=../hack-vmm/src/stack_runner.rs");
            if std::path::Path::new(attach).is_file() && std::path::Path::new(runner).is_file() {
                println!("cargo:rerun-if-changed={attach}");
                println!("cargo:rerun-if-changed={runner}");
                println!("cargo:rustc-cfg=direct_stream");
            }
        }
    }
    println!("cargo:rerun-if-changed=../../package.json");
    println!("cargo:rerun-if-changed=../runtime-core/provider-pins.json");
    println!("cargo:rerun-if-env-changed=HACK_CLI_BUILD_VERSION");
    let package: serde_json::Value = serde_json::from_slice(&fs::read("../../package.json")?)?;
    let version = env::var("HACK_CLI_BUILD_VERSION").unwrap_or_default();
    let value = if version.is_empty() {
        package["version"].as_str().expect("package version")
    } else {
        &version
    };
    let version = semver::Version::parse(value).map_err(io::Error::other)?;
    println!("cargo:rustc-env=HACK_CLI_VERSION={version}");
    planet()
}

// Use the repository's generated frames. Decode only their transport at
// build time so playing a clip needs neither a JavaScript engine nor a GIF
// viewer. A generator format change must fail the build, not ship no frames.
fn planet() -> io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::path::PathBuf;
    let path = "../../src/ui/planet-animations.data.ts";
    println!("cargo:rerun-if-changed={path}");
    let source = fs::read_to_string(path)?;
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let invalid = || io::Error::other("unexpected generated planet animation format");
    let mut entries = source.split("name: \"").skip(1);
    for name in ["cut", "mash"] {
        let entry = entries.next().ok_or_else(invalid)?;
        let (meta, data) = entry
            .split_once("framesGzipBase64: [")
            .ok_or_else(invalid)?;
        if !meta.starts_with(&format!("{name}\",")) || !meta.contains("fps: 20,") {
            return Err(invalid());
        }
        let (body, _) = data.split_once("].join(\"\")").ok_or_else(invalid)?;
        let parts: Vec<String> = serde_json::from_str(&format!("[{body}]"))?;
        let bytes = STANDARD.decode(parts.concat()).map_err(io::Error::other)?;
        if !bytes.starts_with(&[0x1f, 0x8b]) {
            return Err(invalid());
        }
        fs::write(out.join(format!("{name}.gz")), bytes)?;
    }
    if entries.next().is_some() {
        return Err(invalid());
    }
    Ok(())
}
