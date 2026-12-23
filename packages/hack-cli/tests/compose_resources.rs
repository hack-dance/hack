//! Compare the standalone executable with the serialized token contract.
//! No call may reach a host engine or a compatibility binary.
mod common;
use common::Fixture;
use hack_runtime_core::Hex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

fn sha(v: &Value) -> String {
    format!("{:x}", Hex(Sha256::digest(serde_json::to_vec(v).unwrap())))
}
fn save(file: &Path, v: &Value) {
    fs::write(file, serde_json::to_vec(v).unwrap()).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
}

const ENGINE: &str = r#"
test -z "$(printenv APP_ONLY HACK_HOME || true)"
if [ "$1 $2" = 'context show' ]; then echo smoke; exit 0; fi
test "$DOCKER_CONTEXT" = smoke
case "$1 $2" in
  'info --format') if test -f "$HOME/changed"; then echo other-engine; else echo fixture-id; fi;;
  'container inspect'|'volume inspect')
    echo hit >> "$HOME/inspections"
    if test "$(wc -l < "$HOME/inspections" | tr -d ' ')" = 3 && test -e "$HOME/late"; then /bin/sh "$HOME/late"; fi
    cat "$HOME/row";;
  'ps -aq') if test -f "$HOME/references"; then cat "$HOME/references"; fi;;
  'ps -a') if test -f "$HOME/states"; then cat "$HOME/states"; else echo exited; fi;;
  'system df') echo '[{"Name":"demo_data","Size":"3.5kB"}]';;
  *' rm')
    echo "$*" >> "$HOME/removals"
    test "$#" = 3 && test -z "$(printenv HACK_HOME || true)"
    test -f "$HOME/state/autostart-locks/$(cat "$HOME/key").lock"
    test ! -f "$HOME/deny";;
  *) exit 88;;
esac
"#;

struct Resource {
    f: Fixture,
    root: PathBuf,
    name: String,
    receipt: PathBuf,
    history: PathBuf,
    checkout: PathBuf,
}

impl Resource {
    fn new(kind: &str) -> Self {
        let f = Fixture::new();
        f.script("docker", ENGINE);
        let root = f.path.join("state");
        let dir = root.join("resource-receipts");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        save(
            &root.join("projects.json"),
            &json!({"version":1,"projects":[]}),
        );
        let checkout = f.path.join("gone");
        let meta = f.path.metadata().unwrap();
        let witness = json!({"path":checkout,"parentInode":meta.ino(),"parentDevice":meta.dev()});
        let id = if kind == "volume" {
            "demo_data".into()
        } else {
            "a".repeat(64)
        };
        let (row, fp) = if kind == "volume" {
            (
                json!({"id":id,"created":"then","scope":"local","driver":"local","options":null,
              "labels":{"com.docker.compose.project":"demo","com.docker.compose.volume":"data"}}),
                json!([id, "demo", "data", "then"]),
            )
        } else {
            (
                json!({"id":id,"state":"exited","labels":{"com.docker.compose.project":"demo","com.docker.compose.service":"web","com.docker.compose.project.working_dir":checkout}}),
                json!([id, "demo", checkout, "web"]),
            )
        };
        save(&f.path.join("row"), &row);
        fs::write(
            f.path.join("key"),
            format!("{:x}", Hex(Sha256::digest(b"demo"))),
        )
        .unwrap();
        let receipt = dir.join(format!("{}.json", sha(&json!(["fixture-id", kind, id]))));
        let history = dir.join(format!(
            "{}.json",
            sha(&json!(["compose-project-history", "volume", "demo"]))
        ));
        save(
            &receipt,
            &json!({"fingerprint":sha(&fp),"composeProject":"demo","project":"sample",
            "checkout":checkout,"launch":"1","checkouts":[witness],"branch":null}),
        );
        save(&history, &json!([witness]));
        Self {
            f,
            root,
            name: format!("{kind}:{id}"),
            receipt,
            history,
            checkout,
        }
    }
    fn run(&self, args: &[&str]) -> Value {
        fs::write(self.f.path.join("inspections"), "").unwrap();
        let output = self
            .f
            .cmd()
            .env("HACK_HOME", &self.root)
            .env("APP_ONLY", "x")
            .args(["resources", "remove", &self.name, "--json"])
            .args(args)
            .output()
            .unwrap();
        let doc: Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        assert_eq!(output.status.success(), doc["ok"].as_bool().unwrap());
        doc
    }
    fn preview(&self) -> String {
        let doc = self.run(&["--dry-run"]);
        assert_eq!(doc["data"]["removed"], false, "{doc}");
        assert!(!self.f.path.join("removals").exists());
        if self.name.starts_with("volume:") {
            assert!(
                doc["data"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("3500 bytes")
            );
        }
        doc["data"]["token"].as_str().unwrap().into()
    }
    fn refused(&self, args: &[&str], reason: &str) {
        let doc = self.run(args);
        assert_eq!(doc["error"]["detail"]["reason"], reason, "{doc}");
        assert!(!self.f.path.join("removals").exists());
        assert!(self.receipt.is_file());
    }
    fn mark(&self, name: &str, body: &str) {
        fs::write(self.f.path.join(name), body).unwrap();
    }
}

#[test]
fn volume_requires_complete_evidence_and_one_nonforce_removal() {
    let r = Resource::new("volume");
    let token = r.preview();
    let confirm = ["--confirm", &token];
    r.refused(&[], "confirmation_required");
    r.refused(&["--confirm", "stale"], "confirmation_stale");
    r.mark("references", "short");
    r.refused(&confirm, "volume_references_unknown");
    r.mark("references", &"c".repeat(64));
    r.refused(&confirm, "volume_referenced");
    r.mark("references", "");
    fs::create_dir(&r.checkout).unwrap();
    r.refused(&confirm, "checkout_present");
    fs::remove_dir(&r.checkout).unwrap();
    fs::set_permissions(&r.receipt, fs::Permissions::from_mode(0o644)).unwrap();
    r.refused(&confirm, "receipt_mismatch");
    fs::set_permissions(&r.receipt, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(r.run(&confirm)["data"]["removed"], true);
    assert_eq!(
        fs::read_to_string(r.f.path.join("removals")).unwrap(),
        "volume rm demo_data\n"
    );
    assert!(!r.receipt.exists());
    assert!(r.history.is_file());
}

#[test]
fn no_cleanup_with_an_untrusted_registry_a_missing_parent_or_incomplete_history() {
    let r = Resource::new("volume");
    let token = r.preview();
    let confirm = ["--confirm", &token];
    let path = r.root.join("projects.json");
    for row in [json!({}), json!({"version":1,"projects":[{}]})] {
        save(&path, &row);
        r.refused(&confirm, "registry_unknown");
    }
    save(
        &path,
        &json!({"version":1,"projects":[{"id":"demo","name":"demo","projectDirName":".hack","repoRoot":r.f.path,"projectDir":r.f.path.join(".hack"),"createdAt":"now"}]}),
    );
    r.refused(&confirm, "registry_reference");
    save(&path, &json!({"version":1,"projects":[]}));
    save(
        &r.history,
        &json!([{"path":r.checkout,"parentDevice":1,"parentInode":1}]),
    );
    r.refused(&confirm, "checkout_unknown");
    fs::remove_file(&r.history).unwrap();
    r.refused(&confirm, "history_unknown");
}

#[test]
fn final_inspection_invalidates_confirmation_before_any_mutation() {
    for (body, reason) in [
        ("mkdir \"$HOME/gone\"", "confirmation_stale"),
        ("touch \"$HOME/changed\"", "engine_changed"),
        ("echo '{}' > \"$HOME/row\"", "resource_changed"),
        (
            "echo '{}' > \"$HOME/state/projects.json\"",
            "confirmation_stale",
        ),
        (
            "for f in \"$HOME\"/state/resource-receipts/*.json; do echo '{}' > \"$f\"; done",
            "confirmation_stale",
        ),
    ] {
        let r = Resource::new("volume");
        let token = r.preview();
        r.mark("late", body);
        r.refused(&["--confirm", &token], reason);
    }
}

#[test]
fn a_stopped_container_can_be_cleaned_up_only_if_the_project_is_down() {
    let r = Resource::new("container");
    fs::create_dir(&r.checkout).unwrap();
    let token = r.preview();
    let confirm = ["--confirm", &token];
    r.mark("states", "dead\nrunning\n");
    r.refused(&confirm, "project_not_down");
    r.mark("states", "dead\nexited\n");
    r.mark(
        "late",
        r#"sed 's/exited/running/g' "$HOME/row" > "$HOME/up"; mv "$HOME/up" "$HOME/row""#,
    );
    r.refused(&confirm, "resource_changed");
    r.mark("late", "");
    r.refused(&confirm, "container_active");
}

#[test]
fn inventory_projects_only_public_labels_and_preserves_every_owner_and_refusal() {
    let r = Resource::new("volume");
    save(
        &r.root.join("projects.json"),
        &json!({"version":1,"projects":[
        {"id":"dashboard","name":"dashboard","projectDirName":".hack","repoRoot":r.f.path,"projectDir":r.f.path.join(".hack"),"createdAt":"now"}]}),
    );
    let id = "b".repeat(64);
    let row = json!({"ID":id,"Names":"web-app","State":"exited","Ports":"80/tcp"});
    let info = json!({"Id":id,"Config":{"Image":"sample","Labels":{
        "com.docker.compose.project":"dashboard","com.docker.compose.service":"web",
        "com.docker.compose.project.working_dir":r.f.path.join(".hack"),"other":"private-label"
    }},"Mounts":[{"Type":"volume","Name":"demo_data","Destination":"/data","Source":"/private-source"}],
    "Tmpfs":{"/cache":"ro"},"NetworkSettings":{"Networks":{"lan":{}}}});
    save(&r.f.path.join("container"), &row);
    save(&r.f.path.join("inspection"), &info);
    r.f.script("docker",r#"
test -z "$(printenv APP_ONLY || true)"
case "$1 $2" in
'info --format') echo fixture-id;;
'system df') echo '{"Volumes":[{"Name":"demo_data","Size":"2.5MB","Links":"1"}],"Images":[{"Repository":"sample","Tag":"latest","Size":"5kB"}]}';;
'volume ls') echo demo_data;;
'ps -a') cat "$HOME/container";;
'inspect --format') cat "$HOME/inspection";;
'volume inspect') cat "$HOME/row";;
*) echo unexpected > "$HOME/write";exit 93;;
esac
"#);
    let out =
        r.f.cmd()
            .env("HACK_HOME", &r.root)
            .env("APP_ONLY", "yes")
            .args(["resources", "list", "--json"])
            .output()
            .unwrap();
    assert!(out.status.success(), "{out:?}");
    let output = String::from_utf8(out.stdout).unwrap();
    assert!(!output.contains("private-label") && !output.contains("private-source"));
    let doc: Value = serde_json::from_str(&output).unwrap();
    let data = &doc["data"];
    assert_eq!(data["schema"], "hack.resources.v1");
    assert_eq!(data["composeComplete"], true);
    let entries = data["rows"].as_array().unwrap();
    assert_eq!(entries[0]["id"], id);
    assert_eq!(entries[0]["mounts"][1]["type"], "tmpfs");
    assert_eq!(entries[1]["id"], "demo_data");
    assert_eq!(entries[1]["owners"].as_array().unwrap().len(), 2);
    assert_eq!(entries[1]["owners"][0]["project"], "dashboard");
    assert_eq!(entries[1]["owners"][1]["detached"], true);
    assert_eq!(entries[1]["bytes"], 2_500_000);
    assert_eq!(
        entries[1]["refusal"],
        "Referenced by an observed container."
    );
    assert_eq!(entries[2]["kind"], "network");
    assert_eq!(entries[3]["bytes"], 5000);
    assert!(!r.f.path.join("write").exists());
    assert!(r.receipt.exists());
}

#[test]
fn native_disk_and_unattributed_storage_remain_visible_when_a_run_has_no_owner() {
    let f = Fixture::new();
    let home = f.path.join("fixture");
    let graph = home.join(".hack-local/run/graphs").join("a".repeat(32));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&graph)
        .unwrap();
    f.script("docker", "exit 1");
    f.script("runtime",r#"
test "$1" = --candidate-root
test "$2" = "$HOME/fixture"
test -z "$(printenv APP_ONLY || true)"
case "$3 $4" in
 'runtime disk-usage') echo '{"scope":"candidate-state-metadata-only","total_allocated_file_bytes":170,"total_logical_file_bytes":220,"complete":false,"categories":{}}';;
 'graph storage-inventory') echo '{"volumes":[{"name":"data","bytes":90,"graph_reference":{"run":"unknown","classification":"held"}}]}';;
 *) touch "$HOME/write"; exit 1;;
esac
"#);
    let out = f
        .cmd()
        .env("HACK_NATIVE_BINARY", f.path.join("runtime"))
        .env("HACK_NATIVE_HOME", &home)
        .env("APP_ONLY", "x")
        .args(["resources", "list", "--json"])
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let data = &doc["data"];
    assert_eq!(data["composeComplete"], false);
    assert_eq!(data["nativeComplete"], false);
    assert_eq!(data["rows"][0]["bytes"], 170);
    assert_eq!(data["rows"][0]["state"], "Partial scan");
    assert_eq!(data["rows"][1]["state"], "held");
    assert_eq!(data["rows"][1]["owners"], json!([]));
    assert_eq!(data["nativeIssues"].as_array().unwrap().len(), 3);
    assert!(!f.path.join("write").exists());
    assert_eq!(fs::read_dir(graph).unwrap().count(), 0);
}
