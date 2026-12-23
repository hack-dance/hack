use super::*;
#[path = "cold_environment_tests.rs"]
mod cold_environment;
use std::{io::Read, path::Path, process::Command};
pub(super) struct Fixture(pub(super) PathBuf);
impl Fixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hack-graph-{}", token()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }
    fn options(&self) -> PlanOptions<'_> {
        PlanOptions {
            branch: None,
            project: &self.0,
            compose_file: Path::new("compose.yaml"),
            profiles: &[],
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn token() -> String {
    let mut bytes = [0; 16];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn goals() -> BTreeMap<String, Condition> {
    BTreeMap::from([
        ("init".into(), Condition::Completed),
        ("web".into(), Condition::Healthy),
        ("check".into(), Condition::Completed),
    ])
}
fn compose(image: &str, marker: &str, fail: bool) -> Value {
    let init = if fail {
        "process.exit(23)".into()
    } else {
        format!(
            "import {{Database}} from 'bun:sqlite';const db=new Database('/data/proof.sqlite');db.exec('CREATE TABLE IF NOT EXISTS proof(id INTEGER PRIMARY KEY,value TEXT)');db.query('INSERT OR IGNORE INTO proof VALUES (1,?)').run('{marker}');if(db.query('SELECT value FROM proof WHERE id=1').get().value!=='{marker}')throw Error('persistence');db.query('INSERT OR IGNORE INTO proof VALUES (2,?)').run(crypto.randomUUID());console.log(db.query('SELECT value FROM proof WHERE id=2').get().value);db.close();"
        )
    };
    let base = |program: String, data: bool| {
        let mut value = json!({"image":image,"read_only":true,"command":[],"entrypoint":["/usr/local/bin/bun","-e",program],"networks":["private"]});
        if data {
            value["volumes"] = json!(["data:/data"])
        }
        value
    };
    let mut web=base("import {Database} from 'bun:sqlite';const db=new Database('/data/proof.sqlite',{readonly:true});Bun.serve({hostname:'0.0.0.0',port:3000,fetch(){return new Response(db.query('SELECT value FROM proof WHERE id=1').get().value)}})".into(),true);
    web["depends_on"] = json!({"init":{"condition":"service_completed_successfully"}});
    web["healthcheck"] = json!({"test":["CMD","/usr/local/bin/bun","-e","const r=await fetch('http://127.0.0.1:3000');if(!r.ok)process.exit(1)"],"interval":"100ms","timeout":"1s","retries":10});
    let mut check = base(
        format!(
            "const r=await fetch('http://web:3000',{{signal:AbortSignal.timeout(2000)}});if(await r.text()!=='{marker}')throw Error('marker')"
        ),
        false,
    );
    check["depends_on"] = json!({"web":{"condition":"service_healthy"}});
    json!({"services":{"init":base(init,true),"web":web,"check":check},"networks":{"private":{"internal":true}},"volumes":{"data":{}}})
}
/// HACK-2443: a declared command healthcheck without a startup cadence gets the fast first
/// check; declared values are kept; a disabled check gets nothing.
#[test]
fn a_declared_healthcheck_gets_the_fast_first_check_unless_it_says_otherwise() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let disabled_check =
        |document: &Value| document["services"]["web"]["healthcheck"]["disable"] == true;
    let compiled = |healthcheck: Value, mount: Option<&str>, created: Option<&str>| {
        let mut document = compose(&image, "marker", false);
        if let Some(mount) = mount {
            document["services"]["web"]["volumes"] = json!([mount]);
        } else {
            document["services"]["web"]
                .as_object_mut()
                .unwrap()
                .remove("volumes");
        }
        document["services"]["web"]["expose"] = json!(["3000"]);
        document["services"]["web"]["healthcheck"] = healthcheck;
        // A disabled check cannot satisfy `service_healthy`; this test is about the check.
        document["services"]["check"]["depends_on"] =
            json!({"web":{"condition":"service_started"}});
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let mut goals = goals();
        if disabled_check(&document) {
            goals.insert("web".into(), Condition::Started);
        }
        let mut prepared =
            config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None).unwrap();
        let created = match created {
            Some("anonymous") => BTreeSet::from([prepared.configs["web"]["HostConfig"]["Mounts"]
                [0]["Source"]
                .as_str()
                .unwrap()
                .to_owned()]),
            Some(key) => BTreeSet::from([prepared.resources[key].name.clone()]),
            None => BTreeSet::new(),
        };
        let config = prepared.configs.get_mut("web").unwrap();
        if let Some(cadence) = prepared.default_health_cadence.get_mut("web") {
            let image = if mount == Some("/data") {
                json!({"/data":{}})
            } else {
                Value::Null
            };
            cadence.data_volumes = config::data_health_volumes(config, &prepared.resources, &image);
            cadence.apply(config, &created);
        }
        config["Healthcheck"].clone()
    };
    let test = json!(["CMD", "/usr/local/bin/bun", "-e", "process.exit(0)"]);
    let health = json!({"test": test, "interval": "30s"});
    let undeclared = compiled(health.clone(), Some("data:/data"), None);
    assert_eq!(
        undeclared["StartInterval"],
        crate::project::DEFAULT_START_INTERVAL_NANOS
    );
    assert_eq!(
        undeclared["StartPeriod"],
        crate::project::DEFAULT_START_PERIOD_NANOS
    );
    assert_eq!(undeclared["Interval"], 30_000_000_000u64);
    assert_eq!(
        compiled(health.clone(), None, Some("volume:data")),
        undeclared
    );
    for (mount, created) in [("data:/data", "volume:data"), ("/data", "anonymous")] {
        assert_eq!(
            compiled(health.clone(), Some(mount), Some(created)),
            json!({"Test": test, "Interval":30_000_000_000u64})
        );
        assert_eq!(compiled(health.clone(), Some(mount), None), undeclared);
    }
    let period = compiled(
        json!({"test": test, "start_period": "5s"}),
        Some("data:/data"),
        Some("volume:data"),
    );
    assert_eq!(
        period,
        json!({"Test": test, "StartPeriod":5_000_000_000u64})
    );
    let declared = compiled(
        json!({"test": test, "start_interval": "250ms", "start_period": "5s"}),
        Some("data:/data"),
        Some("volume:data"),
    );
    assert_eq!(declared["StartInterval"], 250_000_000u64);
    assert_eq!(declared["StartPeriod"], 5_000_000_000u64);
    let disabled = compiled(
        json!({"disable": true}),
        Some("data:/data"),
        Some("volume:data"),
    );
    assert!(disabled.get("StartInterval").is_none(), "{disabled}");
    assert!(disabled.get("StartPeriod").is_none(), "{disabled}");
}

#[test]
fn new_cache_volumes_do_not_disable_the_fast_health_check() {
    let volume = |key: &str| -> Resource {
        serde_json::from_value(json!({
            "kind":"volume","key":key,"name":key,"id":null,"image":null,"phase":"created"
        }))
        .unwrap()
    };
    let mut cache = volume("cache");
    cache.cache = Some(dependency_cache::CacheBinding {
        scope: "c".repeat(64),
        fingerprint: "d".repeat(64),
        image: format!("sha256:{}", "e".repeat(64)),
    });
    let anonymous = format!("{}fixture", crate::project::ANONYMOUS_PREFIX);
    let resources = BTreeMap::from([
        ("volume:cache".into(), cache),
        ("volume:data".into(), volume("data")),
        (format!("volume:{anonymous}"), volume(&anonymous)),
    ]);
    let created = resources.values().map(|r| r.name.clone()).collect();
    let mut config = json!({
        "Healthcheck":{"StartInterval":250_000_000},
        "HostConfig":{"Mounts":[
            {"Type":"volume", "Source":"cache", "Target":"/packages"},
            {"Type":"volume", "Source":anonymous, "Target":"/node_modules"},
            {"Type":"bind", "Source":"data", "Target":"/source"}
        ]}
    });
    let cadence = |config: &Value| config::DefaultHealthCadence {
        period: false,
        data_volumes: config::data_health_volumes(config, &resources, &Value::Null),
    };
    cadence(&config).apply(&mut config, &created);
    assert_eq!(config["Healthcheck"]["StartInterval"], 250_000_000);
    config["HostConfig"]["Mounts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"Type":"volume", "Source":"data", "Target":"/data"}));
    cadence(&config).apply(&mut config, &created);
    assert!(config["Healthcheck"].get("StartInterval").is_none());
}

/// A container created before HACK-2443 has no startup cadence; it still matches the compiled
/// config. A container that has one, or a non-default value, is compared as compiled.
#[test]
fn a_container_from_before_the_fast_first_check_still_matches() {
    let compiled = json!({"Test":["CMD","true"],"Interval":1u64,
        "StartPeriod":crate::project::DEFAULT_START_PERIOD_NANOS,
        "StartInterval":crate::project::DEFAULT_START_INTERVAL_NANOS});
    let legacy = json!({"Test":["CMD","true"],"Interval":1u64});
    assert!(mismatch(&startup_compatible(&compiled, &legacy), &legacy, "h").is_none());
    let zero = json!({"Test":["CMD","true"],"Interval":1u64,"StartPeriod":0,"StartInterval":0});
    assert!(mismatch(&startup_compatible(&compiled, &zero), &zero, "h").is_none());
    let current = compiled.clone();
    assert!(mismatch(&startup_compatible(&compiled, &current), &current, "h").is_none());
    // A different value on the container is a mismatch; so is a declared non-default value
    // that the container lacks.
    let other =
        json!({"Test":["CMD","true"],"Interval":1u64,"StartPeriod":1u64,"StartInterval":1u64});
    assert!(mismatch(&startup_compatible(&compiled, &other), &other, "h").is_some());
    let declared = json!({"Test":["CMD","true"],"Interval":1u64,"StartPeriod":5u64});
    assert!(mismatch(&startup_compatible(&declared, &legacy), &legacy, "h").is_some());
}

#[test]
fn driver_profile_preserves_isolation_and_refuses_unqualified_inputs() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let mut base = compose(&image, "marker", false);
    base["services"]["web"]["expose"] = json!(["3000"]);
    for (case, code) in [
        (0, None),
        (1, None),
        (2, None),
        (3, Some("graph_budget")),
        (4, Some("graph_dependency_hosts")),
        (5, None),
    ] {
        let mut document = base.clone();
        match case {
            1 => document["services"]["web"]["read_only"] = json!(false),
            2 => document["services"]["web"]["environment"] = json!({"PUBLIC":"value"}),
            3 => document["services"]["web"]["mem_limit"] = json!("5g"),
            4 => document["services"]["web"]["extra_hosts"] = json!(["one.example:host-gateway"]),
            5 => {
                document["services"]["web"]
                    .as_object_mut()
                    .unwrap()
                    .remove("read_only");
            }
            _ => {}
        }
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        match config::prepare(inputs, &goals(), &"a".repeat(32), &"b".repeat(32), None) {
            Ok(prepared) => {
                assert!(code.is_none());
                if case == 2 {
                    assert_eq!(prepared.configs["web"]["Env"], json!(["PUBLIC=value"]));
                } else {
                    assert!(prepared.configs["web"].get("Env").is_none());
                }
                assert_eq!(prepared.resources.len(), 5);
                assert_eq!(
                    prepared.configs["web"]["ExposedPorts"],
                    json!({"3000/tcp":{}})
                );
                assert_eq!(
                    prepared.configs["web"]["HostConfig"]["ReadonlyRootfs"],
                    case != 1 && case != 5
                );
                let host = &prepared.configs["web"]["HostConfig"];
                if case == 1 || case == 5 {
                    // Explicit false and omitted read_only preserve image-layer /tmp.
                    assert!(host.get("Tmpfs").is_none());
                } else {
                    assert_eq!(
                        host["Tmpfs"],
                        json!({"/tmp":"rw,noexec,nosuid,size=16777216"})
                    );
                }
                // Other services remain explicitly read-only in the same graph.
                assert_eq!(
                    prepared.configs["init"]["HostConfig"]["Tmpfs"],
                    json!({"/tmp":"rw,noexec,nosuid,size=16777216"})
                );
                assert_eq!(host["CapDrop"], json!(["ALL"]));
                // Compose-file services receive Docker's default set explicitly.
                assert_eq!(
                    host["CapAdd"],
                    json!(project::capabilities::effective(None).unwrap())
                );
                assert_eq!(host["SecurityOpt"], json!(["no-new-privileges"]));
                assert!(host.get("Privileged").is_none());
                let mut changed = host.clone();
                changed["ReadonlyRootfs"] = json!(case == 1 || case == 5);
                assert_eq!(
                    mismatch(host, &changed, "HostConfig").as_deref(),
                    Some("HostConfig.ReadonlyRootfs")
                );
                assert_eq!(
                    prepared.configs["web"]["HostConfig"]["LogConfig"]["Config"]["max-size"],
                    "1m"
                );
            }
            Err(e) => assert_eq!(Some(e.code), code),
        }
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn compose_capabilities_lower_the_docker_default_profile_with_adjustments() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let defaults = project::capabilities::effective(None).unwrap();
    let without = |names: &[&str]| -> Vec<String> {
        defaults
            .iter()
            .filter(|name| !names.contains(&name.as_str()))
            .cloned()
            .collect()
    };
    let mut with_admin = without(&["CAP_NET_RAW"]);
    with_admin.push("CAP_NET_ADMIN".into());
    with_admin.sort();
    for (add, drop, expected) in [
        (None, None, Some(defaults.clone())),
        (Some(json!([])), Some(json!([])), Some(defaults.clone())),
        (
            Some(json!(["net_admin"])),
            Some(json!(["NET_RAW"])),
            Some(with_admin),
        ),
        (
            Some(json!(["CHOWN", "SETUID", "SETGID"])),
            Some(json!(["ALL"])),
            Some(vec![
                "CAP_CHOWN".to_owned(),
                "CAP_SETGID".into(),
                "CAP_SETUID".into(),
            ]),
        ),
        (Some(json!(["SYS_ADMIN"])), None, None),
        (Some(json!(["SYS_PTRACE"])), None, None),
        (Some(json!(["ALL"])), None, None),
        (None, Some(json!(["NOT_A_CAPABILITY"])), None),
    ] {
        let mut document = compose(&format!("sha256:{}", "a".repeat(64)), "marker", false);
        if let Some(add) = &add {
            document["services"]["web"]["cap_add"] = add.clone();
        }
        if let Some(drop) = &drop {
            document["services"]["web"]["cap_drop"] = drop.clone();
        }
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        // Omitted and empty adjustments add nothing to the reviewed plan, so plans
        // without capability fields keep their existing identity.
        let declared = add.as_ref().is_some_and(|v| v != &json!([]))
            || drop.as_ref().is_some_and(|v| v != &json!([]));
        assert_eq!(
            serde_json::to_value(&review.plan.services["web"])
                .unwrap()
                .get("capabilities")
                .is_some(),
            declared && expected.is_some()
        );
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        );
        let Some(expected) = expected else {
            // Refused capabilities block the reviewed plan before any lowering.
            assert!(!review.plan.enrollment_compatible, "{add:?} {drop:?}");
            assert!(review.plan.diagnostics.iter().any(|d| {
                d.severity == "error"
                    && ["capability_refused", "unknown_capability"].contains(&d.code.as_str())
            }));
            assert!(inputs.is_err());
            continue;
        };
        let prepared = config::prepare(
            inputs.unwrap(),
            &goals(),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
        )
        .unwrap();
        let host = &prepared.configs["web"]["HostConfig"];
        assert_eq!(host["CapDrop"], json!(["ALL"]));
        assert_eq!(host["CapAdd"], json!(expected));
        assert_eq!(host["SecurityOpt"], json!(["no-new-privileges"]));
        assert!(host.get("Privileged").is_none());
        // Services without adjustments keep the default profile in the same graph.
        assert_eq!(
            prepared.configs["init"]["HostConfig"]["CapAdd"],
            json!(defaults)
        );
        // Inspection that lost a capability, or gained one, is a config mismatch.
        let mut observed = host.clone();
        observed["CapAdd"] = json!(defaults[1..]);
        if expected.len() == defaults.len() {
            assert_eq!(
                mismatch(host, &observed, "HostConfig").as_deref(),
                Some("HostConfig.CapAdd")
            );
        }
        observed["CapAdd"] = Value::Null;
        if !expected.is_empty() {
            assert_eq!(
                mismatch(host, &observed, "HostConfig").as_deref(),
                Some("HostConfig.CapAdd")
            );
        }
    }
}

#[test]
fn image_architecture_admission_follows_the_reviewed_emulation_policy() {
    use crate::project::Amd64Emulation::{Amd64, PreferNative};
    let arm64 = json!({"Os": "linux", "Architecture": "arm64"});
    let amd64 = json!({"Os": "linux", "Architecture": "amd64"});
    for translation in [false, true] {
        // arm64 runs natively unless the reviewed policy requires amd64, whatever the
        // image's origin (a pinned or an already-local content ID).
        assert!(admitted_platform(&arm64, None, translation));
        assert!(admitted_platform(&arm64, Some(PreferNative), translation));
        assert!(!admitted_platform(&arm64, Some(Amd64), translation));
        // amd64 needs an opted-in service and a translation pool.
        assert!(!admitted_platform(&amd64, None, translation));
        assert_eq!(
            admitted_platform(&amd64, Some(PreferNative), translation),
            translation
        );
        assert_eq!(
            admitted_platform(&amd64, Some(Amd64), translation),
            translation
        );
    }
    for other in [
        json!({"Os": "darwin", "Architecture": "arm64"}),
        json!({"Os": "linux", "Architecture": "riscv64"}),
        json!({"Os": "linux"}),
    ] {
        for policy in [None, Some(PreferNative), Some(Amd64)] {
            assert!(!admitted_platform(&other, policy, true));
        }
    }
}

/// A Compose file's `logging:` block and its ordinary metadata labels used to
/// pass review and then stop the start with the generic `graph_subset`. Neither
/// reaches the engine (graph labels are ownership-only, and native keeps its
/// own bounded container logs), so they are reviewed as warnings and admitted.
/// Router, runtime and ownership labels and external log drivers still refuse.
#[test]
fn inert_logging_and_metadata_labels_are_admitted_with_review_warnings() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let prepare = |web: &dyn Fn(&mut Value)| {
        let mut document = compose(&image, "marker", false);
        web(&mut document["services"]["web"]);
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let codes: Vec<(String, String)> = review
            .plan
            .diagnostics
            .iter()
            .map(|d| (d.severity.clone(), d.code.clone()))
            .collect();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        );
        let admitted = inputs.and_then(|inputs| {
            config::prepare(inputs, &goals(), &"a".repeat(32), &"b".repeat(32), None)
        });
        (codes, admitted.map(|_| ()).map_err(|error| error.code))
    };
    let warned = |codes: &[(String, String)], code: &str| {
        codes
            .iter()
            .filter(|(severity, found)| severity == "warning" && found == code)
            .count()
    };

    let (codes, admitted) = prepare(&|web| {
        web["logging"] = json!({"driver":"json-file","options":{"max-size":"10m"}});
        web["labels"] =
            json!({"com.example.team":"web","org.opencontainers.image.source":"synthetic"});
    });
    assert_eq!(admitted, Ok(()), "{codes:?}");
    assert_eq!(warned(&codes, "logging_not_applied"), 1);
    // One warning per service, however many labels it carries.
    assert_eq!(warned(&codes, "labels_not_applied"), 1);
    assert!(codes.iter().all(|(severity, _)| severity != "error"));

    // Control: without them there is nothing to warn about.
    let (codes, admitted) = prepare(&|_| {});
    assert_eq!(admitted, Ok(()));
    assert_eq!(warned(&codes, "logging_not_applied"), 0);
    assert_eq!(warned(&codes, "labels_not_applied"), 0);

    // An external log sink is still an error at review and is not admitted.
    let (codes, admitted) = prepare(&|web| {
        web["logging"] = json!({"driver":"syslog"});
    });
    assert!(codes.contains(&("error".into(), "external_logging_driver".into())));
    assert!(admitted.is_err());

    // Foreign router labels stay refused; generated metadata is inert.
    for key in [
        "traefik.enable",
        "caddy.header",
        "caddy_ingress_network",
        "caddy_0",
    ] {
        let (codes, admitted) = prepare(&|web| {
            web["labels"] = json!({ key: "x" });
        });
        assert!(
            codes.contains(&("error".into(), "external_route_or_owner_label".into())),
            "{key}: {codes:?}"
        );
        assert!(admitted.is_err(), "{key}");
        assert_eq!(warned(&codes, "labels_not_applied"), 0, "{key}");
    }
}

/// A routed service has its own label check (`routes::validate_plan`). Plain
/// metadata beside valid routing labels must not turn into a route refusal.
#[test]
fn a_routed_service_may_carry_metadata_labels() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let outcome = |extra: Option<(&str, &str)>| {
        let mut document = compose(&image, "marker", false);
        let mut labels = json!({"caddy":"web.example.test",
            "caddy.reverse_proxy":"{{upstreams 3000}}","caddy.tls":"internal"});
        if let Some((key, value)) = extra {
            labels[key] = json!(value);
        }
        document["services"]["web"]["labels"] = labels;
        document["services"]["web"]["healthcheck"] = json!({"x-hack-http":{"port":3000,
            "path":"/health","interval_ms":100,"timeout_ms":500,"retries":3,"start_period_ms":0}});
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let compatible = review.plan.enrollment_compatible;
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        );
        let prepared = inputs.and_then(|inputs| {
            config::prepare_delivery(
                inputs,
                &goals(),
                &"a".repeat(32),
                &"b".repeat(32),
                None,
                config::DeliveryOptions {
                    routing_enrolled: true,
                    ..Default::default()
                },
            )
        });
        (compatible, prepared.map(|_| ()).map_err(|error| error.code))
    };
    let plain = outcome(None);
    assert!(plain.0);
    // Lowering the route's HTTP probe needs the native-http-probe build, so the
    // baseline itself may stop later; it never stops at the route check.
    assert_ne!(plain.1, Err("graph_route_binding"));
    // Metadata changes nothing: same review verdict, same preparation outcome.
    assert_eq!(outcome(Some(("com.example.team", "web"))), plain);
    // Control: another router label beside the route is still refused at review.
    let extra_router_label = outcome(Some(("caddy.header", "X")));
    assert!(!extra_router_label.0);
    assert!(extra_router_label.1.is_err());
}

#[test]
fn declared_amd64_requires_the_explicit_emulation_opt_in() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    // An amd64 host guest runs amd64 natively and never runs arm64. The pool,
    // which owns translation, exists only where the guest is arm64.
    let arm = crate::provider::direct_vmm::host::guest_platform().unwrap_or_default()
        == crate::provider::image_platform::ImagePlatform::LinuxArm64;
    for (platform, opted, admitted) in [
        (None, false, true),
        (Some("linux/arm64"), false, arm),
        (Some("linux/amd64"), false, !arm),
        (
            Some("linux/amd64"),
            true,
            !arm || cfg!(not(target_os = "linux")),
        ),
        (None, true, true),
    ] {
        let mut document = compose(&format!("sha256:{}", "a".repeat(64)), "marker", false);
        if let Some(platform) = platform {
            document["services"]["web"]["platform"] = json!(platform);
        }
        if opted {
            document["services"]["web"]["x-hack-amd64-emulation"] = json!("prefer-native");
        }
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        match config::prepare(inputs, &goals(), &"a".repeat(32), &"b".repeat(32), None) {
            Ok(prepared) => {
                assert!(admitted, "{platform:?} {opted}");
                let web = prepared
                    .resources
                    .values()
                    .find(|resource| resource.key == "web" && resource.kind == Kind::Container)
                    .unwrap();
                // Only the opted-in service may later admit an amd64 image; the others stay
                // arm64-only regardless of what the engine holds.
                assert_eq!(
                    web.amd64_emulation,
                    opted.then_some(crate::project::Amd64Emulation::PreferNative)
                );
                assert!(
                    prepared
                        .resources
                        .values()
                        .filter(|resource| resource.key != "web")
                        .all(|resource| resource.amd64_emulation.is_none())
                );
            }
            Err(error) => {
                assert!(!admitted, "{platform:?} {opted}");
                assert_eq!(error.code, "graph_subset");
            }
        }
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn compose_restart_policies_lower_to_engine_policies_with_receipt_authority() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    for (web, init, expected) in [
        (None, None, Ok((json!({"Name":"no"}), None))),
        (
            Some("unless-stopped"),
            Some("on-failure:2"),
            Ok((
                json!({"Name":"unless-stopped","MaximumRetryCount":0}),
                Some(restart_policy::RestartPolicy::UnlessStopped),
            )),
        ),
        (
            Some("always"),
            Some("no"),
            Ok((
                json!({"Name":"always","MaximumRetryCount":0}),
                Some(restart_policy::RestartPolicy::Always),
            )),
        ),
        (
            Some("on-failure:3"),
            None,
            Ok((
                json!({"Name":"on-failure","MaximumRetryCount":3}),
                Some(restart_policy::RestartPolicy::OnFailure {
                    maximum_retry_count: 3,
                }),
            )),
        ),
        // A completion goal cannot use an unconditional policy (review and graph).
        (None, Some("unless-stopped"), Err(())),
    ] {
        let mut document = compose(&format!("sha256:{}", "a".repeat(64)), "marker", false);
        if let Some(value) = web {
            document["services"]["web"]["restart"] = json!(value);
        }
        if let Some(value) = init {
            document["services"]["init"]["restart"] = json!(value);
        }
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let compiled = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        );
        let result = compiled.and_then(|inputs| {
            config::prepare(inputs, &goals(), &"a".repeat(32), &"b".repeat(32), None)
        });
        let Ok((policy, admitted)) = expected else {
            assert!(result.is_err(), "{web:?} {init:?}");
            continue;
        };
        let prepared = result.unwrap();
        assert_eq!(
            prepared.configs["web"]["HostConfig"]["RestartPolicy"],
            policy
        );
        assert_eq!(prepared.resources["container:web"].restart_policy, admitted);
        // `check` never declared a policy and keeps Docker's `no`.
        assert_eq!(
            prepared.configs["check"]["HostConfig"]["RestartPolicy"],
            json!({"Name":"no"})
        );
        assert!(
            prepared.resources["container:check"]
                .restart_policy
                .is_none()
        );
        let init_policy = prepared.resources["container:init"].restart_policy;
        assert_eq!(
            init_policy,
            (init == Some("on-failure:2")).then_some(restart_policy::RestartPolicy::OnFailure {
                maximum_retry_count: 2
            })
        );
        // The admitted policy is part of the retained resource binding: a replay
        // under a different policy cannot adopt these containers.
        let mut changed = prepared.resources.clone();
        changed.get_mut("container:web").unwrap().restart_policy = if admitted.is_some() {
            None
        } else {
            Some(restart_policy::RestartPolicy::Always)
        };
        assert!(same_resource_bindings(
            &prepared.resources,
            &prepared.resources
        ));
        assert!(!same_resource_bindings(&changed, &prepared.resources));
        // Receipt encoding omits an absent policy so existing receipts are unchanged.
        let encoded = serde_json::to_value(&prepared.resources["container:check"]).unwrap();
        assert!(encoded.get("restart_policy").is_none());
    }
}
#[test]
fn compose_restart_policy_drops_for_managed_delivery_and_refuses_host_dependencies() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let document = json!({"services":{"worker":{
        "image":image, "read_only":true, "network_mode":"none", "init":true,
        "entrypoint":["/bin/worker"], "restart":"unless-stopped",
        "environment":{"TOKEN":null}
    }}});
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let managed = BTreeMap::from([(
        "worker".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-restart-canary".into())]),
    )]);
    let scoped = project::inputs::compile_scoped(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
        &managed,
    )
    .unwrap();
    // HACK-2324: managed delivery starts without the engine policy instead of
    // refusing; values are delivered once and never kept for a restart.
    let prepared = config::prepare_delivery(
        scoped.executable,
        &BTreeMap::from([("worker".into(), Condition::Started)]),
        &token(),
        &token(),
        None,
        config::DeliveryOptions {
            environment: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        prepared.configs["worker"]["HostConfig"]["RestartPolicy"],
        json!({"Name":"no"})
    );
    assert!(
        prepared.resources["container:worker"]
            .restart_policy
            .is_none()
    );
    let document = json!({"services":{"worker":{
        "image":image, "read_only":true, "init":true, "entrypoint":["/bin/worker"],
        "restart":"always", "networks":["private"],
        "extra_hosts":["db.example.test:host-gateway"]
    }},"networks":{"private":{"internal":true}}});
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    let error = config::prepare_delivery(
        inputs,
        &BTreeMap::from([("worker".into(), Condition::Started)]),
        &token(),
        &token(),
        None,
        config::DeliveryOptions {
            dependency_hosts: true,
            ..Default::default()
        },
    )
    .err()
    .unwrap();
    assert_eq!(error.code, "graph_restart_policy");
}
#[test]
fn restarting_observation_requires_receipt_admission() {
    let restarting = json!({"State":{"Running":true,"Restarting":true,"Status":"restarting",
        "Pid":0,"Dead":false,"OOMKilled":true,"ExitCode":137}});
    assert_eq!(observation(&restarting).unwrap(), Observation::Restarting);
    for (field, value) in [
        ("Running", json!(false)),
        ("Pid", json!(9)),
        ("Dead", json!(true)),
    ] {
        let mut changed = restarting.clone();
        changed["State"][field] = value;
        assert!(observation(&changed).is_err(), "{field}");
    }
    // OOM evidence of a previous incarnation is not a terminal Dead state while
    // the engine is restarting; once restarts stop it is an ordinary failure.
    let mut stopped = restarting.clone();
    stopped["State"]["Restarting"] = json!(false);
    stopped["State"]["Running"] = json!(false);
    stopped["State"]["Status"] = json!("exited");
    assert_eq!(observation(&stopped).unwrap(), Observation::Dead);
}
#[test]
fn receipt_restart_authority_admits_owner_supervised_publication() {
    let container = Resource {
        routing: None,
        loopback_ports: Vec::new(),
        networks: None,
        outbound: false,
        cache: None,
        cache_provenance: None,
        disposable_caches: Vec::new(),
        restart_policy: Some(restart_policy::RestartPolicy::UnlessStopped),
        kind: Kind::Container,
        key: "worker".into(),
        name: "owned-worker".into(),
        id: None,
        cleanup_observed_create: false,
        image: None,
        phase: "absent".into(),
        amd64_emulation: None,
    };
    assert!(restart_policy_valid(
        &container,
        false,
        Some(&Condition::Started)
    ));
    let mut published = container.clone();
    published.loopback_ports = vec![LoopbackPort {
        host_port: 8787,
        target: 3000,
    }];
    assert!(restart_policy_valid(
        &published,
        false,
        Some(&Condition::Started)
    ));
    // The foreground owner also supervises routed restart policies.
    let mut routed = container.clone();
    routed.routing = Some(
        serde_json::from_value(json!({"hostnames":["worker.example.test"],"port":3000})).unwrap(),
    );
    assert!(restart_policy_valid(
        &routed,
        false,
        Some(&Condition::Started)
    ));
    // Publication without a policy, and the existing refusals, are unchanged.
    published.restart_policy = None;
    assert!(restart_policy_valid(
        &published,
        true,
        Some(&Condition::Completed)
    ));
    assert!(!restart_policy_valid(
        &container,
        true,
        Some(&Condition::Started)
    ));
    assert!(!restart_policy_valid(
        &container,
        false,
        Some(&Condition::Completed)
    ));
    let mut retrying = container.clone();
    retrying.restart_policy = Some(restart_policy::RestartPolicy::OnFailure {
        maximum_retry_count: 2,
    });
    assert!(restart_policy_valid(
        &retrying,
        false,
        Some(&Condition::Completed)
    ));
    let mut network = container.clone();
    network.kind = Kind::Network;
    assert!(!restart_policy_valid(&network, false, None));
}
#[test]
fn lock_free_observation_reports_restarting_only_under_an_admitted_policy() {
    let container = |restart_policy| Resource {
        routing: None,
        loopback_ports: Vec::new(),
        networks: None,
        outbound: false,
        cache: None,
        cache_provenance: None,
        disposable_caches: Vec::new(),
        restart_policy,
        kind: Kind::Container,
        key: "worker".into(),
        name: "owned-worker".into(),
        id: Some("a".repeat(64)),
        cleanup_observed_create: false,
        image: None,
        phase: "started".into(),
        amd64_emulation: None,
    };
    let admitted = container(Some(restart_policy::RestartPolicy::UnlessStopped));
    let legacy = container(None);
    let restarting = json!({"State":{"Running":true,"Restarting":true,"Status":"restarting",
        "Pid":0,"Dead":false,"OOMKilled":false,"ExitCode":1}});
    // A pending restart is neither running nor stopped for exit observers.
    assert_eq!(
        observed_service_state(&admitted, &restarting).unwrap(),
        json!({"state":"restarting"})
    );
    assert_eq!(
        observed_service_state(&legacy, &restarting).unwrap(),
        json!({"state":"unknown"})
    );
    let exited = json!({"State":{"Running":false,"Restarting":false,"Status":"exited",
        "Pid":0,"Dead":false,"OOMKilled":false,"ExitCode":1}});
    for resource in [&admitted, &legacy] {
        assert_eq!(
            observed_service_state(resource, &exited).unwrap(),
            json!({"state":"exited","code":1})
        );
    }
    let paused = json!({"State":{"Running":false,"Restarting":false,"Status":"paused"}});
    assert_eq!(
        observed_service_state(&admitted, &paused).unwrap(),
        json!({"state":"unknown"})
    );
}
#[test]
fn compose_pid_limit_is_opt_in_and_explicit_limits_remain_verified() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    for limit in [None, Some(64), Some(128), Some(129)] {
        let mut document = compose(&format!("sha256:{}", "a".repeat(64)), "marker", false);
        if let Some(limit) = limit {
            document["services"]["web"]["pids_limit"] = json!(limit);
        }
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let result = config::prepare(inputs, &goals(), &"a".repeat(32), &"b".repeat(32), None);
        if limit == Some(129) {
            assert_eq!(result.err().unwrap().code, "graph_budget");
            continue;
        }
        let prepared = result.unwrap();
        let host = &prepared.configs["web"]["HostConfig"];
        assert_eq!(
            host.get("PidsLimit"),
            limit.map(|value| json!(value)).as_ref()
        );
        let mut observed = host.clone();
        observed["PidsLimit"] = json!(0);
        if limit.is_some() {
            assert_eq!(
                mismatch(host, &observed, "HostConfig").as_deref(),
                Some("HostConfig.PidsLimit")
            );
        } else {
            // Docker may materialize its own default; omission does not claim a limit.
            assert!(mismatch(host, &observed, "HostConfig").is_none());
        }
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn compose_shared_memory_is_bounded_without_double_counting_memory() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    for (shm, memory, expected) in [
        (None, None, Some(64 * 1024 * 1024)),
        (Some(json!("1gb")), None, Some(1024 * 1024 * 1024)),
        (Some(json!("1gb")), Some("512m"), Some(1024 * 1024 * 1024)),
        (Some(json!("1gb")), Some("4g"), Some(1024 * 1024 * 1024)),
        (Some(json!("1b")), None, Some(1)),
        (Some(json!("1073741825b")), None, None),
        (Some(json!("0b")), None, None),
        (Some(json!(-1)), None, None),
        (Some(json!("-1gb")), None, None),
        (Some(json!("not-a-size")), None, None),
    ] {
        let mut service = json!({"image":image,"network_mode":"none","command":["true"]});
        if let Some(shm) = shm {
            service["shm_size"] = shm;
        }
        if let Some(memory) = memory {
            service["mem_limit"] = json!(memory);
        }
        let mut document = json!({"services":{"chrome":service}});
        let mut goals = BTreeMap::from([("chrome".into(), Condition::Completed)]);
        if memory == Some("4g") {
            // Fill the 5.5GiB explicit reservation budget; tmpfs ceilings must not add to it.
            document["services"]["peer"] = json!({"image":image,"network_mode":"none","command":["true"],"mem_limit":"1536m","shm_size":"1gb"});
            goals.insert("peer".into(), Condition::Completed);
        }
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = match project::plan(&candidate, fixture.options()) {
            Ok(review) => review,
            Err(error) => {
                assert!(
                    expected.is_none(),
                    "unexpected parser refusal: {}",
                    error.code
                );
                continue;
            }
        };
        let compiled = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        );
        let result = compiled.and_then(|inputs| {
            config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None)
        });
        let Some(expected) = expected else {
            assert!(result.is_err());
            continue;
        };
        let prepared = result.unwrap();
        let config = &prepared.configs["chrome"];
        assert_eq!(config["HostConfig"]["ShmSize"], json!(expected));
        let expected_memory = match memory {
            Some("512m") => 512 * 1024 * 1024_u64,
            Some("4g") => 4 * 1024 * 1024 * 1024_u64,
            _ => 0,
        };
        assert_eq!(config["HostConfig"]["Memory"], json!(expected_memory));
        let mut changed = config.clone();
        changed["HostConfig"]["ShmSize"] = json!(expected + 1);
        assert_eq!(
            mismatch(config, &changed, "request").as_deref(),
            Some("request.HostConfig.ShmSize")
        );
        assert!(contains_request(config, config));
        assert!(!contains_request(config, &changed));
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn omitted_service_limits_share_pool_and_explicit_caps_remain_enforced() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    for (count, cpu, memory, accepted) in [
        (14, None, None, true),
        (32, None, None, true),
        (33, None, None, false),
        (1, Some(0.5), Some(64 * 1024 * 1024), true),
        (1, Some(0.5), None, true),
        (1, None, Some(64 * 1024 * 1024), true),
        (1, Some(f64::NAN), None, false),
        (1, Some(f64::INFINITY), None, false),
        (1, Some(0.0), None, false),
        (1, Some(-0.5), None, false),
        (1, Some(0.05), None, false),
        (1, Some(2.1), None, false),
        (1, None, Some(0), false),
        (1, None, Some(8 * 1024 * 1024), false),
        (1, None, Some(MAX_MEMORY_BYTES + 1), false),
        (3, Some(2.0), None, false),
        (2, None, Some(3 * 1024 * 1024 * 1024), false),
    ] {
        let services: serde_json::Map<String, Value> = (0..count).map(|i| (format!("job-{i}"),json!({"image":image,"read_only":true,"network_mode":"none","command":["true"]}))).collect();
        let goals = services
            .keys()
            .map(|name| (name.clone(), Condition::Completed))
            .collect();
        state::write(
            &fixture.0.join("compose.yaml"),
            &json!({"services":services}),
        )
        .unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let mut inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        for service in inputs.review.plan.services.values_mut() {
            service.limits.cpus = cpu;
            service.limits.memory_bytes = memory;
        }
        let result = config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None);
        if !accepted {
            assert_eq!(result.err().unwrap().code, "graph_budget");
            continue;
        }
        let prepared = result.unwrap();
        assert_eq!(prepared.configs.len(), count);
        for config in prepared.configs.values() {
            assert_eq!(config["HostConfig"]["Memory"], json!(memory.unwrap_or(0)));
            assert_eq!(
                config["HostConfig"]["NanoCpus"],
                json!((cpu.unwrap_or(0.0) * 1e9) as u64)
            );
        }
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn lowered_named_volume_covers_image_volume_and_subpath_or_missing_cover_refuses() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let declared = json!({"/var/lib/data":{}});
    for (mounts, admitted) in [
        (json!(["state:/var/lib/data/"]), true),
        (json!(["state:/var/lib/other"]), false),
        (json!(["state:/var/lib/data:ro"]), false),
        (
            json!([{"type":"volume","source":"state","target":"/var/lib/data","volume":{"subpath":"db"}}]),
            false,
        ),
    ] {
        state::write(
            &fixture.0.join("compose.yaml"),
            &json!({"services":{"db":{"image":image,"user":"999:999","network_mode":"none","volumes":mounts}},"volumes":{"state":{}}}),
        )
        .unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let goals = BTreeMap::from([("db".to_string(), Condition::Started)]);
        let prepared =
            config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None).unwrap();
        assert_eq!(prepared.configs["db"]["User"], "999:999");
        let result = image_volumes::admit(&declared, &prepared.configs["db"], &prepared.resources);
        if admitted {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().code, image_volumes::UNCOVERED);
        }
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn graph_volume_budget_admits_sixteen_named_volumes_and_refuses_seventeen() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    for (count, accepted) in [(MAX_VOLUMES, true), (MAX_VOLUMES + 1, false)] {
        assert_eq!(MAX_VOLUMES, 16);
        let mounts: Vec<String> = (0..count).map(|i| format!("data-{i}:/data/{i}")).collect();
        let volumes: serde_json::Map<String, Value> = (0..count)
            .map(|i| (format!("data-{i}"), json!({})))
            .collect();
        state::write(
            &fixture.0.join("compose.yaml"),
            &json!({"services":{"job":{"image":image,"network_mode":"none","command":["true"],"volumes":mounts}},"volumes":volumes}),
        )
        .unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let goals = BTreeMap::from([("job".to_string(), Condition::Completed)]);
        let result = config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None);
        if !accepted {
            assert_eq!(result.err().unwrap().code, "graph_budget");
            continue;
        }
        let prepared = result.unwrap();
        let owned = prepared
            .resources
            .values()
            .filter(|resource| resource.kind == Kind::Volume)
            .count();
        assert_eq!(owned, count);
        assert!(resource_counts_fit(&prepared.resources));
    }
    assert!(!candidate.state_root.exists());
}
#[test]
fn graph_anonymous_volume_counts_toward_the_selected_volume_budget() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    for named in [15, 16] {
        let mut mounts: Vec<Value> = (0..named)
            .map(|index| json!(format!("data-{index}:/data/{index}")))
            .collect();
        mounts.push(json!("/anonymous"));
        let volumes: serde_json::Map<String, Value> = (0..named)
            .map(|index| (format!("data-{index}"), json!({})))
            .collect();
        state::write(&fixture.0.join("compose.yaml"), &json!({
            "services":{"job":{"image":image,"network_mode":"none","command":["true"],"volumes":mounts}},
            "volumes":volumes
        })).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        assert_eq!(review.plan.volumes.len(), named + 1);
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let result = config::prepare(
            inputs,
            &BTreeMap::from([("job".into(), Condition::Completed)]),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
        );
        if named == 16 {
            assert_eq!(result.err().unwrap().code, "graph_budget");
        } else {
            let prepared = result.unwrap();
            assert_eq!(
                prepared
                    .resources
                    .values()
                    .filter(|r| r.kind == Kind::Volume)
                    .count(),
                16
            );
        }
    }
    assert!(!candidate.state_root.exists());
}

#[test]
fn graph_inactive_anonymous_volume_is_planned_but_not_created_or_counted() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let mounts: Vec<_> = (0..16)
        .map(|index| format!("data-{index}:/data/{index}"))
        .collect();
    let volumes: serde_json::Map<String, Value> = (0..16)
        .map(|index| (format!("data-{index}"), json!({})))
        .collect();
    state::write(&fixture.0.join("compose.yaml"), &json!({
        "services":{
            "job":{"image":image,"network_mode":"none","command":["true"],"volumes":mounts},
            "debug":{"image":image,"network_mode":"none","profiles":["debug"],"volumes":["/anonymous"]}
        },"volumes":volumes
    })).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let inactive = &review.plan.services["debug"];
    assert!(!inactive.active);
    let generated = inactive.mounts[0].source.clone();
    assert!(generated.starts_with("hack-anonymous-"));
    assert!(review.plan.volumes.contains_key(&generated));
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    let prepared = config::prepare(
        inputs,
        &BTreeMap::from([("job".into(), Condition::Completed)]),
        &"a".repeat(32),
        &"b".repeat(32),
        None,
    )
    .unwrap();
    assert!(!prepared.configs.contains_key("debug"));
    assert!(
        !prepared
            .resources
            .contains_key(&format!("volume:{generated}"))
    );
    assert_eq!(
        prepared
            .resources
            .values()
            .filter(|r| r.kind == Kind::Volume)
            .count(),
        16
    );
    assert!(!candidate.state_root.exists());
}

#[test]
fn graph_anonymous_volume_lowers_to_owned_storage_with_image_copy_up() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    state::write(&fixture.0.join("compose.yaml"), &json!({
        "services":{"web":{"image":format!("sha256:{}", "a".repeat(64)),"network_mode":"none","volumes":["/data"]}}
    })).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let generated = review.plan.services["web"].mounts[0].source.clone();
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    let run = "a".repeat(32);
    let owner = "b".repeat(32);
    let prepared = config::prepare(
        inputs,
        &BTreeMap::from([("web".into(), Condition::Started)]),
        &run,
        &owner,
        None,
    )
    .unwrap();
    let volume = &prepared.resources[&format!("volume:{generated}")];
    assert_eq!(volume.kind, Kind::Volume);
    assert_eq!(volume.phase, "reserved");
    assert!(volume.name.starts_with(&format!("hkg-{run}-volume-")));
    assert!(volume.cache.is_none());
    let owned = labels(&owner, &run, &prepared.namespace, &prepared.plan_id, volume);
    assert_eq!(owned["io.hack-local.owner"], owner);
    assert_eq!(owned["io.hack-local.resource"], generated);
    let mount = &prepared.configs["web"]["HostConfig"]["Mounts"][0];
    assert_eq!(mount["Type"], "volume");
    assert_eq!(mount["Source"], volume.name);
    assert_eq!(mount["Target"], "/data");
    assert_eq!(mount["ReadOnly"], false);
    assert!(mount.get("VolumeOptions").is_none());
    image_volumes::admit(
        &json!({"/data":{}}),
        &prepared.configs["web"],
        &prepared.resources,
    )
    .unwrap();
    assert!(!candidate.state_root.exists());
}

#[test]
fn larger_graphs_fit_by_resources_and_receipts_keep_matching_bounds() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    for (count, cpus, memory, accepted) in [
        (1, 2.0, "3g", true),
        (1, 2.0, "4g", true),
        (1, 2.0, "4097m", false),
        (2, 1.0, "3g", false),
        (12, 0.1, "32m", true),
        (32, 0.1, "32m", true),
        (33, 0.1, "32m", false),
        (12, 0.5, "32m", false),
        (32, 0.1, "256m", false),
    ] {
        let services: serde_json::Map<String, Value> = (0..count)
            .map(|i| (format!("job-{i}"), json!({"image":image,"read_only":true,"network_mode":"none","cpus":cpus,"mem_limit":memory,"command":["true"]})))
            .collect();
        let goals = services
            .keys()
            .map(|name| (name.clone(), Condition::Completed))
            .collect();
        state::write(
            &fixture.0.join("compose.yaml"),
            &json!({"services":services}),
        )
        .unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let result = config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None);
        if !accepted {
            assert_eq!(result.err().unwrap().code, "graph_budget");
            continue;
        }
        let prepared = result.unwrap();
        assert_eq!(prepared.configs.len(), count);
        assert!(resource_counts_fit(&prepared.resources));
        if count == MAX_SERVICES {
            let mut resources = prepared.resources.clone();
            let template = resources.values().next().unwrap().clone();
            for (kind, maximum) in [(Kind::Network, MAX_NETWORKS), (Kind::Volume, MAX_VOLUMES)] {
                for index in 0..maximum {
                    let key = format!("{}:{index}", kind.word());
                    resources.insert(
                        key,
                        Resource {
                            routing: None,
                            networks: None,
                            outbound: false,
                            cache: None,
                            cache_provenance: None,
                            disposable_caches: Vec::new(),
                            restart_policy: None,
                            kind,
                            ..template.clone()
                        },
                    );
                }
            }
            assert!(resource_counts_fit(&resources));
            for kind in [Kind::Container, Kind::Network, Kind::Volume] {
                let mut overflow = resources.clone();
                overflow.insert(
                    "excess".into(),
                    Resource {
                        routing: None,
                        networks: None,
                        outbound: false,
                        cache: None,
                        cache_provenance: None,
                        disposable_caches: Vec::new(),
                        restart_policy: None,
                        kind,
                        ..template.clone()
                    },
                );
                assert!(!resource_counts_fit(&overflow));
            }
        }
    }
    assert!(!candidate.state_root.exists());
}

#[test]
fn config_projection_allows_engine_defaults_but_detects_drift() {
    assert!(contains_request(
        &json!({"Cmd":[],"HostConfig":{"Memory":123}}),
        &json!({"Cmd":null,"HostConfig":{"Memory":123,"Other":true},"Other":true})
    ));
    assert!(!contains_request(
        &json!({"HostConfig":{"Memory":123}}),
        &json!({"HostConfig":{"Memory":124}})
    ));
    assert!(contains_request(&json!({"ReadOnly":false}), &json!({})));
    assert!(contains_request(&json!({"Mounts":[]}), &json!({})));
    assert!(!contains_request(&json!({"CapDrop":["ALL"]}), &json!({})));
    assert!(!contains_request(&json!({"ReadOnly":true}), &json!({})));
    assert!(!contains_request(
        &json!({"ReadOnly":false}),
        &json!({"ReadOnly":true})
    ));
    assert!(!contains_request(&json!(["ALL"]), &json!(["ALL", "OTHER"])));
}
fn cli(candidate: &Candidate, args: &[&str]) -> Result<Value, CandidateError> {
    let output = Command::new(
        candidate
            .state_root
            .join("target/release/hack-runtime-candidate"),
    )
    .arg("--candidate-root")
    .arg(&candidate.checkout)
    .arg("graph")
    .args(args)
    .output()
    .map_err(state::io)?;
    if output.stdout.len() > 65536 || output.stderr.len() > 16384 {
        return Err(error("graph_test", "CLI output exceeded fixture bounds."));
    }
    if !output.status.success() {
        let value: Value = serde_json::from_slice(&output.stderr).unwrap_or(Value::Null);
        if let Some(index) = args.iter().position(|v| *v == "--run-id") {
            let run = args[index + 1];
            state::write(
                &candidate
                    .state_root
                    .join("review/wu07")
                    .join(format!("driver-{run}-last-cli-error.json")),
                &value,
            )?;
        }
        return Err(error(
            "graph_test_cli",
            value["code"]
                .as_str()
                .unwrap_or("unknown CLI failure")
                .to_owned(),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|_| error("graph_test", "Invalid CLI receipt."))
}
fn launch(
    candidate: &Candidate,
    fixture: &Fixture,
    run: &str,
    action: &str,
) -> Result<Value, CandidateError> {
    let review = project::plan(candidate, fixture.options())?;
    cli(
        candidate,
        &[
            action,
            "--project",
            fixture.0.to_str().unwrap(),
            "--file",
            "compose.yaml",
            "--expect-plan",
            &review.plan_id,
            "--run-id",
            run,
            "--ready",
            "init=completed",
            "--ready",
            "web=healthy",
            "--ready",
            "check=completed",
            "--timeout-seconds",
            "30",
        ],
    )
}
#[test]
#[ignore = "Manual owned macOS development VM, pinned Bun image and external watchdog required"]
fn owned_driver_live() -> Result<(), CandidateError> {
    let candidate = Candidate::discover(Path::new(
        &std::env::var("HACK_LOCAL_TEST_ROOT").expect("root"),
    ))?;
    let image = std::env::var("HACK_LOCAL_TEST_IMAGE").expect("image");
    let fixture = Fixture::new();
    let run = token();
    let failed = token();
    let mut foreign: Option<(String, String)> = None;
    let evidence = candidate.state_root.join("review/wu07");
    state::private_directory(&evidence)?;
    state::write(
        &evidence.join(format!("driver-{run}.json")),
        &json!({"phase":"intent","run":run,"failed_run":failed}),
    )?;
    let result = (|| {
        state::write(
            &fixture.0.join("compose.yaml"),
            &compose(&image, &run, true),
        )?;
        if !matches!(launch(&candidate,&fixture,&failed,"run"),Err(e) if e.message=="graph_service_failed")
        {
            return Err(error(
                "graph_test",
                "Failed init did not block dependent launch.",
            ));
        }
        let snapshot = cli(&candidate, &["inspect", "--run-id", &failed])?;
        if snapshot["observations"]["container:web"]["state"] != "absent"
            || snapshot["observations"]["container:check"]["state"] != "absent"
        {
            return Err(error(
                "graph_test",
                "Failed init created downstream services.",
            ));
        }
        cli(
            &candidate,
            &["cleanup", "--run-id", &failed, "--remove-data"],
        )?;
        state::write(
            &fixture.0.join("compose.yaml"),
            &compose(&image, &run, false),
        )?;
        source_reservation_blocks_graph(&candidate, &fixture, &image, &token(), "run")?;
        let first = launch(&candidate, &fixture, &run, "run")?;
        source_launch_is_blocked(&candidate, &image)?;
        if launch(&candidate, &fixture, &run, "run").is_ok() {
            return Err(error("graph_test", "Duplicate attempt replayed."));
        }
        if launch(&candidate, &fixture, &run, "restart").is_ok() {
            return Err(error("graph_test", "Restart accepted a running graph."));
        }
        let before_vm_token = {
            let engine = Engine::connect(&candidate)?;
            let web = engine.request(
                Method::GET,
                &format!(
                    "/v1.53/containers/{}/json",
                    first["resources"]["container:web"]["id"]
                        .as_str()
                        .expect("web ID")
                ),
                None,
            )?;
            let interval = &web["Config"]["Healthcheck"]["StartInterval"];
            assert!(interval.is_null() || interval == 0, "{interval}");
            let (output, _, _) = engine.logs(
                first["resources"]["container:init"]["id"]
                    .as_str()
                    .expect("init"),
            )?;
            output.lines().last().unwrap_or_default().to_owned()
        };
        super::super::lifecycle::kill_owned_vm_for_test(&candidate)?;
        super::super::recover(&candidate)?;
        super::super::up_with_profile(&candidate, super::super::Profile::Development)?;
        source_reservation_blocks_graph(&candidate, &fixture, &image, &run, "restart")?;
        let second = launch(&candidate, &fixture, &run, "restart")?;
        for name in ["init", "web", "check"] {
            let key = format!("container:{name}");
            if first["resources"][&key]["id"] != second["resources"][&key]["id"] {
                return Err(error("graph_test", "Restart recreated a container."));
            }
        }
        if !matches!(launch(&candidate, &fixture, &run, "restore"), Err(e) if e.message == "graph_restore_refused")
        {
            return Err(error("graph_test", "Restore accepted live compute."));
        }
        {
            let engine = Engine::connect(&candidate)?;
            let (output, _, _) = engine.logs(
                second["resources"]["container:init"]["id"]
                    .as_str()
                    .expect("init"),
            )?;
            if before_vm_token.len() != 36
                || output.lines().last() != Some(before_vm_token.as_str())
            {
                return Err(error(
                    "graph_test",
                    "Abrupt VM loss lost committed database token.",
                ));
            }
        }
        let prior_token = {
            let engine = Engine::connect(&candidate)?;
            let (output, _, _) = engine.logs(
                second["resources"]["container:init"]["id"]
                    .as_str()
                    .expect("init ID"),
            )?;
            output.lines().last().unwrap_or_default().to_owned()
        };
        cli(&candidate, &["cleanup", "--run-id", &run])?;
        if !matches!(cli(&candidate, &["archive", "--run-id", &run]), Err(e) if e.message == "graph_archive_refused")
        {
            return Err(error("graph_test", "Archive accepted retained data."));
        }
        let restored = launch(&candidate, &fixture, &run, "restore")?;
        {
            let engine = Engine::connect(&candidate)?;
            let web = engine.request(
                Method::GET,
                &format!(
                    "/v1.53/containers/{}/json",
                    restored["resources"]["container:web"]["id"]
                        .as_str()
                        .expect("web ID")
                ),
                None,
            )?;
            assert_eq!(
                web["Config"]["Healthcheck"]["StartInterval"],
                crate::project::DEFAULT_START_INTERVAL_NANOS
            );
            let (output, _, _) = engine.logs(
                restored["resources"]["container:init"]["id"]
                    .as_str()
                    .expect("init ID"),
            )?;
            if prior_token.len() != 36 || output.lines().last() != Some(prior_token.as_str()) {
                return Err(error(
                    "graph_test",
                    "Restore lost the database-generated token.",
                ));
            }
        }
        for name in ["init", "web", "check"] {
            if restored["resources"][format!("container:{name}")]["id"]
                == second["resources"][format!("container:{name}")]["id"]
            {
                return Err(error(
                    "graph_test",
                    "Restore did not recreate removed compute.",
                ));
            }
        }
        if restored["resources"]["volume:data"]["name"]
            != second["resources"]["volume:data"]["name"]
        {
            return Err(error(
                "graph_test",
                "Restore changed retained volume identity.",
            ));
        }
        let previous: Receipt = super::restore_history::latest(&directory(&candidate, &run)?)?;
        if previous.phase != "stopped-data-retained" {
            return Err(error("graph_test", "Restore history is missing."));
        }
        // Simulate a lost create receipt while retaining its already-durable name reservation.
        let root = directory(&candidate, &run)?;
        let mut receipt: Receipt = state::read(&root.join("state.json"))?;
        let check = receipt.resources.get_mut("container:check").expect("check");
        check.id = None;
        check.phase = "uncertain".into();
        let check_name = check.name.clone();
        receipt.phase = "failed-retained".into();
        state::write(&root.join("state.json"), &receipt)?;
        if launch(&candidate, &fixture, &run, "restart").is_ok() {
            return Err(error("graph_test", "Uncertain graph restarted."));
        }
        let before_reconcile = cli(&candidate, &["inspect", "--run-id", &run])?;
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut pending = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(root.join("state.pending"))
                .map_err(state::io)?;
            pending
                .write_all(b"{interrupted journal")
                .map_err(state::io)?;
            pending.sync_all().map_err(state::io)?;
        }
        if !matches!(cli(&candidate, &["cleanup", "--run-id", &run]), Err(e) if e.message=="graph_journal_uncertain")
        {
            return Err(error(
                "graph_test",
                "Pending journal did not block cleanup.",
            ));
        }
        let reconciled = cli(&candidate, &["reconcile", "--run-id", &run])?;
        if reconciled["phase"] != "reconciled-cleanup-only"
            || fs::read(root.join("recovery-1/interrupted.pending")).map_err(state::io)?
                != b"{interrupted journal"
        {
            return Err(error(
                "graph_test",
                "Journal reconciliation did not preserve the partial file.",
            ));
        }
        let after_reconcile = cli(&candidate, &["inspect", "--run-id", &run])?;
        if before_reconcile["observations"] != after_reconcile["observations"]
            || launch(&candidate, &fixture, &run, "restart").is_ok()
        {
            return Err(error(
                "graph_test",
                "Reconciliation changed runtime state or allowed replay.",
            ));
        }
        cli(&candidate, &["cleanup", "--run-id", &run])?;
        let stopped = cli(&candidate, &["inspect", "--run-id", &run])?;
        if stopped["observations"]["volume:data"]["state"] != "present" {
            return Err(error(
                "graph_test",
                "Ordinary cleanup removed persistent data.",
            ));
        }
        // An unrelated replacement at a now-absent reserved name must never be adopted/deleted.
        {
            let engine = Engine::connect(&candidate)?;
            let value=engine.request(Method::POST,&format!("/v1.53/containers/create?name={check_name}"),Some(&json!({"Image":image,"Entrypoint":["/usr/local/bin/bun","-e","process.exit(0)"],"Labels":{"io.hack-local.foreign-fixture":run},"HostConfig":{"NetworkMode":"none","ReadonlyRootfs":true,"Memory":268435456,"PidsLimit":64,"NanoCpus":500000000}})))?;
            let id = value["Id"]
                .as_str()
                .filter(|v| hex(v, 64))
                .ok_or_else(|| error("graph_test", "Missing foreign fixture ID."))?
                .to_owned();
            foreign = Some((id, check_name));
        }
        if !matches!(cli(&candidate,&["cleanup","--run-id",&run,"--remove-data"]),Err(e) if e.message=="graph_foreign_resource")
        {
            return Err(error("graph_test", "Foreign replacement was not refused."));
        }
        Ok((first, second, stopped))
    })();
    if let Some((id, _)) = foreign {
        let engine = Engine::connect_cleanup(&candidate)?;
        let value = engine.request(Method::GET, &format!("/v1.53/containers/{id}/json"), None)?;
        if value["Config"]["Labels"]["io.hack-local.foreign-fixture"] != run {
            return Err(error("graph_test", "Foreign fixture ownership changed."));
        }
        engine.request(
            Method::DELETE,
            &format!("/v1.53/containers/{id}?force=true&v=true"),
            None,
        )?;
    }
    let cleanup = (|| {
        for id in [&failed, &run] {
            if directory(&candidate, id)?.join("state.json").exists() {
                cli(&candidate, &["cleanup", "--run-id", id, "--remove-data"])?;
                let value = cli(&candidate, &["inspect", "--run-id", id])?;
                if !value["observations"]
                    .as_object()
                    .expect("observations")
                    .values()
                    .all(|v| v["state"] == "absent")
                {
                    return Err(error("graph_test", "Cleanup left graph resources."));
                }
            }
        }
        // Missing data cannot become a fresh empty database, even with an ordinary-cleanup receipt.
        let root = directory(&candidate, &run)?;
        let removed: Receipt = state::read(&root.join("state.json"))?;
        let mut missing = removed.clone();
        missing.phase = "stopped-data-retained".into();
        state::write(&root.join("state.json"), &missing)?;
        let refusal = launch(&candidate, &fixture, &run, "restore");
        state::write(&root.join("state.json"), &removed)?;
        if !matches!(refusal, Err(e) if e.message == "graph_data_missing") {
            return Err(error("graph_test", "Restore recreated missing data."));
        }
        for id in [&failed, &run] {
            let active = directory(&candidate, id)?;
            let bytes = fs::read(active.join("state.json")).map_err(state::io)?;
            cli(&candidate, &["archive", "--run-id", id])?;
            if active.exists()
                || fs::read(archive::path(&candidate, id)?.join("state.json")).map_err(state::io)?
                    != bytes
            {
                return Err(error(
                    "graph_test",
                    "Archive did not preserve exact receipt bytes.",
                ));
            }
            let export_parent = candidate.state_root.join("exports/graphs");
            state::private_directory(&export_parent)?;
            let partial = export_parent.join(format!("{id}.pending"));
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&partial)
                    .map_err(state::io)?;
                file.write_all(b"partial export").map_err(state::io)?;
                file.sync_all().map_err(state::io)?;
            }
            if cli(&candidate, &["export", "--run-id", id]).is_ok() {
                return Err(error("graph_test", "Partial export was overwritten."));
            }
            let repaired = cli(&candidate, &["reconcile-export", "--run-id", id])?;
            if fs::read(
                Path::new(repaired["retained"].as_str().expect("retained path"))
                    .join("interrupted.pending"),
            )
            .map_err(state::io)?
                != b"partial export"
            {
                return Err(error(
                    "graph_test",
                    "Partial export bytes were not retained.",
                ));
            }
            let exported = cli(&candidate, &["export", "--run-id", id])?;
            let export_path = Path::new(exported["path"].as_str().expect("export path"));
            let payload = fs::read(export_path).map_err(state::io)?;
            use sha2::Digest;
            if exported["sha256"] != format!("{:x}", crate::Hex(sha2::Sha256::digest(&payload)))
                || exported["original_retained"] != true
            {
                return Err(error(
                    "graph_test",
                    "Export hash or retention proof differs.",
                ));
            }
            let mut bundle = tar::Archive::new(payload.as_slice());
            let mut count = 0;
            for entry in bundle.entries().map_err(state::io)? {
                let mut entry = entry.map_err(state::io)?;
                let source = archive::path(&candidate, id)?.join(entry.path().map_err(state::io)?);
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).map_err(state::io)?;
                if bytes != fs::read(source).map_err(state::io)? {
                    return Err(error(
                        "graph_test",
                        "Export changed retained evidence bytes.",
                    ));
                }
                count += 1;
            }
            if count == 0 || exported["files"] != count {
                return Err(error("graph_test", "Export file inventory differs."));
            }
            if !matches!(cli(&candidate, &["export", "--run-id", id]), Err(e) if e.message=="graph_export_exists")
                || fs::read(export_path).map_err(state::io)? != payload
            {
                return Err(error("graph_test", "Export overwrote existing evidence."));
            }
            // Simulate a process loss before consumed-ID publication; the directory already reserves the ID.
            let consumed = retention::consumed(&candidate, id)?;
            state::private_directory(&consumed)?;
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(consumed.join("state.pending"))
                    .map_err(state::io)?;
                file.write_all(b"partial consumed ID").map_err(state::io)?;
            }
            let pruned = cli(&candidate, &["prune", "--run-id", id])?;
            if pruned["consumed_id_retained"] != true
                || archive::path(&candidate, id)?.exists()
                || fs::read(export_path).map_err(state::io)? != payload
            {
                return Err(error(
                    "graph_test",
                    "Pruning lost export or consumed-ID reservation.",
                ));
            }
            cli(&candidate, &["prune", "--run-id", id])?;
            if !matches!(launch(&candidate, &fixture, id, "run"), Err(e) if e.message == "graph_replay_refused")
            {
                return Err(error("graph_test", "Archived attempt allowed replay."));
            }
        }
        Ok::<_, CandidateError>(())
    })();
    state::write(
        &evidence.join(format!("driver-{run}.json")),
        &json!({"passed":result.is_ok()&&cleanup.is_ok(),"run":run,"failed_run":failed,"cleanup_confirmed":cleanup.is_ok(),"bidirectional_workload_admission":result.is_ok(),"restore_and_archive":result.is_ok()&&cleanup.is_ok(),"archive_export":cleanup.is_ok(),"retention_recovery":cleanup.is_ok(),"abrupt_vm_loss":result.is_ok(),"receipts":result.as_ref().ok(),"failure":result.as_ref().err().map(|e|(&e.code,&e.message)),"scope":"Public graph driver, explicit restart identity/persistence, simulated missing create receipt, foreign-name refusal; not actual process-kill or real application qualification"}),
    )?;
    cleanup?;
    result.map(|_| ())
}

fn source_launch_is_blocked(candidate: &Candidate, image: &str) -> Result<(), CandidateError> {
    let source = super::super::source_job::SourceJob {
        namespace: token().repeat(2),
        revision: token().repeat(2),
        image: image.into(),
        argv: vec!["/usr/local/bin/bun".into(), "--version".into()],
        memory_bytes: 268435456,
    };
    let mut started = false;
    let outcome = super::super::source_job::run_source_job(
        candidate,
        &token().repeat(2),
        &source,
        1000,
        |event| {
            if matches!(event, super::super::source_job::SourceJobEvent::Started) {
                started = true;
            }
            Ok(false)
        },
    );
    if started
        || !matches!(outcome, Err(e) if e.code=="source_job_failed_cleaned" && e.message.contains("graph_capacity_reserved"))
    {
        return Err(error(
            "graph_test",
            "Graph reservation did not block source launch.",
        ));
    }
    Ok(())
}

fn source_reservation_blocks_graph(
    candidate: &Candidate,
    fixture: &Fixture,
    image: &str,
    run: &str,
    action: &str,
) -> Result<(), CandidateError> {
    let marker = token();
    let id = {
        let engine = Engine::connect(candidate)?;
        let created = engine.request(Method::POST, &format!("/v1.53/containers/create?name=hack-admission-{marker}"), Some(&json!({
            "Image":image,"Entrypoint":["/usr/local/bin/bun","--version"],
            "Labels":{"io.hack-local.job":marker.repeat(2),"io.hack-local.admission-fixture":marker},
            "HostConfig":{"NetworkMode":"none","ReadonlyRootfs":true,"Memory":268435456,"PidsLimit":64,"NanoCpus":500000000}
        })))?;
        created["Id"]
            .as_str()
            .filter(|v| hex(v, 64))
            .ok_or_else(|| error("graph_test", "Missing admission fixture ID."))?
            .to_owned()
    };
    let result = launch(candidate, fixture, run, action);
    let engine = Engine::connect_cleanup(candidate)?;
    let observed = engine.request(Method::GET, &format!("/v1.53/containers/{id}/json"), None)?;
    if observed["Config"]["Labels"]["io.hack-local.admission-fixture"] != marker
        || observed["State"]["Status"] != "created"
    {
        return Err(error(
            "graph_test",
            "Admission fixture identity or state changed.",
        ));
    }
    engine.request(
        Method::DELETE,
        &format!("/v1.53/containers/{id}?force=true&v=true"),
        None,
    )?;
    if !matches!(engine.request(Method::GET,&format!("/v1.53/containers/{id}/json"),None),Err(e) if e.code=="engine_not_found")
    {
        return Err(error(
            "graph_test",
            "Admission fixture cleanup unconfirmed.",
        ));
    }
    if !matches!(result,Err(e) if e.message=="source_capacity_reserved") {
        return Err(error(
            "graph_test",
            "Source reservation did not block graph allocation/restart.",
        ));
    }
    if action == "run" && directory(candidate, run)?.exists() {
        return Err(error(
            "graph_test",
            "Refused graph wrote an attempt directory.",
        ));
    }
    Ok(())
}

#[test]
#[ignore = "Helper for the owned graph process-loss test; never invoke without its parent"]
fn fault_child() -> Result<(), CandidateError> {
    let candidate = Candidate::discover(Path::new(
        &std::env::var("HACK_LOCAL_TEST_ROOT").expect("root"),
    ))?;
    let project = PathBuf::from(std::env::var("HACK_LOCAL_GRAPH_PROJECT").expect("fixture"));
    let run_id = std::env::var("HACK_LOCAL_GRAPH_RUN").expect("run");
    let options = || PlanOptions {
        branch: None,
        project: &project,
        compose_file: Path::new("compose.yaml"),
        profiles: &[],
    };
    let review = project::plan(&candidate, options())?;
    let execute = if std::env::var("HACK_LOCAL_GRAPH_ACTION").as_deref() == Ok("restore") {
        super::restore
    } else {
        super::run
    };
    execute(
        &candidate,
        RunOptions {
            live_source: false,
            shared_source: false,
            release_initializer_cache: std::collections::BTreeSet::new(),
            routing_enrolled: false,
            loopback_ports: false,
            project: options(),
            expected_plan: &review.plan_id,
            source_revision: None,
            non_secret_values: &BTreeMap::new(),
            readiness: &goals(),
            run_id: &run_id,
            timeout: Duration::from_secs(60),
        },
    )?;
    Err(error("graph_test", "Fault helper unexpectedly completed."))
}

#[test]
#[ignore = "Manual owned development VM, pinned Bun image and external watchdog required"]
fn owned_graph_process_loss_live() -> Result<(), CandidateError> {
    use std::process::{Child, Stdio};
    use std::time::Instant;
    struct ChildGuard(Option<Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let candidate = Candidate::discover(Path::new(
        &std::env::var("HACK_LOCAL_TEST_ROOT").expect("root"),
    ))?;
    let image = std::env::var("HACK_LOCAL_TEST_IMAGE").expect("image");
    let evidence = candidate.state_root.join("review/wu07");
    state::private_directory(&evidence)?;
    let suite = token();
    let mut controls = Vec::new();
    let result = (|| {
        for (action, point) in [
            ("run", "after-create"),
            ("run", "after-start"),
            ("restore", "restore-intent"),
            ("restore", "after-create"),
            ("restore", "after-start"),
        ] {
            let fixture = Fixture::new();
            let run = token();
            let root = directory(&candidate, &run)?;
            let mut document = compose(&image, &run, false);
            if action == "run" {
                document["services"]["init"]["entrypoint"] =
                    json!(["/usr/local/bin/bun", "-e", "await Bun.sleep(30000)"]);
            }
            state::write(&fixture.0.join("compose.yaml"), &document)?;
            state::write(
                &evidence.join(format!("driver-kill-{suite}.json")),
                &json!({"phase":"intent","point":point,"run":run,"completed_controls":controls}),
            )?;
            let mut prior_token = None;
            let outcome = (|| {
                if action == "restore" {
                    let initial = launch(&candidate, &fixture, &run, "run")?;
                    let engine = Engine::connect(&candidate)?;
                    let (output, _, _) = engine.logs(
                        initial["resources"]["container:init"]["id"]
                            .as_str()
                            .expect("init"),
                    )?;
                    prior_token = output.lines().last().map(str::to_owned);
                    drop(engine);
                    cli(&candidate, &["cleanup", "--run-id", &run])?;
                }
                let child = Command::new(std::env::current_exe().map_err(state::io)?)
                    .args([
                        "provider::graph::tests::fault_child",
                        "--ignored",
                        "--exact",
                    ])
                    .env("HACK_LOCAL_GRAPH_FAULT", point)
                    .env("HACK_LOCAL_GRAPH_ACTION", action)
                    .env("HACK_LOCAL_GRAPH_PROJECT", &fixture.0)
                    .env("HACK_LOCAL_GRAPH_RUN", &run)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(state::io)?;
                let mut child = ChildGuard(Some(child));
                let marker = root.join(format!("fault-{point}.json"));
                let deadline = Instant::now() + Duration::from_secs(20);
                while !marker.exists() {
                    if child
                        .0
                        .as_mut()
                        .expect("child")
                        .try_wait()
                        .map_err(state::io)?
                        .is_some()
                        || Instant::now() >= deadline
                    {
                        return Err(error(
                            "graph_test",
                            "Fault helper did not reach its owned marker.",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                let reached: Value = state::read(&marker)?;
                if reached["run"] != run || reached["point"] != point {
                    return Err(error("graph_test", "Fault marker identity differs."));
                }
                let pid = child.0.as_ref().expect("child").id();
                child.0.as_mut().expect("child").kill().map_err(state::io)?;
                let status = child.0.as_mut().expect("child").wait().map_err(state::io)?;
                child.0 = None;
                use std::os::unix::process::ExitStatusExt;
                if status.signal() != Some(libc::SIGKILL) {
                    return Err(error(
                        "graph_test",
                        "Owned helper was not killed at the intended boundary.",
                    ));
                }
                source_launch_is_blocked(&candidate, &image)?;
                let snapshot = cli(&candidate, &["inspect", "--run-id", &run])?;
                let init = &snapshot["receipt"]["resources"]["container:init"];
                if point == "restore-intent" {
                    if init["phase"] != "reserved"
                        || snapshot["observations"]["container:init"]["state"] != "absent"
                    {
                        return Err(error(
                            "graph_test",
                            "Restore intent allocated compute early.",
                        ));
                    }
                } else if point == "after-create" {
                    if !init["id"].is_null()
                        || init["phase"] != "create-intent"
                        || snapshot["observations"]["container:init"]["state"] != "created"
                    {
                        return Err(error(
                            "graph_test",
                            "Create kill did not leave the intended unacknowledged resource.",
                        ));
                    }
                } else if init["id"].is_null()
                    || init["phase"] != "start-intent"
                    || !(snapshot["observations"]["container:init"]["state"] == "running"
                        || (action == "restore"
                            && snapshot["observations"]["container:init"]["state"] == "exited"))
                {
                    return Err(error(
                        "graph_test",
                        "Start kill did not leave the intended unacknowledged running service.",
                    ));
                }
                if snapshot["observations"]["container:web"]["state"] != "absent"
                    || snapshot["observations"]["container:check"]["state"] != "absent"
                {
                    return Err(error(
                        "graph_test",
                        "Process loss launched dependent services.",
                    ));
                }
                if !matches!(launch(&candidate, &fixture, &run, "restart"), Err(e) if e.message=="graph_replay_refused")
                {
                    return Err(error("graph_test", "Process loss allowed restart replay."));
                }
                let another = token();
                if !matches!(launch(&candidate, &fixture, &another, "run"), Err(e) if e.message=="graph_capacity_reserved")
                    || directory(&candidate, &another)?.exists()
                {
                    return Err(error(
                        "graph_test",
                        "Uncertain reservation allowed another graph allocation.",
                    ));
                }
                if action == "restore" {
                    if !matches!(launch(&candidate, &fixture, &run, "restore"), Err(e) if e.message=="graph_restore_refused")
                    {
                        return Err(error("graph_test", "Interrupted restore replayed."));
                    }
                    let history: Receipt = super::restore_history::latest(&root)?;
                    if history.phase != "stopped-data-retained"
                        || snapshot["observations"]["volume:data"]["state"] != "present"
                    {
                        return Err(error(
                            "graph_test",
                            "Restore lost history or retained volume.",
                        ));
                    }
                    cli(&candidate, &["cleanup", "--run-id", &run])?;
                    let restored = launch(&candidate, &fixture, &run, "restore")?;
                    let engine = Engine::connect(&candidate)?;
                    let (output, _, _) = engine.logs(
                        restored["resources"]["container:init"]["id"]
                            .as_str()
                            .expect("init"),
                    )?;
                    if prior_token.as_ref().is_none_or(|v| v.len() != 36)
                        || output.lines().last() != prior_token.as_deref()
                    {
                        return Err(error(
                            "graph_test",
                            "Explicit post-crash restore lost the database token.",
                        ));
                    }
                }
                Ok(
                    json!({"action":action,"data_preserved":action=="restore","point":point,"helper_pid":pid,"signal":"SIGKILL","snapshot":snapshot,"replay_refused":true,"reservation_preserved":true,"source_launch_refused":true}),
                )
            })();
            let cleanup = (|| {
                if root.join("state.json").exists() {
                    if root.join("state.pending").exists() {
                        cli(&candidate, &["reconcile", "--run-id", &run])?;
                    }
                    cli(&candidate, &["cleanup", "--run-id", &run, "--remove-data"])?;
                    let snapshot = cli(&candidate, &["inspect", "--run-id", &run])?;
                    if !snapshot["observations"]
                        .as_object()
                        .expect("observations")
                        .values()
                        .all(|v| v["state"] == "absent")
                    {
                        return Err(error(
                            "graph_test",
                            "Process-loss cleanup left an owned resource.",
                        ));
                    }
                }
                Ok::<_, CandidateError>(())
            })();
            controls.push(json!({"action":action,"point":point,"passed":outcome.is_ok() && cleanup.is_ok(),"cleanup_confirmed":cleanup.is_ok(),"evidence":outcome.as_ref().ok(),"failure":outcome.as_ref().err().map(|e|(&e.code,&e.message))}));
            cleanup?;
            outcome?;
        }
        Ok::<_, CandidateError>(())
    })();
    state::write(
        &evidence.join(format!("driver-kill-{suite}.json")),
        &json!({"passed":result.is_ok(),"cleanup_confirmed":controls.iter().all(|v|v["cleanup_confirmed"]==true),"controls":controls,"scope":"Actual owned child SIGKILL after create and start replies but before journal acknowledgement; inspection, no replay, reservation and cleanup via public CLI"}),
    )?;
    result
}

/// Hack's exact one-shot marker reaches the driver as a completion role: it is
/// admitted only with completion readiness and adds no authored container label.
#[test]
fn driver_admits_one_shot_marker_only_with_completion_readiness() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let mut document = compose(&image, "marker", false);
    document["services"]["init"]["labels"] = json!({"hack.service.one-shot": "true"});
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    assert!(review.plan.services["init"].one_shot);
    let prepare = |ready: Condition| {
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let mut goals = goals();
        goals.insert("init".into(), ready);
        config::prepare(inputs, &goals, &"a".repeat(32), &"b".repeat(32), None)
    };
    assert_eq!(
        prepare(Condition::Started).err().unwrap().code,
        "graph_one_shot_readiness"
    );
    let prepared = prepare(Condition::Completed).unwrap();
    let labels = prepared.configs["init"]["Labels"].as_object().unwrap();
    assert!(!labels.contains_key("hack.service.one-shot"));
    assert!(labels.keys().all(|key| key.starts_with("io.hack-local.")));
    // Another `hack.service.*` key is not the marker and stays outside the driver.
    document["services"]["init"]["labels"] =
        json!({"hack.service.one-shot": "true", "hack.service.other": "true"});
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    assert!(!review.plan.enrollment_compatible);
    assert!(!candidate.state_root.exists());
}

#[test]
fn driver_refuses_managed_inputs_even_when_public_environment_is_empty() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let mut document = compose(&image, "marker", false);
    document["services"]["web"]["environment"] = json!(["TOKEN"]);
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let managed = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-only".into())]),
    )]);
    let inputs = project::inputs::compile_scoped(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
        &managed,
    )
    .unwrap();
    assert!(inputs.executable.services["web"].environment.is_empty());
    let failure = config::prepare(
        inputs.executable,
        &goals(),
        &"a".repeat(32),
        &"b".repeat(32),
        None,
    )
    .err()
    .unwrap();
    assert_eq!(failure.code, "graph_subset");
    assert!(!candidate.state_root.exists());
}

#[test]
#[cfg(feature = "native-http-probe")]
#[ignore = "Owned development VM, pinned Bun image and external watchdog required"]
fn native_http_graph_readiness_restart_restore_and_supervisor_loss() -> Result<(), CandidateError> {
    let candidate =
        Candidate::discover(Path::new(&std::env::var("HACK_LOCAL_TEST_ROOT").unwrap()))?;
    let image = std::env::var("HACK_LOCAL_TEST_IMAGE").unwrap();
    let fixture = Fixture::new();
    let run = token();
    let failed = token();
    let marker = token();
    let mut document = compose(&image, &marker, false);
    document["services"]["web"]["user"] = json!("1001:1001");
    document["services"]["web"]["healthcheck"] = json!({"x-hack-http":{"port":3000,"path":"/","interval_ms":100,"timeout_ms":50,"retries":3,"start_period_ms":0}});
    fs::write(
        fixture.0.join("compose.yaml"),
        serde_json::to_vec(&document).unwrap(),
    )
    .map_err(state::io)?;
    let review = project::plan(&candidate, fixture.options())?;
    let goals = goals();
    let public = BTreeMap::new();
    let options = |run_id| RunOptions {
        live_source: false,
        shared_source: false,
        release_initializer_cache: std::collections::BTreeSet::new(),
        routing_enrolled: false,
        loopback_ports: false,
        project: fixture.options(),
        expected_plan: &review.plan_id,
        source_revision: None,
        non_secret_values: &public,
        readiness: &goals,
        run_id,
        timeout: Duration::from_secs(30),
    };
    let result = (|| {
        let ready = super::run(&candidate, options(&run))?;
        assert_eq!(ready.phase, "ready-observed");
        let first = ready.probes["web"].clone();
        let engine = Engine::connect(&candidate)?;
        let id = ready.resources["container:web"].id.as_ref().unwrap();
        let inspected =
            inspect_resource(&engine, &ready, &ready.resources["container:web"])?.unwrap();
        assert_eq!(inspected["Config"]["Healthcheck"]["Test"], json!(["NONE"]));
        assert_eq!(
            probes::observe(&engine, &ready, "web", &inspected)?,
            Observation::Running {
                health: Health::Healthy
            }
        );
        let v = engine.request(
            Method::GET,
            &format!("/v1.53/exec/{}/json", first.exec_id.as_ref().unwrap()),
            None,
        )?;
        let pid = v["Pid"]
            .as_u64()
            .filter(|p| *p > 1 && *p < i32::MAX as u64)
            .unwrap()
            .to_string();
        engine.guest().execute_cleanup(
            r#"
test "$(readlink /proc/$1/exe)" = /run/hack-http-probe
grep -F "$2" /proc/$1/cgroup >/dev/null
kill -KILL "$1"
"#,
            &[&pid, id],
        )?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if probes::observe(&engine, &ready, "web", &inspected)?
                == (Observation::Running {
                    health: Health::Unhealthy,
                })
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        engine.request(
            Method::POST,
            &format!("/v1.53/containers/{id}/stop?t=1"),
            None,
        )?;
        drop(engine);
        let restarted = restart(&candidate, options(&run))?;
        assert_eq!(
            restarted.resources["container:web"].id,
            ready.resources["container:web"].id
        );
        assert_ne!(restarted.probes["web"].generation, first.generation);
        assert_ne!(restarted.probes["web"].exec_id, first.exec_id);
        // A boot loses tmpfs probe storage. Reproduce its absence with owned cleanup,
        // keeping the stopped container and persistent graph resources unchanged.
        let engine = Engine::connect(&candidate)?;
        engine.request(
            Method::POST,
            &format!("/v1.53/containers/{id}/stop?t=1"),
            None,
        )?;
        probes::cleanup(&engine, &mut restarted.clone())?;
        drop(engine);
        let rebuilt = restart(&candidate, options(&run))?;
        assert_eq!(
            rebuilt.resources["container:web"].id,
            restarted.resources["container:web"].id
        );
        assert_eq!(
            rebuilt.probes["web"].allocation,
            restarted.probes["web"].allocation
        );
        assert_ne!(
            rebuilt.probes["web"].generation,
            restarted.probes["web"].generation
        );
        let stopped = cleanup(&candidate, &run, false)?;
        assert_eq!(stopped.probes["web"].phase, "retired");
        let restored = restore(&candidate, options(&run))?;
        assert_ne!(restored.probes["web"].allocation, first.allocation);
        assert_ne!(
            restored.resources["container:web"].id,
            ready.resources["container:web"].id
        );
        let snapshot = inspect(&candidate, &run)?;
        assert_eq!(snapshot.observations["container:web"]["health"], "healthy");
        Ok(())
    })();
    let cleaned = cleanup(&candidate, &run, true);
    result?;
    cleaned?;
    cleanup(&candidate, &run, true)?;
    document["services"]["init"]["entrypoint"] =
        json!(["/usr/local/bin/bun", "-e", "process.exit(23)"]);
    fs::write(
        fixture.0.join("compose.yaml"),
        serde_json::to_vec(&document).unwrap(),
    )
    .map_err(state::io)?;
    let review = project::plan(&candidate, fixture.options())?;
    let failed_result = super::run(
        &candidate,
        RunOptions {
            live_source: false,
            shared_source: false,
            release_initializer_cache: std::collections::BTreeSet::new(),
            routing_enrolled: false,
            loopback_ports: false,
            project: fixture.options(),
            expected_plan: &review.plan_id,
            source_revision: None,
            non_secret_values: &public,
            readiness: &goals,
            run_id: &failed,
            timeout: Duration::from_secs(30),
        },
    );
    assert!(failed_result.is_err());
    let retained = inspect(&candidate, &failed)?;
    assert!(retained.receipt.probes["web"].exec_id.is_none());
    assert!(retained.receipt.resources["container:web"].id.is_none());
    cleanup(&candidate, &failed, true)?;
    Ok(())
}

#[test]
#[cfg(feature = "native-http-probe")]
#[ignore = "Owned VM, native probe build and external watchdog required"]
fn native_http_driver_loss_retains_intents_and_cleans_owned_allocations()
-> Result<(), CandidateError> {
    use std::process::{Child, Stdio};
    struct OwnedChild(Option<Child>);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let candidate =
        Candidate::discover(Path::new(&std::env::var("HACK_LOCAL_TEST_ROOT").unwrap()))?;
    let image = std::env::var("HACK_LOCAL_TEST_IMAGE").unwrap();
    for point in [
        "probe-after-allocation",
        "probe-after-exec-create",
        "probe-after-exec-start",
    ] {
        let fixture = Fixture::new();
        let run = token();
        let mut document = compose(&image, &run, false);
        document["services"]["web"]["healthcheck"] = json!({"x-hack-http":{"port":3000,"path":"/","interval_ms":100,"timeout_ms":50,"retries":3,"start_period_ms":0}});
        state::write(&fixture.0.join("compose.yaml"), &document)?;
        let child = Command::new(std::env::current_exe().map_err(state::io)?)
            .args([
                "--ignored",
                "--exact",
                "provider::graph::tests::fault_child",
            ])
            .env("HACK_LOCAL_GRAPH_FAULT", point)
            .env("HACK_LOCAL_GRAPH_PROJECT", &fixture.0)
            .env("HACK_LOCAL_GRAPH_RUN", &run)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(state::io)?;
        let mut child = OwnedChild(Some(child));
        let marker = directory(&candidate, &run)?.join(format!("fault-{point}.json"));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !marker.exists() {
            assert!(
                child
                    .0
                    .as_mut()
                    .unwrap()
                    .try_wait()
                    .map_err(state::io)?
                    .is_none(),
                "fault child exited early"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "fault boundary was not reached"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        child.0.as_mut().unwrap().kill().map_err(state::io)?;
        child.0.as_mut().unwrap().wait().map_err(state::io)?;
        child.0 = None;
        let retained = inspect(&candidate, &run)?;
        let p = &retained.receipt.probes["web"];
        assert_eq!(
            p.phase,
            match point {
                "probe-after-allocation" => "allocation-intent",
                "probe-after-exec-create" => "exec-intent",
                _ => "starting",
            }
        );
        assert_eq!(p.exec_id.is_some(), point == "probe-after-exec-start");
        assert!(retained.receipt.resources["container:check"].id.is_none());
        assert!(launch(&candidate, &fixture, &run, "run").is_err());
        let cleaned = cleanup(&candidate, &run, true)?;
        assert_eq!(cleaned.probes["web"].phase, "retired");
        cleanup(&candidate, &run, true)?;
    }
    Ok(())
}

#[test]
#[cfg(feature = "native-http-probe")]
fn native_http_rejects_reserved_mounts_and_completed_readiness_before_allocation() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let mut document = compose(&format!("sha256:{}", "a".repeat(64)), "fixture", false);
    document["services"]["web"]["healthcheck"] = json!({"x-hack-http":{"port":3000,"path":"/","interval_ms":1000,"timeout_ms":500,"retries":3,"start_period_ms":0}});
    for target in [
        "/run",
        "/run/hack-http-probe",
        "/run/hack-http-probe-state/nested",
    ] {
        document["services"]["web"]["volumes"] = json!([format!("data:{target}")]);
        fs::write(
            fixture.0.join("compose.yaml"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();

        assert!(
            review
                .plan
                .diagnostics
                .iter()
                .any(|d| d.code == "reserved_mount_target")
        );
        assert!(
            project::inputs::compile(
                &candidate,
                fixture.options(),
                &review.plan_id,
                &BTreeMap::new()
            )
            .is_err()
        );
    }
    document["services"]["web"]["volumes"] = json!(["data:/data"]);
    fs::write(
        fixture.0.join("compose.yaml"),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    let mut goals = goals();
    goals.insert("web".into(), Condition::Completed);
    assert_eq!(
        config::prepare(inputs, &goals, &token(), &token(), None)
            .err()
            .unwrap()
            .code,
        "native_http_readiness"
    );
    assert!(!candidate.state_root.join("run/graphs").exists());
}

#[test]
#[cfg(all(feature = "native-http-probe", feature = "environment-launcher"))]
#[ignore = "Owned VM, managed launcher, native probe and external watchdog required"]
fn native_http_preserves_scoped_nonroot_delivery_and_fresh_restore() -> Result<(), CandidateError> {
    let candidate =
        Candidate::discover(Path::new(&std::env::var("HACK_LOCAL_TEST_ROOT").unwrap()))?;
    let image = std::env::var("HACK_LOCAL_TEST_IMAGE").unwrap();
    let fixture = Fixture::new();
    let run = token();
    let mut document = compose(&image, &run, false);
    let init = document["services"]["init"]["entrypoint"][2]
        .as_str()
        .unwrap()
        .to_owned();
    document["services"]["init"]["entrypoint"][2] = json!(format!(
        "const f=Bun.file('/data/native-starts');await Bun.write('/data/native-starts',String((await f.exists()?Number(await f.text()):0)+1));{init}"
    ));
    let web = document["services"]["web"]["entrypoint"][2]
        .as_str()
        .unwrap()
        .to_owned();
    document["services"]["web"]["entrypoint"][2] = json!(format!(
        "if(process.getuid()!==1001||!process.env.TOKEN?.startsWith('synthetic-native-')||((await Bun.file('/data/native-starts').text())==='2')!==process.env.TOKEN.endsWith('-fresh'))process.exit(77);{web}"
    ));
    document["services"]["web"]["user"] = json!("1001:1001");
    document["services"]["web"]["environment"] = json!({"TOKEN":null});
    document["services"]["web"]["healthcheck"] = json!({"x-hack-http":{"port":3000,"path":"/","interval_ms":100,"timeout_ms":50,"retries":10,"start_period_ms":500}});
    state::write(&fixture.0.join("compose.yaml"), &document)?;
    let review = project::plan(&candidate, fixture.options())?;
    let goals = goals();
    let public = BTreeMap::new();
    let options = || RunOptions {
        live_source: false,
        shared_source: false,
        release_initializer_cache: std::collections::BTreeSet::new(),
        routing_enrolled: false,
        loopback_ports: false,
        project: fixture.options(),
        expected_plan: &review.plan_id,
        source_revision: None,
        non_secret_values: &public,
        readiness: &goals,
        run_id: &run,
        timeout: Duration::from_secs(30),
    };
    let values = |suffix: &str| {
        BTreeMap::from([(
            "web".into(),
            BTreeMap::from([("TOKEN".into(), format!("synthetic-native-{suffix}"))]),
        )])
    };
    let result = (|| {
        let initial = run_with_environment(
            &candidate,
            options(),
            &values("initial"),
            Duration::from_secs(120),
        )?;
        assert!(initial.environment_attached);
        cleanup(&candidate, &run, false)?;
        let restored = restore_with_environment(
            &candidate,
            options(),
            &values("restored-fresh"),
            Duration::from_secs(120),
        )?;
        assert_ne!(
            restored.probes["web"].generation,
            initial.probes["web"].generation
        );
        let engine = Engine::connect(&candidate)?;
        let value =
            inspect_resource(&engine, &restored, &restored.resources["container:web"])?.unwrap();
        assert!(
            !value["Config"]["Env"]
                .to_string()
                .contains("synthetic-native")
        );
        assert_eq!(
            probes::observe(&engine, &restored, "web", &value)?,
            Observation::Running {
                health: Health::Healthy
            }
        );
        Ok(())
    })();
    let cleaned = cleanup(&candidate, &run, true);
    result?;
    cleaned?;
    Ok(())
}

#[test]
fn public_environment_composes_with_private_delivery_without_metadata_leakage() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let document = json!({"services":{"web":{
        "image":format!("sha256:{}", "a".repeat(64)), "read_only":true,
        "network_mode":"none", "user":"1001:1002", "init":true,
        "entrypoint":["/bin/app","--literal"], "command":["space argument"],
        "environment":{"PUBLIC":"literal=with space","REGION":"${REGION}","TOKEN":null}
    }}});
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let public = BTreeMap::from([("REGION".into(), "us-east-1".into())]);
    let managed = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([(
            "TOKEN".into(),
            "synthetic-private-environment-canary".into(),
        )]),
    )]);
    let scoped = project::inputs::compile_scoped(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &public,
        &managed,
    )
    .unwrap();
    assert_eq!(scoped.managed_environment, managed);
    let mut prepared = config::prepare_delivery(
        scoped.executable,
        &BTreeMap::from([("web".into(), Condition::Started)]),
        &token(),
        &token(),
        None,
        config::DeliveryOptions {
            environment: true,
            ..Default::default()
        },
    )
    .unwrap();
    let config = prepared.configs.get_mut("web").unwrap();
    let expected = json!(["PUBLIC=literal=with space", "REGION=us-east-1"]);
    assert_eq!(config["Env"], expected);
    launcher::attach(config, "/run/slot/values.json", "/storage/launcher").unwrap();
    assert_eq!(config["Env"], expected);
    assert_eq!(config["User"], "1001:1002");
    assert_eq!(config["HostConfig"]["Init"], true);
    assert_eq!(
        config["Entrypoint"],
        json!([
            "/run/hack-environment-launcher",
            "/run/hack-environment.json",
            "/run/hack-environment.expires",
            "/bin/app",
            "--literal",
            "space argument"
        ])
    );
    assert!(
        !serde_json::to_string(config)
            .unwrap()
            .contains("synthetic-private-environment-canary")
    );
    assert!(
        project::inputs::compile_scoped(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
            &managed
        )
        .is_err()
    );
    let mut collision = managed;
    collision
        .get_mut("web")
        .unwrap()
        .insert("PUBLIC".into(), "replacement".into());
    assert!(
        project::inputs::compile_scoped(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &public,
            &collision
        )
        .is_err()
    );
    assert!(!candidate.state_root.exists());
}

#[test]
fn private_file_members_need_active_services_and_bind_beside_compiled_mounts() {
    use crate::provider::environment::ManagedFile;
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let document = json!({"services":{
        "web":{"image":format!("sha256:{}", "a".repeat(64)),"read_only":true,"network_mode":"none",
            "user":"1001:1002","entrypoint":["/bin/app"],"environment":{"TOKEN":null,
            "CREDENTIAL_FILE":"/config/credential.json"}},
        "proxy":{"image":format!("sha256:{}", "b".repeat(64)),"read_only":true,"network_mode":"none",
            "user":"65532","environment":{"CREDENTIAL_FILE":"/config/credential.json"}},
        "idle":{"image":format!("sha256:{}", "c".repeat(64)),"network_mode":"none","profiles":["later"]}
    }});
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let managed = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-private-canary".into())]),
    )]);
    let scoped = project::inputs::compile_scoped(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
        &managed,
    )
    .unwrap();
    let member = || {
        ManagedFile::new(
            "credential.json",
            "/config/credential.json",
            zeroize::Zeroizing::new(b"synthetic-file-canary".to_vec()),
        )
        .unwrap()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let files = ManagedFiles::from([
        ("web".into(), vec![member()]),
        ("proxy".into(), vec![member()]),
    ]);
    let environments = pending_environments(&scoped, &files, deadline).unwrap();
    assert_eq!(
        environments.keys().collect::<Vec<_>>(),
        vec!["proxy", "web"]
    );
    assert!(environments["web"].wraps_process());
    assert!(!environments["proxy"].wraps_process());
    let (wrapped, owners) = private_services(&environments);
    assert_eq!(wrapped, BTreeSet::from(["web".to_owned()]));
    assert_eq!(owners, BTreeSet::from(["proxy".to_owned()]));
    for absent in ["idle", "unknown"] {
        let error = pending_environments(
            &scoped,
            &ManagedFiles::from([(absent.into(), vec![member()])]),
            deadline,
        )
        .err()
        .unwrap();
        assert_eq!(error.code, "execution_environment_owner");
    }
    let mut prepared = config::prepare_delivery(
        scoped.executable,
        &BTreeMap::from([
            ("web".into(), Condition::Started),
            ("proxy".into(), Condition::Started),
        ]),
        &token(),
        &token(),
        None,
        config::DeliveryOptions {
            environment: true,
            ..Default::default()
        },
    )
    .unwrap();
    // Files-only services need only a numeric owner, not launcher admission.
    validate_private_delivery(&prepared.configs, &environments).unwrap();
    let proxy = prepared.configs.get_mut("proxy").unwrap();
    let process = (proxy["Entrypoint"].clone(), proxy["Cmd"].clone());
    launcher::attach_files(
        proxy,
        &[(
            "/run/slot/files/credential.json".into(),
            "/config/credential.json".into(),
        )],
    )
    .unwrap();
    assert_eq!((proxy["Entrypoint"].clone(), proxy["Cmd"].clone()), process);
    assert!(
        proxy["Env"]
            .as_array()
            .unwrap()
            .contains(&json!("CREDENTIAL_FILE=/config/credential.json"))
    );
    assert!(
        !serde_json::to_string(&prepared.configs)
            .unwrap()
            .contains("synthetic")
    );
    // A compiled mount at or around a declared target refuses before any effect.
    let web = prepared.configs.get_mut("web").unwrap();
    web["HostConfig"]["Mounts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"Type":"volume","Target":"/config"}));
    assert_eq!(
        validate_private_delivery(&prepared.configs, &environments)
            .err()
            .unwrap()
            .code,
        "environment_file_mount"
    );
    assert!(!candidate.state_root.exists());
}

#[test]
fn dependency_cache_graphs_share_only_verified_binding_and_pin_restore_targets() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    fs::write(fixture.0.join("bun.lock"), "lock-one").unwrap();
    fs::write(fixture.0.join("package.json"), "{}").unwrap();
    let document = json!({"services":{"deps":{
        "image":format!("sha256:{}", "a".repeat(64)),"read_only":true,"network_mode":"none",
        "entrypoint":["/bin/true"],"command":[],"volumes":[".:/app:ro","deps:/app/node_modules"],
        "labels":{"hack.dependencies.cache-volume":"deps","hack.dependencies.lockfiles":"bun.lock","hack.dependencies.bootstrap":"true"}
    }},"volumes":{"deps":{}}});
    fs::write(fixture.0.join("compose.yaml"), document.to_string()).unwrap();
    let prepare = |run: &str, ready: Condition| {
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let snapshot = project::snapshot::capture(
            &fixture.0,
            &std::collections::BTreeSet::new(),
            &review.plan.source_selection.metadata_sha256,
        )
        .unwrap();
        let manifest = snapshot.receipt().clone();
        let source = source::Inputs {
            current_manifest: None,
            binding: SourceBinding {
                shared: None,
                cache_scope: None,
                shared_contract: None,
                live: None,
                revision: manifest.revision.clone(),
                archive_sha256: "b".repeat(64),
                selection_sha256: manifest.selection_sha256.clone(),
            },
            manifest,
            paths: BTreeMap::from([(".".into(), "/storage/reviewed-source/tree".into())]),
        };
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        config::prepare(
            inputs,
            &BTreeMap::from([("deps".into(), ready)]),
            run,
            &"b".repeat(32),
            Some(&source),
        )
    };
    assert_eq!(
        prepare(&"a".repeat(32), Condition::Started)
            .err()
            .unwrap()
            .code,
        "graph_cache_readiness"
    );
    let first = prepare(&"a".repeat(32), Condition::Completed).unwrap();
    let second = prepare(&"c".repeat(32), Condition::Completed).unwrap();
    assert_eq!(
        first.cache_initializers,
        BTreeMap::from([("deps".into(), "deps".into())])
    );
    let cache = &first.resources["volume:deps"];
    assert!(cache.cache.is_some());
    assert_eq!(cache.name, second.resources["volume:deps"].name);
    assert_ne!(
        first.resources["container:deps"].name,
        second.resources["container:deps"].name
    );
    assert_eq!(
        first.configs["deps"]["HostConfig"]["Mounts"][1]["Source"],
        cache.name
    );
    assert!(same_resource_bindings(&first.resources, &first.resources));
    let mut retained = first.resources.clone();
    retained.get_mut("volume:deps").unwrap().phase = "created".into();
    assert!(same_resource_bindings(&first.resources, &retained));
    fs::write(fixture.0.join("bun.lock"), "lock-two").unwrap();
    let changed = prepare(&"a".repeat(32), Condition::Completed).unwrap();
    assert_ne!(cache.name, changed.resources["volume:deps"].name);
    assert!(!same_resource_bindings(&changed.resources, &retained));
    assert!(!candidate.state_root.exists());
}

#[test]
fn outbound_network_is_pinned_and_requires_explicit_pool_capability() {
    let resource = Resource {
        loopback_ports: Vec::new(),
        routing: None,
        networks: None,
        outbound: true,
        cache: None,
        cache_provenance: None,
        disposable_caches: Vec::new(),
        restart_policy: None,
        kind: Kind::Network,
        key: "default".into(),
        name: "owned-network".into(),
        id: None,
        cleanup_observed_create: false,
        image: None,
        phase: "reserved".into(),
        amd64_emulation: None,
    };
    let resources = BTreeMap::from([("network:default".into(), resource)]);
    assert!(check_network_request(&super::super::NetworkIntent::Isolated, &resources).is_err());
    assert!(check_network_request(&super::super::NetworkIntent::HostGateway, &resources).is_err());
    let approved = super::super::NetworkIntent::ApprovedHosts {
        hosts: vec!["registry.example.com".into()],
        cidrs: vec!["1.1.1.1/32".into()],
    };
    check_network_request(&approved, &resources).unwrap();
    check_network_request(&super::super::NetworkIntent::Internet, &resources).unwrap();
    let mut internal = resources.clone();
    internal.get_mut("network:default").unwrap().outbound = false;
    check_network_request(&super::super::NetworkIntent::Isolated, &internal).unwrap();
    assert!(!same_resource_bindings(&resources, &internal));
    let encoded = serde_json::to_value(&internal["network:default"]).unwrap();
    assert!(encoded.get("outbound").is_none());
    assert!(
        !serde_json::from_value::<Resource>(encoded)
            .unwrap()
            .outbound
    );
}

#[test]
fn admitted_receipts_carry_only_declared_disposable_cache_directories() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let document = json!({"services":{"web":{"image":format!("sha256:{}","a".repeat(64)),"read_only":true,"network_mode":"none","volumes":[
        {"type":"volume","source":"www_next","target":"/app/.next"},
        {"type":"volume","source":"redis","target":"/data"}
    ]}},"volumes":{"www_next":{"x-hack-disposable-cache":["dev/cache/turbopack"]},"redis":{}}});
    fs::write(fixture.0.join("compose.yaml"), document.to_string()).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    let prepared = config::prepare(
        inputs,
        &BTreeMap::from([("web".into(), Condition::Started)]),
        &"a".repeat(32),
        &"b".repeat(32),
        None,
    )
    .unwrap();
    assert_eq!(
        prepared.resources["volume:www_next"].disposable_caches,
        ["dev/cache/turbopack"]
    );
    assert!(
        prepared.resources["volume:redis"]
            .disposable_caches
            .is_empty()
    );
    let encoded = serde_json::to_value(&prepared.resources["volume:redis"]).unwrap();
    assert!(encoded.get("disposable_caches").is_none());
    let decoded: Resource = serde_json::from_value(
        serde_json::to_value(&prepared.resources["volume:www_next"]).unwrap(),
    )
    .unwrap();
    assert_eq!(decoded.disposable_caches, ["dev/cache/turbopack"]);
}

#[test]
fn two_subpath_mounts_keep_one_volume_and_exact_docker_selection() {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    let document = json!({"services":{"web":{"image":format!("sha256:{}","a".repeat(64)),"read_only":true,"network_mode":"none","volumes":[
        {"type":"volume","source":"cache","target":"/one","volume":{"subpath":"workspaces/one"}},
        {"type":"volume","source":"cache","target":"/two","volume":{"subpath":"workspaces/two"}}
    ]}},"volumes":{"cache":{}}});
    fs::write(fixture.0.join("compose.yaml"), document.to_string()).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    let prepared = config::prepare(
        inputs,
        &BTreeMap::from([("web".into(), Condition::Started)]),
        &"a".repeat(32),
        &"b".repeat(32),
        None,
    )
    .unwrap();
    assert_eq!(
        prepared
            .resources
            .values()
            .filter(|r| r.kind == Kind::Volume)
            .count(),
        1
    );
    let mounts = &prepared.configs["web"]["HostConfig"]["Mounts"];
    assert_eq!(mounts[0]["Source"], mounts[1]["Source"]);
    assert_eq!(
        mounts[0]["VolumeOptions"],
        json!({"Subpath":"workspaces/one","NoCopy":true})
    );
    assert_eq!(
        mounts[1]["VolumeOptions"],
        json!({"Subpath":"workspaces/two","NoCopy":true})
    );
    let mut changed = prepared.configs["web"]["HostConfig"].clone();
    changed["Mounts"][0]["VolumeOptions"]["Subpath"] = json!("workspaces/two");
    assert!(!contains_request(
        &prepared.configs["web"]["HostConfig"],
        &changed
    ));
}

#[test]
fn endpoint_selects_service_primary_not_unrelated_first_graph_network() {
    let mut receipt: Receipt = serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"ready-observed","readiness":{},"resources":{}})).unwrap();
    let mut networks = BTreeMap::new();
    for (key, name, id) in [
        ("aaa", "owned-unrelated", "1".repeat(64)),
        ("zzz", "owned-primary", "2".repeat(64)),
    ] {
        receipt.resources.insert(
            format!("network:{key}"),
            Resource {
                loopback_ports: Vec::new(),
                routing: None,
                networks: None,
                outbound: false,
                cache: None,
                cache_provenance: None,
                disposable_caches: Vec::new(),
                restart_policy: None,
                kind: Kind::Network,
                key: key.into(),
                name: name.into(),
                id: Some(id.clone()),
                cleanup_observed_create: false,
                image: None,
                phase: "created".into(),
                amd64_emulation: None,
            },
        );
        networks.insert(format!("network:{key}"), Some(json!({"Id":id,"Name":name,"Containers":{"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee":{"EndpointID":"f".repeat(64),"IPv4Address":"172.20.0.2/16"}}})));
    }
    let container = json!({"Id":"e".repeat(64),"HostConfig":{"NetworkMode":"owned-primary"},"State":{"Running":true,"StartedAt":"2026-09-18T12:00:00Z"},"NetworkSettings":{"Networks":{"owned-primary":{"NetworkID":"2".repeat(64),"EndpointID":"f".repeat(64),"IPAddress":"172.20.0.2"}}}});
    let selected = endpoint_network(&receipt, &container, &networks)
        .unwrap()
        .unwrap();
    let endpoint = endpoints::resolve(
        &container,
        selected,
        6980,
        &endpoints::EndpointScope {
            receipt: &receipt,
            boot: "owned-boot",
            service: "search",
        },
    )
    .unwrap();
    assert_eq!(endpoint.network_id, "2".repeat(64));
    assert_eq!(endpoint.address.to_string(), "172.20.0.2");
    // The previous graph-wide first selection cannot resolve this service.
    assert!(
        endpoints::resolve(
            &container,
            networks.first_key_value().unwrap().1.as_ref().unwrap(),
            6980,
            &endpoints::EndpointScope {
                receipt: &receipt,
                boot: "owned-boot",
                service: "search"
            }
        )
        .is_err()
    );
    for field in [
        "missing-network",
        "missing-attachment",
        "changed-id",
        "unknown-mode",
    ] {
        let mut observed = container.clone();
        let mut snapshots = networks.clone();
        match field {
            "missing-network" => {
                snapshots.insert("network:zzz".into(), None);
            }
            "missing-attachment" => observed["NetworkSettings"]["Networks"] = json!({}),
            "changed-id" => {
                observed["NetworkSettings"]["Networks"]["owned-primary"]["NetworkID"] =
                    json!("3".repeat(64))
            }
            _ => observed["HostConfig"]["NetworkMode"] = json!("foreign"),
        }
        assert_eq!(
            endpoint_network(&receipt, &observed, &snapshots)
                .unwrap_err()
                .code,
            "graph_endpoint_identity",
            "{field}"
        );
    }
    let mut isolated = container;
    isolated["HostConfig"]["NetworkMode"] = json!("none");
    assert!(
        endpoint_network(&receipt, &isolated, &networks)
            .unwrap()
            .is_none()
    );
}

#[test]
fn reviewed_network_aliases_and_compose_container_names_reach_endpoints() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let document = json!({
        "name": "app--b",
        "services": {
            "queue": {"image": image, "read_only": true, "command": ["true"],
                "networks": {"back": {"aliases": ["queue.internal"]}, "front": null}},
            "web": {"image": image, "read_only": true,
                "command": ["echo", "${COMPOSE_PROJECT_NAME}-queue-1"], "networks": ["back"]}
        },
        "networks": {"back": {"internal": true}, "front": {"internal": true}}
    });
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    assert!(review.plan.enrollment_compatible);
    let inputs = project::inputs::compile(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        inputs.services["web"].command.as_deref(),
        Some(&["echo".to_owned(), "app--b-queue-1".to_owned()][..])
    );
    let prepared = config::prepare(
        inputs,
        &BTreeMap::from([
            ("queue".into(), Condition::Completed),
            ("web".into(), Condition::Completed),
        ]),
        &"a".repeat(32),
        &"b".repeat(32),
        None,
    )
    .unwrap();
    let physical = |key: &str| prepared.resources[&format!("network:{key}")].name.clone();
    let endpoints = &prepared.configs["queue"]["NetworkingConfig"]["EndpointsConfig"];
    assert_eq!(
        endpoints[physical("back")]["Aliases"],
        json!(["queue", "app--b-queue-1", "queue.internal"])
    );
    assert_eq!(
        endpoints[physical("front")]["Aliases"],
        json!(["queue", "app--b-queue-1"])
    );
    assert_eq!(
        prepared.configs["web"]["NetworkingConfig"]["EndpointsConfig"][physical("back")]["Aliases"],
        json!(["web", "app--b-web-1"])
    );
}

#[test]
fn declared_networks_survive_compile_and_bind_restore_identity() {
    for count in [2, MAX_NETWORKS] {
        let fixture = Fixture::new();
        let candidate_root = Fixture::new();
        let candidate = Candidate::discover(&candidate_root.0).unwrap();
        let names: Vec<String> = (0..count).rev().map(|i| format!("net{i}")).collect();
        let declarations: serde_json::Map<String, Value> = names
            .iter()
            .map(|name| (name.clone(), json!({"internal":true})))
            .collect();
        let document = json!({"services":{"web":{"image":format!("sha256:{}","a".repeat(64)),"read_only":true,"command":["true"],"networks":names}},"networks":declarations});
        state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        let prepared = config::prepare(
            inputs,
            &BTreeMap::from([("web".into(), Condition::Completed)]),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
        )
        .unwrap();
        assert_eq!(
            prepared.resources["container:web"].networks.as_ref(),
            Some(&names)
        );
        let endpoints = prepared.configs["web"]["NetworkingConfig"]["EndpointsConfig"]
            .as_object()
            .unwrap();
        assert_eq!(endpoints.len(), count);
        assert_eq!(
            prepared.configs["web"]["HostConfig"]["NetworkMode"],
            prepared.resources[&format!("network:{}", names[0])].name
        );
        assert!(network_bindings_valid(&prepared.resources));
        assert!(resource_counts_fit(&prepared.resources));
        let mut changed = prepared.resources.clone();
        changed
            .get_mut("container:web")
            .unwrap()
            .networks
            .as_mut()
            .unwrap()
            .reverse();
        assert!(!same_resource_bindings(&prepared.resources, &changed));
        changed.get_mut("container:web").unwrap().networks = Some(vec!["foreign".into()]);
        assert!(!network_bindings_valid(&changed));
        changed.get_mut("container:web").unwrap().networks =
            Some(vec![names[0].clone(), names[0].clone()]);
        assert!(!network_bindings_valid(&changed));
        changed.get_mut("container:web").unwrap().networks = None;
        assert!(!network_bindings_valid(&changed));
        assert!(!same_resource_bindings(&prepared.resources, &changed));
        assert!(!candidate.state_root.exists());
    }
}

#[test]
fn cleanup_identity_is_independent_of_declared_root_mode() {
    let resource: Resource = serde_json::from_value(json!({
        "kind":"container", "key":"web", "name":"owned-web", "id":"a".repeat(64),
        "image":format!("sha256:{}","b".repeat(64)), "phase":"started", "networks":[]
    }))
    .unwrap();
    let receipt: Receipt = serde_json::from_value(json!({
        "version":1,"run":"a".repeat(32),"owner":"b".repeat(32),
        "namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"ready-observed",
        "readiness":{},"resources":{}
    }))
    .unwrap();
    for read_only in [false, true] {
        let observed = json!({"Id":resource.id,"Name":"/owned-web","Image":resource.image,
            "Config":{"Labels":expected_labels(&receipt,&resource)},
            "HostConfig":{"ReadonlyRootfs":read_only}});
        verify_resource_identity(&receipt, &resource, &observed).unwrap();
        for field in ["owner", "run", "plan", "id", "name", "image"] {
            let mut foreign = observed.clone();
            match field {
                "owner" => foreign["Config"]["Labels"]["io.hack-local.owner"] = json!("foreign"),
                "run" => foreign["Config"]["Labels"]["io.hack-local.graph"] = json!("foreign"),
                "plan" => foreign["Config"]["Labels"]["io.hack-local.plan"] = json!("foreign"),
                "id" => foreign["Id"] = json!("e".repeat(64)),
                "name" => foreign["Name"] = json!("/foreign"),
                "image" => foreign["Image"] = json!(format!("sha256:{}", "e".repeat(64))),
                _ => unreachable!(),
            }
            assert!(
                verify_resource_identity(&receipt, &resource, &foreign).is_err(),
                "{field}"
            );
        }
    }
}

#[test]
fn shared_source_preserves_app_writes_but_freezes_cache_installer_inputs() {
    for drop_all in [false, true] {
        shared_source_case(drop_all);
    }
}

fn shared_source_case(drop_all: bool) {
    let fixture = Fixture::new();
    let home = Fixture::new();
    let candidate = Candidate::discover(&home.0).unwrap();
    fs::write(fixture.0.join("bun.lock"), "lock-one").unwrap();
    fs::write(fixture.0.join("package.json"), "{}").unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let document = json!({"services":{
        "deps":{"image":image,"network_mode":"none","entrypoint":["/bin/true"],"command":[],
            "volumes":[".:/app","deps:/app/node_modules"],
            "labels":{"hack.dependencies.cache-volume":"deps","hack.dependencies.lockfiles":"bun.lock","hack.dependencies.bootstrap":"true"}},
        "app":{"image":image,"network_mode":"none","entrypoint":["/bin/true"],"command":[],
            "volumes":[".:/app","deps:/app/node_modules"],
            "depends_on":{"deps":{"condition":"service_completed_successfully"}}},
        "reader":{"image":image,"network_mode":"none","entrypoint":["/bin/true"],"command":[],"volumes":[".:/app:ro"]}
    },"volumes":{"deps":{}}});
    let mut document = document;
    if drop_all {
        for name in ["deps", "app", "reader"] {
            document["services"][name]["cap_drop"] = json!(["ALL"]);
        }
    }
    fs::write(fixture.0.join("compose.yaml"), document.to_string()).unwrap();
    let review = project::plan(&candidate, fixture.options()).unwrap();
    let snapshot = project::snapshot::capture_plan(&review.plan).unwrap();
    let manifest = snapshot.receipt().clone();
    let share = super::super::ProjectShareIntent::approve(&fixture.0, true).unwrap();
    let path = share.guest_path.clone();
    let mut source = source::Inputs {
        current_manifest: None,
        binding: SourceBinding {
            shared: Some(share),
            cache_scope: None,
            shared_contract: Some(
                project::live_source::Contract::from_plan(&review.plan, &manifest).unwrap(),
            ),
            live: None,
            revision: manifest.revision.clone(),
            archive_sha256: "b".repeat(64),
            selection_sha256: manifest.selection_sha256.clone(),
        },
        manifest,
        paths: BTreeMap::from([(".".into(), path.clone())]),
    };
    let compile = || {
        project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap()
    };
    let prepared = config::prepare(
        compile(),
        &BTreeMap::from([
            ("deps".into(), Condition::Completed),
            ("app".into(), Condition::Started),
            ("reader".into(), Condition::Started),
        ]),
        &"a".repeat(32),
        &"b".repeat(32),
        Some(&source),
    )
    .unwrap();
    let mounts = |name: &str| prepared.configs[name]["HostConfig"]["Mounts"][0].clone();
    assert_eq!(mounts("app")["Source"], path);
    assert_eq!(mounts("app")["ReadOnly"], false);
    assert_eq!(mounts("reader")["ReadOnly"], true);
    // Shared-source services and the frozen installer all receive the Compose
    // default profile, which already includes DAC_OVERRIDE. With cap_drop: ALL, only
    // services writing through the shared host tree keep DAC_OVERRIDE.
    let defaults = json!(project::capabilities::effective(None).unwrap());
    for name in ["app", "reader", "deps"] {
        let expected = match (drop_all, name) {
            (false, _) => defaults.clone(),
            (true, "deps") => json!([]),
            (true, _) => json!(["CAP_DAC_OVERRIDE"]),
        };
        assert_eq!(prepared.configs[name]["HostConfig"]["CapAdd"], expected);
        assert_eq!(
            prepared.configs[name]["HostConfig"]["CapDrop"],
            json!(["ALL"])
        );
    }
    assert_eq!(mounts("deps")["ReadOnly"], true);
    assert_eq!(
        mounts("deps")["Source"],
        format!(
            "/storage/hack-source/{}/{}/tree",
            review.plan.namespace, source.manifest.revision
        )
    );
    source.binding.shared = None;
    assert!(
        config::prepare(
            compile(),
            &BTreeMap::from([
                ("deps".into(), Condition::Completed),
                ("app".into(), Condition::Started),
                ("reader".into(), Condition::Started)
            ]),
            &"a".repeat(32),
            &"b".repeat(32),
            Some(&source)
        )
        .is_err()
    );
}

#[test]
fn loopback_ports_are_admitted_only_for_the_foreground_owner() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let prepare = |document: &Value, loopback_ports: bool| {
        state::write(&fixture.0.join("compose.yaml"), document).unwrap();
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )?;
        config::prepare_delivery(
            inputs,
            &goals(),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
            config::DeliveryOptions {
                loopback_ports,
                ..Default::default()
            },
        )
    };
    let mut published = compose(&image, "marker", false);
    published["services"]["web"]["ports"] = json!(["127.0.0.1:8787:3000", "8788:3000"]);
    // Every non-foreground path keeps refusing `ports`.
    assert_eq!(
        prepare(&published, false).err().map(|e| e.code),
        Some("graph_subset")
    );
    let prepared = prepare(&published, true).unwrap();
    assert_eq!(
        prepared.resources["container:web"].loopback_ports,
        vec![
            LoopbackPort {
                host_port: 8787,
                target: 3000
            },
            LoopbackPort {
                host_port: 8788,
                target: 3000
            }
        ]
    );
    assert!(
        prepared.resources["container:init"]
            .loopback_ports
            .is_empty()
    );
    // Publication is an owned host effect, never an engine port binding.
    let host = &prepared.configs["web"]["HostConfig"];
    assert!(host.get("PortBindings").is_none() && host.get("PublishAllPorts").is_none());
    for (ports, check) in [
        (json!(["127.0.0.1:8787:3000/udp"]), "web"),
        (json!(["[::1]:8787:3000"]), "web"),
        (json!(["3000"]), "web"),
        (json!(["8787:3000"]), "check"),
    ] {
        let mut document = compose(&image, "marker", false);
        document["services"]["web"]["ports"] = json!(["8787:3000"]);
        if check == "web" {
            document["services"]["web"]["ports"] = ports.clone();
        } else {
            document["services"][check]["ports"] = ports.clone();
        }
        let code = prepare(&document, true).err().map(|e| e.code);
        // Duplicate host ports across services are a review-time conflict.
        let expected = if check == "web" {
            "graph_port_publication"
        } else {
            "execution_incompatible"
        };
        assert_eq!(code, Some(expected), "{ports}");
        if check == "web" {
            let review = project::plan(&candidate, fixture.options()).unwrap();
            let start = config::loopback_publications(&review.plan, true).unwrap_err();
            let preflight = review
                .start_refusals
                .iter()
                .find(|e| e.code == start.code)
                .unwrap();
            assert_eq!(preflight.message, start.message);
            assert!(preflight.message_fixed);
            assert_eq!(preflight.service.as_deref(), Some("web"));
            assert_eq!(review.plan_id, project::identity(&review.plan).unwrap());
        }
    }
    let mut many = compose(&image, "marker", false);
    many["services"]["web"]["ports"] = json!(
        (0..17)
            .map(|offset| format!("{}:3000", 9000 + offset))
            .collect::<Vec<_>>()
    );
    let review_of_many = {
        state::write(&fixture.0.join("compose.yaml"), &many).unwrap();
        project::plan(&candidate, fixture.options()).unwrap()
    };
    assert!(
        review_of_many.plan.enrollment_compatible,
        "{:?}",
        review_of_many.plan.diagnostics
    );
    assert_eq!(
        prepare(&many, true).err().map(|e| e.code),
        Some("graph_port_publication")
    );
    assert!(!candidate.state_root.exists());
}

#[test]
fn file_local_admission_returns_the_same_port_reasons_to_review_and_start() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let mut document = compose(&image, "marker", false);
    document["services"]["web"]["ports"] = json!(["8787:3000"]);
    state::write(&fixture.0.join("compose.yaml"), &document).unwrap();
    for case in 0..6 {
        let review = project::plan(&candidate, fixture.options()).unwrap();
        let mut inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        // Exercise lower-level guards on already-compiled inputs, including
        // invalid bindings that the input compiler can reject even earlier.
        let service = inputs.review.plan.services.get_mut("web").unwrap();
        match case {
            0 => service.ports[0].protocol = "udp".into(),
            1 => service.ports[0].proposed_host_ip = "::1".into(),
            2 => service.ports[0].published = None,
            3 => service.networks.clear(),
            4 => service.ports.push(service.ports[0].clone()),
            _ => {
                let port = service.ports[0].clone();
                service.ports = (9000..9017)
                    .map(|published| {
                        let mut port = port.clone();
                        port.published = Some(published);
                        port
                    })
                    .collect();
            }
        }
        let refusals =
            config::compose_start_refusals(&inputs.review.plan, &goals(), &BTreeSet::new());
        let start = config::prepare_delivery(
            inputs,
            &goals(),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
            config::DeliveryOptions {
                loopback_ports: true,
                ..Default::default()
            },
        )
        .err()
        .unwrap();
        assert_eq!(start.code, "graph_port_publication", "case {case}");
        assert!(refusals.iter().any(|error| error.code == start.code
            && error.message == start.message
            && error.service == start.service));
    }
    assert!(!candidate.state_root.exists());
}

#[test]
fn private_delivery_review_drops_restart_without_changing_plan_identity() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    state::write(&fixture.0.join("compose.yaml"), &json!({"services": {"app": {"image": image, "restart": "always", "environment": {"TOKEN": null}}}})).unwrap();
    let mut review = project::plan(&candidate, fixture.options()).unwrap();
    assert!(review.start_refusals.is_empty());
    let identity = serde_json::to_value(&review.plan).unwrap();
    project::review_start_delivery(&mut review, &["app".into()]).unwrap();
    let scoped = project::inputs::compile_scoped(
        &candidate,
        fixture.options(),
        &review.plan_id,
        &BTreeMap::new(),
        &BTreeMap::from([(
            "app".into(),
            BTreeMap::from([("TOKEN".into(), "synthetic-private-sentinel".into())]),
        )]),
    )
    .unwrap();
    // HACK-2324: the start review and the start agree that managed delivery
    // drops the engine policy instead of refusing.
    let start = config::prepare_delivery(
        scoped.executable,
        &review.start_readiness,
        &"a".repeat(32),
        &"b".repeat(32),
        None,
        config::DeliveryOptions {
            environment: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(start.resources["container:app"].restart_policy.is_none());
    assert!(review.start_refusals.is_empty());
    assert_eq!(serde_json::to_value(&review.plan).unwrap(), identity);
    assert_eq!(review.plan_id, project::identity(&review.plan).unwrap());
    assert!(
        !serde_json::to_string(&review)
            .unwrap()
            .contains("synthetic-private-sentinel")
    );
    assert!(project::review_start_delivery(&mut review, &["unknown".into()]).is_err());
    assert!(project::review_start_delivery(&mut review, &vec!["app".into(); 129]).is_err());
    assert!(!candidate.state_root.exists());
}

#[test]
fn restart_policy_is_not_applied_to_published_or_routed_services() {
    let fixture = Fixture::new();
    let candidate_root = Fixture::new();
    let candidate = Candidate::discover(&candidate_root.0).unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    let review = |document: &Value| {
        state::write(&fixture.0.join("compose.yaml"), document).unwrap();
        project::plan(&candidate, fixture.options()).unwrap()
    };
    let prepare = |document: &Value, options: config::DeliveryOptions| {
        let review = review(document);
        let inputs = project::inputs::compile(
            &candidate,
            fixture.options(),
            &review.plan_id,
            &BTreeMap::new(),
        )
        .unwrap();
        config::prepare_delivery(
            inputs,
            &goals(),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
            options,
        )
        .unwrap()
    };
    let mut published = compose(&image, "marker", false);
    published["services"]["web"]["ports"] = json!(["127.0.0.1:8787:3000"]);
    let mut routed = compose(&image, "marker", false);
    routed["services"]["web"]["labels"] = json!({"caddy":"web.example.test",
        "caddy.reverse_proxy":"{{upstreams 3000}}","caddy.tls":"internal"});
    // Routes retain native HTTP readiness; their exec probe must be rearmed per incarnation.
    routed["services"]["web"]["healthcheck"] = json!({"x-hack-http":{"port":3000,
        "path":"/health","interval_ms":100,"timeout_ms":500,"retries":3,"start_period_ms":0}});
    // Lowering a route's native HTTP probe needs the native-http-probe build
    // (CI tests all features); review runs in every build.
    for (mut document, options, lowered) in [
        (
            published,
            config::DeliveryOptions {
                loopback_ports: true,
                ..Default::default()
            },
            true,
        ),
        (
            routed,
            config::DeliveryOptions {
                routing_enrolled: true,
                ..Default::default()
            },
            cfg!(feature = "native-http-probe"),
        ),
    ] {
        document["services"]["web"]["restart"] = json!("unless-stopped");
        // An unpublished, unrouted service in the same graph keeps its policy.
        document["services"]["init"]["restart"] = json!("on-failure:2");
        let reviewed = review(&document);
        assert!(reviewed.plan.enrollment_compatible);
        let warnings = reviewed
            .plan
            .diagnostics
            .iter()
            .filter(|d| d.code == "restart_policy_not_applied")
            .collect::<Vec<_>>();
        assert!(warnings.is_empty());
        if !lowered {
            continue;
        }
        let prepared = prepare(&document, options);
        // The bridged service records the engine policy and restart authority.
        assert_eq!(
            prepared.configs["web"]["HostConfig"]["RestartPolicy"],
            json!({"Name":"unless-stopped","MaximumRetryCount":0})
        );
        let web = &prepared.resources["container:web"];
        assert!(web.restart_policy.is_some());
        assert!(restart_policy::admits_restarting(web));
        assert_eq!(
            prepared.resources["container:init"].restart_policy,
            Some(restart_policy::RestartPolicy::OnFailure {
                maximum_retry_count: 2
            })
        );
        assert_eq!(
            prepared.configs["init"]["HostConfig"]["RestartPolicy"],
            json!({"Name":"on-failure","MaximumRetryCount":2})
        );
        // Declaring `no` produces no warning.
        document["services"]["web"]["restart"] = json!("no");
        assert!(
            review(&document)
                .plan
                .diagnostics
                .iter()
                .all(|d| d.code != "restart_policy_not_applied")
        );
    }
    assert!(!candidate.state_root.exists());
}

#[test]
fn receipt_loopback_intent_is_bounded_unique_and_container_only() {
    let container = |key: &str, ports: Vec<LoopbackPort>| Resource {
        routing: None,
        loopback_ports: ports,
        networks: None,
        outbound: false,
        cache: None,
        cache_provenance: None,
        disposable_caches: Vec::new(),
        restart_policy: None,
        kind: Kind::Container,
        key: key.into(),
        name: format!("owned-{key}"),
        id: None,
        cleanup_observed_create: false,
        image: None,
        phase: "absent".into(),
        amd64_emulation: None,
    };
    let port = |host_port, target| LoopbackPort { host_port, target };
    let resources = |entries: Vec<Resource>| {
        entries
            .into_iter()
            .map(|r| (format!("container:{}", r.key), r))
            .collect::<BTreeMap<_, _>>()
    };
    assert!(loopback_ports_valid(&resources(vec![
        container("web", vec![port(8080, 80), port(8081, 80)]),
        container("api", vec![port(9090, 90)]),
    ])));
    for invalid in [
        vec![container("web", vec![port(8081, 80), port(8080, 80)])],
        vec![container("web", vec![port(0, 80)])],
        vec![container("web", vec![port(8080, 0)])],
        vec![
            container("web", vec![port(8080, 80)]),
            container("api", vec![port(8080, 90)]),
        ],
        vec![container(
            "web",
            (0..17).map(|offset| port(9000 + offset, 80)).collect(),
        )],
    ] {
        assert!(!loopback_ports_valid(&resources(invalid)));
    }
    let mut network = container("net", vec![port(8080, 80)]);
    network.kind = Kind::Network;
    assert!(!loopback_ports_valid(&BTreeMap::from([(
        "network:net".into(),
        network
    )])));
}

fn receipt_in(phase: &str, started_from: Option<&str>) -> Receipt {
    let mut receipt: Receipt = serde_json::from_value(json!({
        "version": 1,
        "run": "a".repeat(32),
        "owner": "b".repeat(32),
        "namespace": "c".repeat(64),
        "plan_id": "d".repeat(64),
        "phase": phase,
        "readiness": {"web": "started"},
        "resources": {"container:web": {
            "key": "web",
            "kind": "container",
            "name": format!("hkg-{}-container-0", "a".repeat(32)),
            "id": "e".repeat(64),
            "phase": "started",
            "image": format!("sha256:{}", "f".repeat(64))
        }}
    }))
    .unwrap();
    receipt.started_from = started_from.map(str::to_owned);
    receipt
}

#[test]
fn every_start_in_progress_moves_to_started_observed_and_remembers_its_start() {
    for start in START_PHASES {
        let mut receipt = receipt_in(start, None);
        mark_started(&mut receipt).unwrap();
        assert_eq!(receipt.phase, "started-observed");
        assert_eq!(receipt.started_from.as_deref(), Some(start));
        // Checks of a start in progress see the start it belongs to.
        assert_eq!(start_phase(&receipt), start);
    }
    for other in [
        "ready-observed",
        "failed-retained",
        "cleanup-intent",
        "stopped-data-retained",
        "started-observed",
    ] {
        let mut receipt = receipt_in(other, None);
        assert_eq!(
            mark_started(&mut receipt).unwrap_err().code,
            "graph_replay_refused",
            "{other}"
        );
        assert_eq!(receipt.phase, other);
        assert_eq!(start_phase(&receipt), other);
    }
}

#[test]
fn a_started_observed_receipt_loads_only_with_the_start_it_belongs_to() {
    let fixture = Fixture::new();
    let root = fixture.0.join("graph");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let load = |receipt: &Receipt| {
        let _ = fs::remove_file(root.join("state.json"));
        state::write(&root.join("state.json"), receipt).unwrap();
        load_at(root.clone(), &"a".repeat(32), &"b".repeat(32)).map(|(receipt, _)| receipt)
    };
    for start in START_PHASES {
        let loaded = load(&receipt_in("started-observed", Some(start))).unwrap();
        assert_eq!(start_phase(&loaded), start);
    }
    assert_eq!(
        load(&receipt_in("started-observed", None))
            .unwrap_err()
            .code,
        "graph_receipt"
    );
    assert_eq!(
        load(&receipt_in("started-observed", Some("ready-observed")))
            .unwrap_err()
            .code,
        "graph_receipt"
    );
    // Only a started graph carries it: a value on any other phase refuses.
    for phase in [
        "failed-retained",
        "cleanup-intent",
        "ready-observed",
        "preparing",
    ] {
        assert_eq!(
            load(&receipt_in(phase, Some("preparing")))
                .unwrap_err()
                .code,
            "graph_receipt",
            "{phase}"
        );
    }
    // Without the field, the receipt is byte-for-byte what it was.
    let text = serde_json::to_string(&receipt_in("ready-observed", None)).unwrap();
    assert!(!text.contains("started_from"));
}

#[test]
fn a_started_graph_moved_on_by_recovery_drops_its_start() {
    let mut original = receipt_in("preparing", None);
    mark_started(&mut original).unwrap();
    assert!(
        serde_json::to_string(&original)
            .unwrap()
            .contains("started_from")
    );
    // Cleanup (`cleanup_owned_fenced`, used by owner recovery) and every other phase
    // change go through `set_phase`.
    for phase in [
        "cleanup-intent",
        "stopped-data-retained",
        "removed",
        "failed-retained",
        "ready-observed",
    ] {
        let mut moved = original.clone();
        moved.set_phase(phase);
        let text = serde_json::to_string(&moved).unwrap();
        assert!(!text.contains("started_from"), "{phase}: {text}");
        assert_eq!(start_phase(&moved), phase);
        // Recovery compares receipts with their phase removed; the start goes with it.
        #[cfg(target_os = "macos")]
        assert_eq!(
            super::dead_owner_cleanup::immutable(&original).unwrap(),
            super::dead_owner_cleanup::immutable(&moved).unwrap(),
            "{phase}"
        );
    }
}

/// A startup driver that only answers whether it reports "started", and records
/// the phase on disk at the moment it is told.
struct ReportingDriver {
    reports: bool,
    root: PathBuf,
    told: Vec<String>,
    /// `--returned-at-started`.
    returned: bool,
}
impl startup::Driver for ReportingDriver {
    fn validate_inputs(&self, _: &project::inputs::ExecutionInputs) -> Result<(), CandidateError> {
        unreachable!("not part of AllStarted")
    }
    fn verify(&mut self, _: &Engine<'_>, _: &mut Receipt, _: &Path) -> Result<(), CandidateError> {
        unreachable!("not part of AllStarted")
    }
    fn prepare(
        &mut self,
        _: &Engine<'_>,
        _: &mut Receipt,
        _: &Path,
        _: &mut BTreeMap<String, Value>,
    ) -> Result<(), CandidateError> {
        unreachable!("not part of AllStarted")
    }
    fn started(
        &mut self,
        _: &Engine<'_>,
        _: &mut Receipt,
        _: &Path,
        _: &Value,
        _: &str,
    ) -> Result<(), CandidateError> {
        unreachable!("not part of AllStarted")
    }
    fn reports_started(&self) -> bool {
        self.reports
    }
    fn returned_at_started(&self) -> bool {
        self.returned
    }
    fn all_started(&mut self, run: &str) -> Result<(), CandidateError> {
        let on_disk: Receipt = state::read(&self.root.join("state.json"))?;
        self.told.push(format!("{run} {}", on_disk.phase));
        Ok(())
    }
}

fn started_root() -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    let root = fixture.0.join("graph");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    (fixture, root)
}

#[test]
fn without_report_started_every_service_started_changes_nothing_on_disk() {
    let (_fixture, root) = started_root();
    for start in START_PHASES {
        let mut receipt = receipt_in(start, None);
        state::write(&root.join("state.json"), &receipt).unwrap();
        let before = fs::read(root.join("state.json")).unwrap();
        let modified = fs::metadata(root.join("state.json"))
            .unwrap()
            .modified()
            .unwrap();
        let mut driver = ReportingDriver {
            reports: false,
            root: root.clone(),
            told: Vec::new(),
            returned: false,
        };
        record_all_started(&mut receipt, &root, Some(&mut driver)).unwrap();
        record_all_started(&mut receipt, &root, None).unwrap();
        assert_eq!(receipt.phase, start);
        assert!(receipt.started_from.is_none());
        assert!(driver.told.is_empty());
        // No save at all: same bytes, same file, no pending journal.
        assert_eq!(fs::read(root.join("state.json")).unwrap(), before);
        assert_eq!(
            fs::metadata(root.join("state.json"))
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
        assert!(!root.join("state.pending").exists());
    }
}

#[test]
fn with_report_started_the_phase_is_saved_before_the_driver_is_told() {
    let (_fixture, root) = started_root();
    let mut receipt = receipt_in("restoring", None);
    state::write(&root.join("state.json"), &receipt).unwrap();
    let mut driver = ReportingDriver {
        reports: true,
        root: root.clone(),
        told: Vec::new(),
        returned: false,
    };
    record_all_started(&mut receipt, &root, Some(&mut driver)).unwrap();
    assert_eq!(
        driver.told,
        [format!("{} started-observed", "a".repeat(32))]
    );
    let saved: Receipt = state::read(&root.join("state.json")).unwrap();
    assert_eq!(saved.phase, "started-observed");
    assert_eq!(saved.started_from.as_deref(), Some("restoring"));
}

#[test]
fn a_failed_started_save_fails_the_start_before_anyone_is_told() {
    let (_fixture, root) = started_root();
    let mut receipt = receipt_in("preparing", None);
    state::write(&root.join("state.json"), &receipt).unwrap();
    let before = fs::read(root.join("state.json")).unwrap();
    let mut driver = ReportingDriver {
        reports: true,
        root: root.clone(),
        told: Vec::new(),
        returned: false,
    };
    // The save cannot be written (its directory is gone): the start fails.
    let missing = root.join("missing");
    let error = record_all_started(&mut receipt, &missing, Some(&mut driver)).unwrap_err();
    assert_eq!(error.code, "provider_state");
    assert!(driver.told.is_empty(), "told before the phase was durable");
    assert_eq!(fs::read(root.join("state.json")).unwrap(), before);
    // The start's failure path then retains the attempt, and the start's phase goes.
    receipt.set_phase("failed-retained");
    state::write(&root.join("state.json"), &receipt).unwrap();
    let retained: Receipt = state::read(&root.join("state.json")).unwrap();
    assert_eq!(retained.phase, "failed-retained");
    assert!(retained.started_from.is_none());
}

#[test]
fn only_an_owner_whose_up_returned_at_started_records_a_failure_after_started() {
    let (_fixture, root) = started_root();
    let receipt = receipt_in(STARTED_OBSERVED, Some("preparing"));
    let timeout = CandidateError::new("graph_timeout", "x");
    let below = ["api".to_owned(), "worker".to_owned()];
    // `up --wait` (started reported, `up` still waiting), or no owner: an ordinary
    // startup failure, nothing recorded.
    for returned in [None, Some(false)] {
        let driver = returned.map(|returned| ReportingDriver {
            reports: true,
            root: root.clone(),
            told: Vec::new(),
            returned,
        });
        record_failure_after_started(
            driver.as_ref().map(|d| d as &dyn startup::Driver),
            &root,
            &receipt,
            &timeout,
            &below,
        );
        assert!(!root.join(startup_failure::AFTER_STARTED).exists());
        assert_eq!(startup_failure::after_started(&root, &receipt), None);
    }
    let driver = ReportingDriver {
        reports: true,
        root: root.clone(),
        told: Vec::new(),
        returned: true,
    };
    record_failure_after_started(Some(&driver), &root, &receipt, &timeout, &below);
    let recorded = startup_failure::after_started(&root, &receipt).unwrap();
    assert_eq!(recorded.service.as_deref(), Some("api"));
    assert_eq!(recorded.services, below);
}

/// A crash right after a new start's receipt commits, before it clears the previous
/// record. Restore and restart effects need an owned VM, so this replays the receipt
/// each commits (restore: `restore_inputs`; restart: [`reserve_restart`]) beside the
/// previous attempt's record, and reads it as `graph status` does.
#[test]
fn a_record_a_crash_left_beside_a_newer_attempt_is_not_reported() {
    let (_fixture, root) = started_root();
    let returned = ReportingDriver {
        reports: true,
        root: root.clone(),
        told: Vec::new(),
        returned: true,
    };
    let failed = CandidateError::new("graph_timeout", "x");
    let previous = receipt_in(STARTED_OBSERVED, Some("preparing"));
    let record = || {
        record_failure_after_started(Some(&returned), &root, &previous, &failed, &["web".into()]);
    };
    let committed = |receipt: &Receipt| {
        state::write(&root.join("state.json"), receipt).unwrap();
        let on_disk: Receipt = state::read(&root.join("state.json")).unwrap();
        startup_failure::after_started(&root, &on_disk)
    };
    record();
    // The failed attempt itself, through its own cleanup, still reports it.
    let mut stopped = previous.clone();
    stopped.set_phase("stopped-data-retained");
    stopped.resources.get_mut("container:web").unwrap().phase = "absent".into();
    assert!(committed(&stopped).is_some());
    // Restore: `restoring` commits with the prior containers replaced by fresh
    // reservations; then the crash. Nor once it allocated (or failed before the clear).
    let mut restoring = stopped.clone();
    restoring.set_phase("restoring");
    let web = restoring.resources.get_mut("container:web").unwrap();
    web.id = None;
    web.phase = "reserved".into();
    assert_eq!(committed(&restoring), None);
    restoring.resources.get_mut("container:web").unwrap().id = Some("9".repeat(64));
    restoring.set_phase("failed-retained");
    assert_eq!(committed(&restoring), None);
    // Restart keeps its containers and so the generation: the record would still
    // match after the `restarting` commit, which is why a restart removes it first
    // (wiring checked in `startup_failure::tests`).
    let mut restarting = previous.clone();
    reserve_restart(&mut restarting);
    assert_eq!(
        startup_failure::attempt_generation(&restarting),
        startup_failure::attempt_generation(&previous)
    );
    startup_failure::clear_after_started(&root).unwrap();
    assert_eq!(committed(&restarting), None);
    // A record of an earlier attempt with other containers is not reported either.
    let mut earlier = previous.clone();
    earlier.resources.get_mut("container:web").unwrap().id = Some("8".repeat(64));
    record_failure_after_started(Some(&returned), &root, &earlier, &failed, &[]);
    assert_eq!(committed(&restarting), None);
}

#[test]
fn an_explicit_restart_starts_from_a_ready_or_started_graph_only() {
    let mut receipt = receipt_in("ready-observed", None);
    assert!(restartable(&receipt));
    receipt = receipt_in("preparing", None);
    mark_started(&mut receipt).unwrap();
    assert!(restartable(&receipt));
    for phase in START_PHASES.into_iter().chain([
        "failed-retained",
        "cleanup-intent",
        "stopped-data-retained",
    ]) {
        assert!(!restartable(&receipt_in(phase, None)), "{phase}");
    }
}
