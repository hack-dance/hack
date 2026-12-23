//! Render Doctor's closed diagnostics from the same key inspection used
//! for upgrade checks. The report never retains the key text.
use super::*;
use serde_json::{Value, json};
use std::time::Duration;

fn summary(code: &str) -> &'static str {
    match code {
        "env-key-ok" => "key material is private and in the 256-bit class",
        "env-key-absent" => "no project env key provisioned",
        "env-key-symlink" => "is a symlink; Hack refuses symlinked keys",
        "env-key-not-regular" => "is not a regular file",
        "env-key-unreadable" => "is unreadable, oversized or not UTF-8",
        "env-key-weak-permissions" => "is accessible by group or others (want 0600)",
        "env-key-wrong-owner" => "is not owned by the current user",
        "env-key-tracked" => "is tracked by git",
        "env-key-unignored" => "is not ignored by git, so it could be committed",
        "env-key-public-path" => "is present in a public artifact directory",
        "env-key-wrong-length" => "is shorter than a 256-bit key",
        "env-key-low-entropy" => "has too little entropy for a 256-bit key",
        "env-key-malformed-v2" => "starts with the v2 key prefix but is not a valid v2 key",
        "v2" => {
            "key format: v2 (secrets use the v2 envelope, bound to their layer, scope and name)"
        }
        "legacy" => {
            "key format: legacy (secrets use the v1 envelope, which is not bound to where a value lives)"
        }
        "legacy-typed" => {
            "key format: legacy text (secrets use the v1 envelope; the key is only as strong as its text)"
        }
        _ => unreachable!("closed env key diagnostic"),
    }
}

impl Issue {
    fn severity(&self) -> &'static str {
        match self.status {
            Status::Blocker => "error",
            Status::Warn => "warn",
            Status::Ok => "ok",
            _ => unreachable!("key inspection severity"),
        }
    }
}

fn render(mut state: Inspection) -> (&'static str, String, Value) {
    state.issues.sort_by_key(|issue| issue.status);
    if state.issues.is_empty() {
        state.issues.push(Issue {
            code: if state.present {
                "env-key-ok"
            } else {
                "env-key-absent"
            },
            status: Status::Ok,
            subject: NAME.into(),
            remedy: String::new(),
        });
    }
    let status = state.issues[0].severity();
    let mut messages = Vec::new();
    let mut findings = Vec::new();
    for item in state.issues {
        let code = item.code;
        let subject = &item.subject;
        let message = summary(code);
        let remedy = (!item.remedy.is_empty()).then_some(item.remedy.as_str());
        messages.push(match remedy {
            Some(command) => format!("{code}: {subject} {message}. Suggested: {command}"),
            None => format!("{code}: {message}"),
        });
        findings
            .push(json!({"status":item.severity(),"code":code,"subject":subject,"remedy":remedy}));
    }
    if let Some(format) = state.format {
        messages.push(summary(format).into());
    }
    (
        status,
        messages.join("; "),
        json!({"status":status,"findings":findings,"keyFormat":state.format}),
    )
}

pub(crate) fn report(root: &Path, signal: &AtomicUsize) -> (&'static str, String, Value) {
    render(collect(
        root,
        signal,
        Instant::now() + Duration::from_secs(5),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env,
        os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
        process::Command,
    };

    #[test]
    fn format_follows_first_nonempty_source_even_when_another_key_is_valid() {
        let encoded = URL_SAFE_NO_PAD.encode([0u8; 32]);
        for (input, format, code) in [
            (format!("hack-env-key-v2:{encoded}"), Some("v2"), None),
            (
                "hack-env-key-v2:".into(),
                None,
                Some("env-key-malformed-v2"),
            ),
            (encoded.clone(), Some("legacy"), None),
            ("B".repeat(43), Some("legacy-typed"), None),
            (
                "synthetic".into(),
                Some("legacy-typed"),
                Some("env-key-wrong-length"),
            ),
        ] {
            let mut state = Inspection::default();
            state.classify("local", "");
            state.classify("shared", &input);
            state.classify("primary", &encoded);
            assert_eq!(state.format, format);
            assert_eq!(state.issues[0].code, "env-key-wrong-length");
            assert_eq!(state.issues.get(1).map(|issue| issue.code), code);
            let (_, detail, report) = render(state);
            assert!(!detail.contains(&encoded));
            assert!(!report.to_string().contains(&encoded));
        }
    }

    #[test]
    fn paths_and_remedies_stay_relative_and_value_free() {
        let mut state = Inspection::default();
        assert_eq!(
            render(Inspection::default()).2["findings"][0]["code"],
            "env-key-absent"
        );
        state.classify("env", "synthetic");
        state.exposure("unprintable\npath/.hack.secret.key", false);
        state.exposure("public/.hack.secret.key", true);
        let (status, detail, report) = render(state);
        assert_eq!(status, "error");
        assert_eq!(
            report["findings"][0]["subject"],
            format!("<unprintable-path>/{NAME}")
        );
        assert_eq!(report["findings"][1]["code"], "env-key-public-path");
        assert_eq!(report["findings"][2]["subject"], "$HACK_ENV_SECRET_KEY");
        assert!(!detail.contains("synthetic") && !detail.contains('\n'));
    }

    #[test]
    #[ignore = "compares project key diagnostics with the pinned TypeScript implementation"]
    fn reports_match_the_reference_on_unreadable_and_exposed_files() {
        let base = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(crate::process::uuid().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        fs::create_dir_all(base.join("one dir/public")).unwrap();
        fs::write(base.join("one dir/public").join(NAME), []).unwrap();
        let path = base.join(NAME);
        for variant in 0..3 {
            match variant {
                0 => symlink("missing", &path).unwrap(),
                1 => fs::create_dir(&path).unwrap(),
                _ => {
                    fs::write(&path, [0xff]).unwrap();
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
                }
            }
            let (status, message, env_key) = report(&base, &AtomicUsize::new(0));
            assert_eq!(status, "error");
            let script = r#"
                import { inspectProjectEnvKey, describeEnvKeyInspection,
                         gitListTrackedKeyPaths, gitIsLocalKeyIgnored, resolveEnvKeyCandidates }
                    from "./src/lib/doctor-env-key.ts";
                const projectRoot = process.env.FIXTURE;
                const envKey=await inspectProjectEnvKey({projectRoot, env:{}, uid:process.getuid(),
                    candidates:await resolveEnvKeyCandidates({projectRoot}),
                    listTrackedKeyPaths:gitListTrackedKeyPaths, isLocalKeyIgnored:gitIsLocalKeyIgnored});
                console.log(JSON.stringify({status:envKey.status,message:describeEnvKeyInspection(envKey),envKey}));
            "#;
            let oracle = Command::new("bun")
                .current_dir(env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
                .env_clear()
                .env("PATH", env::var_os("PATH").unwrap())
                .env("FIXTURE", &base)
                .args(["--no-env-file", "-e", script])
                .output()
                .unwrap();
            assert!(oracle.status.success());
            let expected: Value = serde_json::from_slice(&oracle.stdout).unwrap();
            assert_eq!(
                json!({"status":status,"message":message,"envKey":env_key}),
                expected
            );
            if variant == 1 {
                fs::remove_dir(&path).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
        }
        fs::remove_dir_all(&base).unwrap();
    }
}
