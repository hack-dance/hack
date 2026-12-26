use serde_json::json;
use std::{fs, path::Path};

pub(super) fn write(dir: &Path, routed: bool) {
    let mut doc = json!({
    "schema_version":1,"name":"lab","profiles":["ui","other"],
    "environment":{"default_overlay":"qa"},
    "native":{"startTimeoutSeconds":180},
    "storage":{"work":{"kind":"persistent","scope":"worktree"}},
    "services":{
        "web":{"profiles":["ui"],"image":"oven/bun:1.4.4-slim",
            "working_directory":"/tmp",
            "command":{"exec":["/bin/sh","-ec",r#"
                        test -z "${SOURCE+x}"
                        test "$DEST" = "$SECOND"
                        case "$DEST" in
                            alpha) touch /tmp/alpha ;;
                            beta) touch /tmp/beta ;;
                            *) exit 42 ;;
                        esac
                        touch /tmp/ready
                        exec sleep 3600
                    "#]},
            "mounts":[{"storage":"work","target":"/data","access":"read-write"}],
            "readiness":{"kind":"exec","command":{"exec":["/bin/sh","-c","test -e /tmp/ready"]},"interval":"1s","timeout":"1s","retries":12},
            "environment":{"SOURCE":{"unset":true},"DEST":{"env_ref":"SOURCE"},"SECOND":{"env_ref":"SOURCE"}}},
        "inactive":{"profiles":["other"],"image":"busybox:1.37"}
    }});
    if routed {
        doc["routes"] = json!({"http":{"site":{"service":"web","port":8080,"hostname":"project"}}});
        let script = doc["services"]["web"]["command"]["exec"][2]
            .as_str()
            .unwrap();
        let serve = r#"exec bun -e 'Bun.serve({hostname:"0.0.0.0",port:8080,fetch(){return new Response(process.env.DEST==="alpha"?"first":"second")}})'"#;
        doc["services"]["web"]["command"]["exec"][2] =
            script.replace("exec sleep 3600", serve).into();
    }
    fs::write(dir.join("hack.project.json"), doc.to_string()).unwrap();
}
pub(super) fn select(dir: &Path, label: &str) {
    fs::write(
        dir.join("hack.env.qa.yaml"),
        format!("version: 1\nsecretsprovider: project_key\nvalues:\n  web: {{SOURCE: {label}}}\n"),
    )
    .unwrap();
}

// Capture only the selected fixture marker. Never copy the hook environment
// into the transcript. The before / after pairs share one branch lease.
pub(super) fn finite(dir: &Path) {
    let path = dir.join("hack.project.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let hook = |name: &str| {
        json!({
            "name":name,
            "env_target":{"kind":"workload","name":"web"},
            "environment":{"FROM_WEB":{"env_ref":"SOURCE"},"SOURCE":{"unset":true}},
            "command":{"exec":["/bin/sh","-ec",format!(r#"
            test -z "${{SOURCE+x}}"
            case "$FROM_WEB" in
              alpha) echo {name}-first >> ../events ;;
              beta) echo {name}-second >> ../events ;;
              *) exit 88 ;;
            esac
        "#)]}
        })
    };
    doc["host"] = json!({"up":{"before":[hook("setup")],"after":[hook("started")]},
        "down":{"before":[hook("drain")],"after":[hook("finished")]}});
    fs::write(path, doc.to_string()).unwrap();
}
