use super::*;

#[test]
fn launch_records_only_declared_local_volumes_with_conventional_names() {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};
    let f = change_fixture();
    let id = "a".repeat(64);
    let project = "app--test-copy";
    let compose = f.path.join(".hack/docker-compose.yml");
    let keys = [
        "data",
        "named",
        "external",
        "remote",
        "options",
        "missing",
        "anonymous",
        "wrong",
        "bind",
    ];
    let mut mounts = vec![];
    let mut objects = String::new();
    let mut specs = String::new();
    for key in keys {
        let name = format!("{project}_{key}");
        mounts.push(json!({"Type":if key=="bind"{"bind"}else{"volume"},"Name":name}));
        let row = json!({"id":name,"created":if key=="missing"{""}else{"time"},"scope":"local",
            "driver":if key=="remote"{"other"}else{"local"},"options":if key=="options"{json!({"type":"bind"})}else{Value::Null},
            "labels":{"com.docker.compose.project":project,"com.docker.compose.volume":if key=="wrong"{"other"}else{key}}});
        objects.push_str(&format!("  {name}) echo '{row}';;\n"));
        let entry = match key {
            "external" => "{external: true}".to_owned(),
            "named" => format!("{{name: {name}}}"),
            "anonymous" => continue,
            _ => "{}".to_owned(),
        };
        specs.push_str(&format!("  {key}: {entry}\n"));
    }
    let labels = json!({"com.docker.compose.project":project,"com.docker.compose.project.working_dir":f.path.join(".hack"),"com.docker.compose.service":"web"});
    let object = json!({"id":id,"labels":labels,"mounts":mounts});
    fs::write(&compose,format!("name: app\nservices:\n  web:\n    image: scratch\n    volumes: [data:/data]\n  db:\n    image: scratch\nvolumes:\n{specs}")).unwrap();
    let client = format!(
        r#"
if test "$1" = ps && test "$2" = -aq; then echo '{id}';exit;fi
if test "$1" = container && test "$2" = inspect; then echo '{object}';exit;fi
if test "$1" = volume && test "$2" = inspect; then
  case "$5" in
{objects}  *) exit 93;;
  esac
  exit
fi
{START_CLIENT}"#
    );
    f.script("docker", &client);
    let out = change(&f, "up").arg("--json").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let digest = |values: Value| {
        format!(
            "{:x}",
            Hex(Sha256::digest(serde_json::to_vec(&values).unwrap()))
        )
    };
    for key in keys {
        let name = format!("{project}_{key}");
        let hash = digest(json!(["fixture-daemon", "volume", name]));
        let path = f
            .path
            .join("state/resource-receipts")
            .join(format!("{hash}.json"));
        if key == "data" {
            let receipt: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(
                receipt["fingerprint"],
                digest(json!([name, project, key, "time"]))
            );
            assert_eq!(receipt["branch"], "test-copy");
        } else {
            assert!(!path.exists(), "unexpected receipt for {key}");
        }
    }
}

#[test]
fn inspect_required_shared_networks_before_creating_a_stack() {
    for mode in ["missing", "stopped", "optional"] {
        let f = change_fixture();
        let dep = if mode == "optional" { "false" } else { "true" };
        fs::write(
            f.path.join(".hack/hack.config.json"),
            r#"{"name":"dashboard","dev_host":"app.hack","internal":{"dns":false,"tls":false}}"#,
        )
        .unwrap();
        fs::write(f.path.join(".hack/docker-compose.yml"),format!("name: app\nservices:\n  web:\n    image: scratch\n    depends_on:\n      db: {{condition: service_started, required: {dep}}}\n  db:\n    profiles: [tools]\n    image: scratch\n    networks: [edge]\nnetworks:\n  edge: {{external: true, name: hack-dev}}\n")).unwrap();
        let action = if mode == "stopped" {
            fs::write(f.path.join("stopped"), "").unwrap();
            "exit 0"
        } else {
            "echo 'network not found' >&2;exit 1"
        };
        f.script(
            "docker",
            &format!(
                r#"
if test "$1" = network; then
    test "$*" = 'network inspect --format {{{{.Name}}}} hack-dev'
    touch "$HOME/checked"
    {action}
fi
{START_CLIENT}"#
            ),
        );
        let out = change(&f, "up").arg("--json").output().unwrap();
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(f.path.join("checked").exists(), mode != "optional");
        if mode == "optional" {
            assert!(out.status.success(), "{out:?}");
            assert!(trace(&f).contains(" up --no-start"));
        } else {
            assert_eq!(body["error"]["code"], "E_GLOBAL_INFRA_DOWN", "{out:?}");
            assert!(!trace(&f).contains(" up "));
            if mode == "missing" {
                assert_eq!(body["error"]["detail"]["network"], "hack-dev");
            } else {
                assert!(body["error"]["message"].as_str().unwrap().contains("caddy"));
            }
        }
    }
}
