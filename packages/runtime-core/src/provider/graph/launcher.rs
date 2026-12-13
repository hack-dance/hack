//! Feature-gated static launcher; no resident wrapper or runtime credential provider.
use super::process_refusals::Refused;
use super::*;
use crate::error::ProcessField;
#[cfg(feature = "environment-launcher")]
use base64::Engine as _;
#[cfg(feature = "environment-launcher")]
use sha2::{Digest, Sha256};

#[cfg(feature = "environment-launcher")]
fn current_hash() -> &'static str {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/environment-launcher"));
        format!("{:x}", crate::Hex(Sha256::digest(bytes)))
    })
}
#[cfg(feature = "environment-launcher")]
pub(super) fn current_source() -> String {
    format!("/storage/hack-environment-launcher/{}", current_hash())
}
#[cfg(feature = "environment-launcher")]
fn launcher_input() -> Result<&'static str, CandidateError> {
    static INPUT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let input = INPUT.get_or_init(|| {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/environment-launcher"));
        use std::io::Write;
        let mut compressed =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        compressed.write_all(bytes).expect("in-memory gzip write");
        base64::engine::general_purpose::STANDARD
            .encode(compressed.finish().expect("in-memory gzip finish"))
    });
    if input.len() > 56 * 1024 {
        return Err(error(
            "environment_launcher_budget",
            "Compressed launcher exceeds the bounded transport profile.",
        ));
    }
    Ok(input)
}
#[cfg(feature = "environment-launcher")]
pub(super) fn publish(engine: &Engine<'_>) -> Result<String, CandidateError> {
    let hash = current_hash();
    // Verify on-guest presence and content digest without uploading the
    // ~50 KiB payload on warm starts; never trust an unverified host cache.
    publish_with(hash, launcher_input, |script, args, input| {
        engine.guest().execute(script, args, input)
    })?;
    Ok(current_source())
}
#[cfg(any(feature = "environment-launcher", test))]
fn publish_with<'a>(
    hash: &str,
    payload: impl FnOnce() -> Result<&'a str, CandidateError>,
    mut execute: impl FnMut(&str, &[&str], Option<&str>) -> Result<String, CandidateError>,
) -> Result<(), CandidateError> {
    match execute(CHECK_PUBLISHED, &[hash], None)?.as_str() {
        "present\n" => return Ok(()),
        "missing\n" => {}
        _ => {
            return Err(error(
                "environment_launcher",
                "Launcher integrity check returned an unexpected response.",
            ));
        }
    }
    let input = payload()?;
    let output = execute(PUBLISH, &[hash], Some(input))?;
    if output != "launcher-ready-v1\n" {
        return Err(error(
            "environment_launcher",
            "Launcher publication was not confirmed.",
        ));
    }
    Ok(())
}
#[cfg(any(feature = "environment-launcher", test))]
const CHECK_PUBLISHED: &str = r#"
set -eu
exec 2>/dev/null
root=/storage/hack-environment-launcher
if test ! -e "$root" && test ! -L "$root"; then
 printf 'missing\n'
 exit 0
fi
test ! -L "$root"
test -d "$root"
test "$(stat -c %u:%g:%a "$root")" = 0:0:755
file="$root/$1"
if test ! -e "$file" && test ! -L "$file"; then
 printf 'missing\n'
 exit 0
fi
test ! -L "$file"
test -f "$file"
test -x "$file"
test "$(stat -c %u:%g:%a:%h "$file")" = 0:0:555:1
test "$(sha256sum "$file" | cut -d' ' -f1)" = "$1"
printf 'present\n'
"#;
#[cfg(all(test, feature = "environment-launcher"))]
fn transport(bytes: &[u8]) -> Result<String, CandidateError> {
    use std::io::Write;
    let mut compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    compressed.write_all(bytes).map_err(state::io)?;
    let input =
        base64::engine::general_purpose::STANDARD.encode(compressed.finish().map_err(state::io)?);
    if input.len() > 56 * 1024 {
        return Err(error(
            "environment_launcher_budget",
            "Compressed launcher exceeds the bounded transport profile.",
        ));
    }
    Ok(input)
}
#[cfg(any(feature = "environment-launcher", test))]
const PUBLISH: &str = r#"
(
set -eu
umask 077
root=/storage/hack-environment-launcher
test ! -L "$root"
if test ! -e "$root"; then mkdir -m 755 "$root"; fi
test "$(stat -c %u:%g:%a "$root")" = 0:0:755
file="$root/$1"
test ! -L "$file"
if test ! -e "$file"; then
 test ! -L "$file.pending"
 if test ! -e "$file.pending"; then base64 -d | gzip -d > "$file.pending"; else cat >/dev/null; fi
 test -f "$file.pending"
 test "$(stat -c %u:%g:%h "$file.pending")" = 0:0:1
 test "$(sha256sum "$file.pending" | cut -d' ' -f1)" = "$1"
 chmod 555 "$file.pending"
 mv "$file.pending" "$file"
else
 cat >/dev/null
fi
test -f "$file"
test "$(stat -c %u:%g:%a:%h "$file")" = 0:0:555:1
test "$(sha256sum "$file" | cut -d' ' -f1)" = "$1"
) >/dev/null 2>&1
printf 'launcher-ready-v1\n'
"#;

/// Ownership for private files and helper execs, not Docker's resolved application
/// group. UID-only User remains unchanged in create config so the Engine resolves
/// its image passwd/group semantics; mode0400 payload access depends only on UID.
pub(super) fn identity(config: &Value) -> Result<(u32, u32), CandidateError> {
    let user = match config.get("User") {
        None | Some(Value::Null) => "0:0",
        Some(Value::String(user)) if user.is_empty() => "0:0",
        Some(Value::String(user)) => user,
        _ => {
            return Err(error(
                "environment_user",
                "A numeric image or Compose user is required; values omitted.",
            ));
        }
    };
    let (uid, gid) = user.split_once(':').unwrap_or((user, "0"));
    let parse = |v: &str| -> Result<u32, CandidateError> {
        if v.is_empty() || v.len() > 10 || !v.bytes().all(|b| b.is_ascii_digit()) {
            return Err(error("environment_user", "Invalid numeric UID:GID."));
        }
        v.parse::<u32>()
            .ok()
            .filter(|v| *v <= i32::MAX as u32)
            .ok_or_else(|| error("environment_user", "Invalid numeric UID:GID."))
    };
    Ok((parse(uid)?, parse(gid)?))
}

/// Wrapper admission for one materialized process (see
/// `image_process::apply_private`). Executables may be absolute, relative to
/// the working directory, or bare names: the wrapper resolves a bare name
/// through the container's PATH at exec time, as Docker does. Each refusal
/// names the field it concerns.
pub(super) fn validate(config: &Value) -> Result<(), Refused> {
    identity(config).map_err(|error| Refused {
        field: ProcessField::User,
        error,
    })?;
    // `attach` and the release barrier run `Entrypoint ++ Cmd`, where a missing
    // Cmd is empty. A command-only process has an explicit empty entrypoint.
    let cmd = config["Cmd"].as_array().map_or(&[][..], Vec::as_slice);
    let explicit = config["Entrypoint"].as_array().is_some_and(|entry| {
        entry
            .first()
            .or_else(|| cmd.first())
            .and_then(Value::as_str)
            .is_some_and(super::image_process::executable)
            && entry.iter().chain(cmd).all(Value::is_string)
    });
    if !explicit {
        return Err(Refused::new(
            ProcessField::Entrypoint,
            "environment_entrypoint",
            "Environment delivery requires an explicit entrypoint or command that names an executable.",
        ));
    }
    if config["StopSignal"]
        .as_str()
        .is_some_and(|s| !["SIGTERM", "SIGINT", "SIGQUIT", "SIGKILL"].contains(&s))
    {
        return Err(Refused::new(
            ProcessField::StopSignal,
            "environment_entrypoint",
            "Environment delivery supports only SIGTERM, SIGINT, SIGQUIT or SIGKILL stop signals.",
        ));
    }
    validate_health(config)?;
    for mount in config["HostConfig"]["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let target = mount["Target"].as_str().unwrap_or("");
        if ["/run", "/"].contains(&target) || target.starts_with("/run/hack-environment") {
            return Err(Refused::new(
                ProcessField::Mounts,
                "environment_mount",
                "A mount overlaps reserved environment paths.",
            ));
        }
    }
    Ok(())
}
fn validate_health(config: &Value) -> Result<(), Refused> {
    let Some(health) = config.get("Healthcheck") else {
        return Ok(());
    };
    let test = health["Test"].as_array().ok_or_else(|| {
        Refused::new(
            ProcessField::Healthcheck,
            "environment_health",
            "An explicit CMD health check is required.",
        )
    })?;
    if test == &vec![json!("NONE")] {
        return Ok(());
    }
    if test.len() < 2
        || test[0] != "CMD"
        || !test[1]
            .as_str()
            .is_some_and(super::image_process::executable)
        || !test.iter().all(Value::is_string)
    {
        return Err(Refused::new(
            ProcessField::Healthcheck,
            "environment_health",
            "Environment health delivery requires an exec-form CMD test that names an executable.",
        ));
    }
    Ok(())
}
pub(super) fn attach(config: &mut Value, path: &str, launcher: &str) -> Result<(), CandidateError> {
    validate(config).map_err(Refused::into_error)?;
    // Preserve Docker's numeric UID-only group lookup and supplemental groups.
    identity(config)?;
    if config["Healthcheck"]["Test"][0] == "CMD" {
        let mut test = vec![
            json!("CMD"),
            json!("/run/hack-environment-launcher"),
            json!("--health"),
            json!("/run/hack-environment.json"),
            json!("/run/hack-environment.expires"),
        ];
        test.extend(
            config["Healthcheck"]["Test"].as_array().unwrap()[1..]
                .iter()
                .cloned(),
        );
        config["Healthcheck"]["Test"] = json!(test);
    } else {
        config["Healthcheck"] = json!({"Test":["NONE"]});
    }
    let mut command = config["Entrypoint"].as_array().unwrap().clone();
    command.extend(config["Cmd"].as_array().into_iter().flatten().cloned());
    let mut entry = vec![
        json!("/run/hack-environment-launcher"),
        json!("/run/hack-environment.json"),
        json!("/run/hack-environment.expires"),
    ];
    entry.extend(command);
    config["Entrypoint"] = json!(entry);
    config["Cmd"] = json!([]);
    let expiry = format!(
        "{}/expires",
        path.rsplit_once('/').expect("verified path").0
    );
    let mounts = config["HostConfig"]["Mounts"]
        .as_array_mut()
        .expect("compiled mounts");
    for (source, target) in [
        (path, "/run/hack-environment.json"),
        (expiry.as_str(), "/run/hack-environment.expires"),
        (launcher, "/run/hack-environment-launcher"),
    ] {
        mounts.push(json!({"Type":"bind","Source":source,"Target":target,"ReadOnly":true,"BindOptions":{"Propagation":"rprivate"}}));
    }
    Ok(())
}

fn file_refused() -> CandidateError {
    error(
        "environment_file_mount",
        "A private file target is reserved or overlaps another container mount; values omitted.",
    )
}
/// Container paths already claimed by compiled mounts and tmpfs entries.
fn claimed_targets(config: &Value) -> Vec<String> {
    let mut targets: Vec<String> = config["HostConfig"]["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|mount| mount["Target"].as_str().unwrap_or("").to_owned())
        .collect();
    if let Some(tmpfs) = config["HostConfig"]["Tmpfs"].as_object() {
        targets.extend(tmpfs.keys().cloned());
    }
    targets
}
/// Private file targets must be reserved-free absolute paths that neither equal, contain
/// nor sit under any compiled mount or tmpfs target. A target that cannot be parsed refuses.
pub(super) fn validate_files(config: &Value, targets: &[&str]) -> Result<(), CandidateError> {
    let claimed = claimed_targets(config);
    for target in targets {
        if !crate::provider::environment::file_target(target)
            || claimed.iter().any(|other| {
                other.is_empty()
                    || other == target
                    || crate::provider::environment::within(target, other)
                    || crate::provider::environment::within(other, target)
            })
        {
            return Err(file_refused());
        }
    }
    Ok(())
}
/// Bind each verified allocation member read-only at its declared target. Called after
/// `attach` for wrapped services, so reserved launcher binds are also checked.
pub(super) fn attach_files(
    config: &mut Value,
    files: &[(String, String)],
) -> Result<(), CandidateError> {
    if files.is_empty() {
        return Ok(());
    }
    let targets: Vec<&str> = files.iter().map(|(_, target)| target.as_str()).collect();
    validate_files(config, &targets)?;
    let mounts = config["HostConfig"]["Mounts"]
        .as_array_mut()
        .ok_or_else(file_refused)?;
    for (source, target) in files {
        mounts.push(json!({"Type":"bind","Source":source,"Target":target,"ReadOnly":true,"BindOptions":{"Propagation":"rprivate"}}));
    }
    Ok(())
}

#[cfg(not(feature = "environment-launcher"))]
pub(super) fn publish(_: &Engine<'_>) -> Result<String, CandidateError> {
    Err(error(
        "environment_launcher_disabled",
        "Build with the environment-launcher feature for experimental delivery.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> Value {
        json!({"Entrypoint":["/bin/app","--flag"],"Cmd":["space argument"],"User":"1001:1002","HostConfig":{"Init":true,"Mounts":[]}})
    }
    #[test]
    fn adapter_preserves_argv_and_identity_without_environment_values() {
        let mut value = config();
        attach(&mut value, "/run/slot/values.json", "/storage/launcher").unwrap();
        assert_eq!(
            value["Entrypoint"],
            json!([
                "/run/hack-environment-launcher",
                "/run/hack-environment.json",
                "/run/hack-environment.expires",
                "/bin/app",
                "--flag",
                "space argument"
            ])
        );
        assert_eq!(value["User"], "1001:1002");
        assert_eq!(value["Cmd"], json!([]));
        assert!(value.get("Env").is_none());
        assert_eq!(value["Healthcheck"]["Test"], json!(["NONE"]));
        assert!(
            value["HostConfig"]["Mounts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["ReadOnly"] == true)
        );
    }
    #[test]
    fn adapter_preserves_public_image_environment_and_explicit_overrides() {
        let mut value = config();
        // Represents the engine's merged public image defaults and Compose overrides;
        // attaching private delivery must not replace that inherited environment.
        let public = json!(["PATH=/usr/local/bin:/usr/bin:/bin", "MODE=compose"]);
        value["Env"] = public.clone();
        attach(&mut value, "/run/slot/values.json", "/storage/launcher").unwrap();
        assert_eq!(value["Env"], public);
        assert_eq!(value["Entrypoint"][3], "/bin/app");
        assert_eq!(value["Entrypoint"][5], "space argument");
    }
    #[test]
    fn adapter_runs_a_command_only_process_as_the_same_argv() {
        let mut value = config();
        value["Entrypoint"] = json!([]);
        value["Cmd"] = json!(["python", "-u", "-m", "http.server"]);
        attach(&mut value, "/run/slot/values.json", "/storage/launcher").unwrap();
        assert_eq!(
            value["Entrypoint"],
            json!([
                "/run/hack-environment-launcher",
                "/run/hack-environment.json",
                "/run/hack-environment.expires",
                "python",
                "-u",
                "-m",
                "http.server"
            ])
        );
        assert_eq!(value["Cmd"], json!([]));
    }
    #[test]
    fn health_delivery_preserves_command_and_timing_and_refuses_shells() {
        let mut value = config();
        value["Healthcheck"] = json!({"Test":["CMD","/bin/check","space argument"],"Interval":1000000000,"Timeout":2000000000,"Retries":3});
        attach(&mut value, "/run/slot/values.json", "/storage/launcher").unwrap();
        assert_eq!(
            value["Healthcheck"]["Test"],
            json!([
                "CMD",
                "/run/hack-environment-launcher",
                "--health",
                "/run/hack-environment.json",
                "/run/hack-environment.expires",
                "/bin/check",
                "space argument"
            ])
        );
        assert_eq!(value["Healthcheck"]["Interval"], 1000000000);
        assert_eq!(value["Healthcheck"]["Timeout"], 2000000000);
        assert_eq!(value["Healthcheck"]["Retries"], 3);
        // apply_private turns CMD-SHELL into the exec form Docker runs first.
        for test in [
            json!(["CMD-SHELL", "echo ok"]),
            json!(["CMD"]),
            json!(["CMD", "/bin/check", 5]),
            json!(["CMD", ""]),
        ] {
            value["Healthcheck"]["Test"] = test;
            let refused = validate(&value).unwrap_err();
            assert_eq!(refused.field, ProcessField::Healthcheck);
            assert_eq!(refused.error.code, "environment_health");
        }
    }
    #[test]
    fn relative_entrypoint_and_health_names_are_kept_for_container_path_lookup() {
        let mut value = config();
        value["Entrypoint"] = json!(["docker-entrypoint.sh"]);
        value["Cmd"] = json!(["mysqld"]);
        value["Healthcheck"] = json!({"Test":["CMD","mysqladmin","ping"]});
        attach(&mut value, "/run/slot/values.json", "/storage/launcher").unwrap();
        assert_eq!(
            value["Entrypoint"],
            json!([
                "/run/hack-environment-launcher",
                "/run/hack-environment.json",
                "/run/hack-environment.expires",
                "docker-entrypoint.sh",
                "mysqld"
            ])
        );
        assert_eq!(
            value["Healthcheck"]["Test"],
            json!([
                "CMD",
                "/run/hack-environment-launcher",
                "--health",
                "/run/hack-environment.json",
                "/run/hack-environment.expires",
                "mysqladmin",
                "ping"
            ])
        );
    }
    #[test]
    fn uid_only_keeps_engine_group_resolution_while_private_files_use_owner_uid() {
        let mut value = config();
        value["User"] = json!("1001");
        assert_eq!(identity(&value).unwrap(), (1001, 0));
        attach(&mut value, "/private/payload", "/private/launcher").unwrap();
        assert_eq!(value["User"], "1001");
        for invalid in [json!(true), json!(1), json!("1001:staff"), json!("-1")] {
            value["User"] = invalid;
            assert!(identity(&value).is_err());
        }
    }
    #[test]
    fn private_files_bind_read_only_after_launcher_mounts_and_refuse_overlap() {
        let mut value = config();
        value["HostConfig"]["Mounts"] = json!([{"Type":"volume","Target":"/data"}]);
        attach(&mut value, "/run/slot/values.json", "/storage/launcher").unwrap();
        let files = vec![(
            "/run/slot/files/credential.json".to_owned(),
            "/config/credential.json".to_owned(),
        )];
        attach_files(&mut value, &files).unwrap();
        let mounts = value["HostConfig"]["Mounts"].as_array().unwrap();
        assert_eq!(
            mounts.last().unwrap(),
            &json!({"Type":"bind","Source":"/run/slot/files/credential.json","Target":"/config/credential.json","ReadOnly":true,"BindOptions":{"Propagation":"rprivate"}})
        );
        // Files-only services keep their process; only the bind is added.
        let mut plain = config();
        attach_files(&mut plain, &files).unwrap();
        assert_eq!(plain["Entrypoint"], config()["Entrypoint"]);
        assert_eq!(plain["HostConfig"]["Mounts"].as_array().unwrap().len(), 1);
        for (claimed, target) in [
            ("/config/credential.json", "/config/credential.json"),
            ("/config", "/config/credential.json"),
            ("/config/credential.json/inner", "/config/credential.json"),
            ("/", "/config/credential.json"),
            ("", "/config/credential.json"),
        ] {
            let mut value = config();
            value["HostConfig"]["Mounts"] = json!([{"Type":"bind","Target":claimed}]);
            assert_eq!(
                validate_files(&value, &[target]).err().unwrap().code,
                "environment_file_mount"
            );
        }
        let mut value = config();
        value["HostConfig"]["Tmpfs"] = json!({"/tmp":"rw"});
        assert!(validate_files(&value, &["/tmp/credential.json"]).is_err());
        assert!(validate_files(&value, &["/tmpfile"]).is_ok());
        for target in [
            "/",
            "relative",
            "/run/credential",
            "/var/run/credential",
            "/proc/credential",
            "/sys",
            "/dev/shm/key",
            "/config/../etc/passwd",
            "/config//key",
            "/config/key/",
            "/config/./key",
        ] {
            assert!(validate_files(&config(), &[target]).is_err(), "{target}");
        }
        let mut value = config();
        value["HostConfig"]["Mounts"] = json!(null);
        assert!(attach_files(&mut value, &files).is_err());
    }
    #[test]
    fn ambiguous_users_health_exec_and_mount_collisions_refuse_before_attachment() {
        for user in ["bun", "-1:2", "1:4294967295", "1:", "1:2:3"] {
            let mut value = config();
            value["User"] = json!(user);
            assert!(validate(&value).is_err());
        }
        for target in ["/", "/run", "/run/hack-environment.json"] {
            let mut value = config();
            value["HostConfig"]["Mounts"] = json!([{"Target":target}]);
            assert!(validate(&value).is_err());
        }
        for (field, entry) in [
            (ProcessField::Entrypoint, json!([])),
            (ProcessField::Entrypoint, json!([""])),
            (ProcessField::Entrypoint, json!(["/"])),
            (ProcessField::Entrypoint, json!(["app", 5])),
            (ProcessField::Entrypoint, json!(null)),
        ] {
            let mut value = config();
            value["Entrypoint"] = entry;
            value["Cmd"] = json!([]);
            assert_eq!(validate(&value).unwrap_err().field, field);
        }
        // A command-only process (HACK-2740): an explicit empty entrypoint and
        // the command as Cmd. The command must still name an executable.
        let mut value = config();
        value["Entrypoint"] = json!([]);
        value["Cmd"] = json!(["python", "-m", "http.server"]);
        assert!(validate(&value).is_ok());
        for cmd in [json!(null), json!([""]), json!(["/"]), json!(["app", 5])] {
            value["Cmd"] = cmd;
            assert_eq!(
                validate(&value).unwrap_err().field,
                ProcessField::Entrypoint
            );
        }
        let mut value = config();
        value["StopSignal"] = json!("SIGUSR1");
        assert_eq!(
            validate(&value).unwrap_err().field,
            ProcessField::StopSignal
        );
        let mut value = config();
        value["User"] = json!("bun");
        assert_eq!(validate(&value).unwrap_err().field, ProcessField::User);
        let mut value = config();
        value["HostConfig"]["Mounts"] = json!([{"Target":"/run"}]);
        assert_eq!(validate(&value).unwrap_err().field, ProcessField::Mounts);
        // Relative names are accepted for container PATH lookup.
        let mut value = config();
        value["Entrypoint"] = json!(["app"]);
        value["Healthcheck"] = json!({"Test":["CMD","true"]});
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn publish_with_uses_zero_stdin_check_on_warm_hit_and_uploads_only_on_miss() {
        let hash = "a".repeat(64);
        // 1. Warm hit: 1 guest exec with None stdin; payload closure is never invoked.
        let mut payload_called = false;
        let mut warm_calls: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
        publish_with(
            &hash,
            || {
                payload_called = true;
                Ok("encoded-launcher")
            },
            |script, args, input| {
                warm_calls.push((
                    script.to_owned(),
                    args.iter().map(|arg| (*arg).to_owned()).collect(),
                    input.map(str::to_owned),
                ));
                Ok("present\n".into())
            },
        )
        .unwrap();
        assert!(!payload_called);
        assert_eq!(warm_calls.len(), 1);
        assert_eq!(warm_calls[0].0, CHECK_PUBLISHED);
        assert_eq!(warm_calls[0].1, vec![hash.clone()]);
        assert_eq!(warm_calls[0].2, None);

        // 2. Cold miss: check returns missing -> uploads once via PUBLISH with payload stdin.
        let mut miss_calls: Vec<(String, Option<String>)> = Vec::new();
        publish_with(
            &hash,
            || Ok("encoded-launcher"),
            |script, args, input| {
                assert_eq!(args, &[hash.as_str()]);
                miss_calls.push((script.to_owned(), input.map(str::to_owned)));
                if script == CHECK_PUBLISHED {
                    Ok("missing\n".into())
                } else {
                    Ok("launcher-ready-v1\n".into())
                }
            },
        )
        .unwrap();
        assert_eq!(miss_calls.len(), 2);
        assert_eq!(miss_calls[0], (CHECK_PUBLISHED.to_owned(), None));
        assert_eq!(
            miss_calls[1],
            (PUBLISH.to_owned(), Some("encoded-launcher".to_owned()))
        );

        // 3. Unexpected integrity check output fails closed without uploading.
        let mut unexpected_calls = 0usize;
        let err = publish_with(
            &hash,
            || panic!("must not upload on unexpected integrity output"),
            |_script, _args, _input| {
                unexpected_calls += 1;
                Ok("unexpected\n".into())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "environment_launcher");
        assert_eq!(unexpected_calls, 1);
    }
}

#[cfg(all(test, feature = "environment-launcher"))]
#[test]
fn embedded_launcher_fits_exact_publication_transport_and_roundtrips() {
    use std::io::Read;
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/environment-launcher"));
    let encoded = transport(bytes).expect("built launcher must fit the publication budget");
    assert!(encoded.len() <= 56 * 1024);
    let compressed = base64::engine::general_purpose::STANDARD
        .decode(&encoded)
        .unwrap();
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(compressed.as_slice())
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded.as_slice(), bytes);
    eprintln!(
        "launcher artifact bytes={} transport bytes={}",
        bytes.len(),
        encoded.len()
    );
}
