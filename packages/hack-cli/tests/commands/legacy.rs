use super::*;

#[test]
fn compose_validation_observes_ancestor_precedence_without_opening_a_service() {
    let f = Fixture::new();
    let app = f.path.join("apps/api");
    let dev = app.join(".dev");
    fs::create_dir_all(&dev).unwrap();
    fs::write(dev.join("docker-compose.yml"), "services: {}\n").unwrap();
    fs::write(
        dev.join("hack.toml"),
        "name='nested'\n[runtime]\nengine='bad'\n",
    )
    .unwrap();
    let compose = f.path.join(".hack/docker-compose.yml");
    fs::write(&compose, "not yaml: [").unwrap();
    for tool in ["docker", "hack-cli-compat", "hack-config-compiler"] {
        f.script(tool, "echo unexpected >> \"$HOME/called\"; exit 73");
    }
    let result = || validation(&f, &app).output().unwrap();
    let valid = json!({"transport_version":1,"ok":true,"kind":"compose"});
    assert_eq!(json_output(result(), 0), valid);
    fs::remove_file(&compose).unwrap();
    let error = json_output(result(), 1);
    assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        error["error"]["message"],
        "Project runtime.engine must be compose or native."
    );
    fs::write(dev.join("hack.config.json"), "{}").unwrap();
    assert_eq!(json_output(result(), 0), valid);
    assert!(!f.path.join("called").exists());
}

#[test]
fn compose_validation_checks_every_target_without_running_a_prerequisite() {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
    f.script("test-helper", "echo unexpected >> \"$HOME/called\"");
    let mut cfg = json!({
        "min_cli_version":"1.0.0",
        "tools":{"helper":{"bins":["test-helper"]}},
        "requires":{"session":{"check":["test-helper","check"],"login":["test-helper","login"],"tools":["helper"]}},
        "remotes":{"db":{"default":"local","targets":{
           "local":{"service":"db","port":1234},
           "other":{"hostname":{"env_ref":"EXAMPLE_HOST"},"requires":["session"],"port":1234,"confirm":true}
        },"env":{"ENDPOINT":"{host}:{port}"}}}
    });
    let inspect = |doc: &Value, code| {
        fs::write(f.path.join(".hack/hack.config.json"), doc.to_string()).unwrap();
        json_output(validation(&f, &f.path).output().unwrap(), code)
    };
    assert_eq!(inspect(&cfg, 0)["kind"], "compose");
    cfg["remotes"]["db"]["targets"]["other"]["requires"] = json!(["undeclared"]);
    assert_eq!(inspect(&cfg, 1)["error"]["code"], "E_UNKNOWN_PREREQUISITE");
    cfg["min_cli_version"] = json!("9999.0.0");
    assert_eq!(inspect(&cfg, 1)["error"]["code"], "E_CLI_VERSION_TOO_OLD");
    assert!(!f.path.join("called").exists());
}

#[test]
fn compose_validation_reports_multiple_settings_errors_without_echoing_values() {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
    let helper = json!({"name":"cache","command":["app"],"port":1234,"upstreamEnv":"CACHE_URL"});
    let cfg = json!({
        "ownership":{"mode":"shared","owner_type":"user"},
        "open":{"prefer":"sentinel-value"},
        "lifecycle":{"runner":"sentinel-value","sharedHelpers":[helper,helper]},
        "localDirectories":["cache/logs","cache"]
    });
    fs::write(f.path.join(".hack/hack.config.json"), cfg.to_string()).unwrap();
    let result = json_output(validation(&f, &f.path).output().unwrap(), 1);
    let message = result["error"]["message"].as_str().unwrap();
    assert!(!message.contains("sentinel-value"));
    for text in [
        "ownership.owner_type",
        "open.prefer",
        "sharedHelpers[1].name duplicates",
        "lifecycle.runner",
        "localDirectories",
    ] {
        assert!(message.contains(text), "{text}");
    }
}
