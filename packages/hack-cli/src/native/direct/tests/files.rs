use super::super::input::{Input, Target};
use super::*;
use std::{
    os::unix::fs::symlink,
    process::{Command, Stdio},
};

fn read(p: &Project, h: &Path, selected: Option<&str>) -> Option<Input> {
    Input::read(
        p,
        h,
        Some(None),
        &[],
        selected.map_or(Target::Project, Target::Service),
        &AtomicUsize::new(0),
    )
}

fn example(p: &Project) {
    fs::write(
        p.dir.join("docker-compose.yml"),
        r#"services:
  web:
    image: nginx:1.27-alpine
    env_file:
      - ../one.env
      - {path: optional.env, required: false}
      - two.env
      - {path: raw.env, format: raw}
    environment:
      FIXED: authored
      EMPTY: ""
      BARE_ABSENT_CLI_732:
      FROM_CONTEXT: "${CTX_732}"
      SOURCE_COPY: "${SRC_732}"
      PUBLIC: "${HOST_732:-localhost}"
      UNSELECTED: "${NO_732:+${HOST_732}}"
    command: ["echo", "${HOST_732:-$$PUBLIC}"]
    healthcheck:
      test: ["CMD", "echo", "${HOST_732:-public}"]
    extra_hosts: {"${HOST_732:-alias}": "127.0.0.1"}
  db:
    image: redis:7-alpine
    env_file: inactive.env
    profiles: [database]
"#,
    )
    .unwrap();
    fs::write(p.dir.join("hack.env.default.yaml"),"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    CTX_732: global-value\n  web:\n    FIXED: service-value\n").unwrap();
    fs::write(
        p.dir.join(".env"),
        "SRC_732=dotenv-variable\nCTX_732=ignored-value\nUNUSED=ignored\n",
    )
    .unwrap();
    fs::write(p.root.join(".env"), "SRC_732=root-ignored\n").unwrap();
    fs::write(p.root.join("one.env"),"HOST_732=private-host\nFIXED=ignored\nBARE_ABSENT_CLI_732=ignored\nEMPTY=ignored\nEARLY_732=first\n").unwrap();
    fs::write(
        p.dir.join("two.env"),
        "AFTER=$EARLY_732\nEARLY_732=second\nFROM_SERVICE=${FIXED}\nFROM_GLOBAL=${CTX_732}\n",
    )
    .unwrap();
    fs::write(p.dir.join("raw.env"), "RAW= '$EARLY_732' # literal").unwrap();
}

#[test]
fn retired_service_values_do_not_block_launch_or_reach_exec() {
    let (_base, p, h) = fixture();
    example(&p);
    let path = p.dir.join("hack.env.default.yaml");
    let active = fs::read_to_string(&path).unwrap();
    let saved = format!("{active}  retired:\n    FIXED: old\n    REMOVED_ONLY: ignored\n");
    let baseline = read(&p, &h, None).unwrap();
    let expected = &baseline.compose().unwrap().environment;
    assert_eq!(expected["web"]["FIXED"], "service-value");
    fs::write(&path, &saved).unwrap();
    for target in [None, Some("web")] {
        let selected = read(&p, &h, target).expect("current services still resolve");
        assert_eq!(&selected.compose().unwrap().environment, expected);
        assert!(!selected.managed.contains_key("retired"));
    }
    assert!(read(&p, &h, Some("retired")).is_none());
    assert_eq!(fs::read_to_string(path).unwrap(), saved);
}

#[test]
fn file_delivery_respects_profiles_precedence_and_public_defaults() {
    let (_base, p, h) = fixture();
    example(&p);
    let input = read(&p, &h, None).unwrap();
    assert_eq!(input.compose().unwrap().environment.len(), 1);
    assert_eq!(
        serde_json::to_value(&input.compose().unwrap().environment["web"]).unwrap(),
        json!({
            "CTX_732":"global-value","FIXED":"service-value","AFTER":"first","EARLY_732":"second",
            "HOST_732":"private-host","RAW":" '$EARLY_732' # literal","FROM_GLOBAL":"global-value",
            "FROM_SERVICE":"service-value","SOURCE_COPY":"dotenv-variable","FROM_CONTEXT":"global-value"
        })
    );
    let doc: Value = serde_json::from_slice(&input.compose().unwrap().normalized).unwrap();
    let web = &doc["services"]["web"];
    assert_eq!(
        web["x-hack-unset-environment"],
        json!(["BARE_ABSENT_CLI_732"])
    );
    assert_eq!(web["environment"]["EMPTY"], "");
    assert_eq!(web["environment"]["PUBLIC"], "localhost");
    assert_eq!(web["environment"]["UNSELECTED"], "");
    assert_eq!(web["command"][1], "$$PUBLIC");
    assert_eq!(web["extra_hosts"]["alias"], "127.0.0.1");
    assert_eq!(web["healthcheck"]["test"][2], "public");
    let public = std::str::from_utf8(&input.compose().unwrap().normalized).unwrap();
    for absent in [
        "env_file",
        "private-host",
        "dotenv-variable",
        "service-value",
        "global-value",
        "root-ignored",
    ] {
        assert!(!public.contains(absent));
    }
    assert!(
        Input::read(
            &p,
            &h,
            Some(None),
            &["database".into()],
            Target::Project,
            &AtomicUsize::new(0)
        )
        .is_none()
    );
    let selected = read(&p, &h, Some("web")).unwrap();
    assert_eq!(
        input.compose().unwrap().environment,
        selected.compose().unwrap().environment
    );
    fs::write(
        p.dir.join("two.env"),
        "AFTER=$EARLY_732\nEARLY_732=changed\nFROM_SERVICE=${FIXED}\nFROM_GLOBAL=${CTX_732}\n",
    )
    .unwrap();
    let next = read(&p, &h, None).unwrap();
    assert!(next != input);
    assert_eq!(next.managed, input.managed);
    assert_eq!(
        next.compose().unwrap().normalized,
        input.compose().unwrap().normalized
    );
    assert_ne!(
        next.compose().unwrap().environment,
        input.compose().unwrap().environment
    );
}

#[test]
fn neither_public_interpolation_nor_a_protected_file_is_a_delivery_channel() {
    let (_base, p, h) = fixture();
    example(&p);
    let file = p.dir.join("docker-compose.yml");
    let original = fs::read_to_string(&file).unwrap();
    for command in [
        "$SRC_732",
        "${CTX_732}",
        "${HOST_732:-$COMPOSE_PROJECT_NAME}",
    ] {
        fs::write(&file, original.replace("${HOST_732:-$$PUBLIC}", command)).unwrap();
        assert!(read(&p, &h, None).is_none());
    }
    for name in [
        "../../outside",
        ".HACK.SECRET.KEY",
        ".hack-secrets.enc.json",
        ".hack-secrets-file.Key",
        "../.gitignore",
        "~/.env",
        "dir/$value",
        "/absolute/missing",
        "../.ignore",
    ] {
        fs::write(&file, original.replace("optional.env", name)).unwrap();
        assert!(read(&p, &h, None).is_none(), "accepted an excluded source");
    }
    fs::write(&file, original.replace("optional.env", "../data/item")).unwrap();
    assert!(read(&p, &p.root.join("Data"), None).is_none());
}

#[test]
fn service_files_exclude_the_separate_native_data_directory() {
    const ARG: &str = "HACK_TEST_DIRECT_SOURCE_ROOT";
    if let Some(path) = std::env::var_os(ARG) {
        let root = std::path::PathBuf::from(path);
        let p = Project::exact(&root, &root.join(".hack")).unwrap();
        let cli = crate::native::selected_cli_home().unwrap();
        assert!(read(&p, &cli, Some("web")).is_none());
        return;
    }
    let (_base, project, home) = fixture();
    fs::write(
        project.dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: nginx\n    env_file: ../vm/test.env\n",
    )
    .unwrap();
    fs::create_dir(project.root.join("vm")).unwrap();
    fs::write(project.root.join("vm/test.env"), "EXAMPLE=1\n").unwrap();
    assert!(read(&project, &home, Some("web")).is_some());
    let alias = home.join("alias");
    std::os::unix::fs::symlink(&project.root, &alias).unwrap();
    for base in [&project.root, &alias] {
        let result = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", home.parent().unwrap())
        .env("HACK_HOME", &home)
        .env("HACK_NATIVE_HOME", base.join("vm"))
        .env(ARG, &project.root)
        .args(["--exact", "native::direct::tests::files::service_files_exclude_the_separate_native_data_directory"])
        .output().unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed")
        );
    }
}

#[test]
fn optional_only_covers_initial_absence_and_all_sources_are_bounded() {
    let (_base, p, h) = fixture();
    example(&p);
    let optional = p.dir.join("optional.env");
    let real = p.dir.join("raw.env");
    symlink(&real, &optional).unwrap();
    assert!(read(&p, &h, None).is_none());
    fs::remove_file(&optional).unwrap();
    fs::hard_link(&real, &optional).unwrap();
    assert!(read(&p, &h, None).is_none());
    fs::remove_file(&optional).unwrap();
    fs::write(&optional, "A=V").unwrap();
    fs::set_permissions(&optional, fs::Permissions::from_mode(0o620)).unwrap();
    assert!(read(&p, &h, None).is_none());
    fs::set_permissions(&optional, fs::Permissions::from_mode(0o600)).unwrap();
    for bytes in [
        vec![0xff],
        vec![b' '; 256 * 1024 + 1],
        format!("LARGE={}", "z".repeat(32 * 1024)).into_bytes(),
    ] {
        fs::write(&optional, bytes).unwrap();
        assert!(read(&p, &h, None).is_none());
    }
    fs::write(&optional, "A=accepted").unwrap();
    assert!(read(&p, &h, None).is_some());
    fs::write(p.dir.join(".env.state.json"), "{}").unwrap();
    assert!(read(&p, &h, None).is_none());
}

#[test]
fn exec_rechecks_optional_presence_and_replaced_files_before_private_delivery() {
    let (_base, p, h) = fixture();
    example(&p);
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let run = running(&mut store);
    let cmd = CLI
        .parse(&["exec", "--no-interactive", "web", "--", "true"].map(Into::into))
        .unwrap();
    let op = exec::Command::parse(&cmd).unwrap();
    let signal = AtomicUsize::new(0);
    let home = h.parent().unwrap().join("settings");
    fs::create_dir(&home).unwrap();
    let input = op.read(&p, &home, &run, &signal).unwrap();
    assert!(input.selected(&run));
    let path = respond(
        &p.root,
        r#"
printf x >> calls
case "$*" in *private-host*|*dotenv-variable*) exit 1;; esac
test -z "${HOST_732-}" || exit 2
cat > request
printf '{'
"#,
    );
    let client = Client {
        project: &p,
        branch: None,
        home: &h,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let calls = p.root.join("calls");
    let optional = p.dir.join("optional.env");
    fs::write(&optional, "ADDED=late").unwrap();
    assert!(op.execute(&client, &store, &run, &input, &home).is_none());
    fs::remove_file(&optional).unwrap();
    let raw = p.dir.join("raw.env");
    let other = p.dir.join("new.env");
    fs::copy(&raw, &other).unwrap();
    fs::rename(&other, &raw).unwrap();
    assert!(op.execute(&client, &store, &run, &input, &home).is_none());
    assert!(!calls.exists());
    let current = op.read(&p, &home, &run, &signal).unwrap();
    assert!(op.execute(&client, &store, &run, &current, &home).is_none());
    assert_eq!(fs::read_to_string(calls).unwrap(), "x");
    let payload: Value =
        serde_json::from_slice(&fs::read(p.root.join("request")).unwrap()).unwrap();
    assert_eq!(payload["environment"]["HOST_732"], "private-host");
}

#[test]
#[ignore = "requires the TypeScript reference and pinned Bun"]
fn file_normalization_and_private_payload_match_typescript() {
    let (_base, p, h) = fixture();
    example(&p);
    for stage in 0..4 {
        match stage {
            1 => fs::write(p.dir.join("optional.env"), "LATE_ADDED=added\n").unwrap(),
            2 => fs::write(p.dir.join("two.env"), "BAD=${AWS_NO_FALLBACK_732}").unwrap(),
            3 => fs::write(
                p.dir.join("two.env"),
                "AWS_NO_FALLBACK_732=local\nLOCAL_COPY=$AWS_NO_FALLBACK_732",
            )
            .unwrap(),
            _ => (),
        }
        let output=Command::new("bun")
            .current_dir(std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
            .env_clear().env("HOME",&h).env("PATH",std::env::var_os("PATH").unwrap())
            .args(["-e",r#"
                import {prepareNativeProjectInput,mergeNativeShellEnvironment} from "./src/backends/native-project-input.ts";
                const projectRoot=process.argv.at(-1),projectDir=projectRoot+"/.hack";
                try {
                    const input=await prepareNativeProjectInput({projectRoot,projectDir,composeFile:projectDir+"/docker-compose.yml",envName:null});
                    const {managedEnvironment:{web}}=mergeNativeShellEnvironment(input);
                    process.stdout.write(JSON.stringify([JSON.parse(input.normalizedComposeJson),web]));
                } catch { process.stdout.write("null") }
            "#]).arg(&p.root).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success());
        let expected: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(expected.is_null(), stage == 2);
        let actual = read(&p, &h, None).map(|i| {
            json!([
                serde_json::from_slice::<Value>(&i.compose().unwrap().normalized).unwrap(),
                i.compose().unwrap().environment["web"]
            ])
        });
        assert_eq!(actual.as_ref().unwrap_or(&Value::Null), &expected);
    }
}
