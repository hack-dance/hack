//! A launch can select a cached image long before it records boot intent.
//! Share the inventory lease across that interval. Only cleanup needs it
//! exclusively, and a busy or incomplete inventory skips this pass.
use super::{Candidate, CandidateError, Enrollment, Phase, changed, hex, ownership, state};
use crate::provider::{
    direct_vmm::{ImageStoreCli, StackImagePlan, image_ingest::default_store_root, stacks_root},
    image_build::direct,
    image_tag_store,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, time::Instant};

const STORE_BUDGET: u64 = 16 * 1024 * 1024 * 1024;

pub(super) fn inventory(candidate: &Candidate, mode: i32) -> Result<fs::File, CandidateError> {
    let root = candidate.state_root.join("direct/projects");
    state::check_private_directory(&root)?;
    let file = fs::File::open(root).map_err(state::io)?;
    state::flock(&file, mode | libc::LOCK_NB).map_err(|err| {
        if err.kind() == std::io::ErrorKind::WouldBlock {
            state::acquisition_expired()
        } else {
            state::io(err)
        }
    })?;
    Ok(file)
}

pub(super) fn selecting(
    candidate: &Candidate,
    deadline: Instant,
) -> Result<fs::File, CandidateError> {
    state::wait_for_acquisition(
        deadline,
        || Ok(()),
        || inventory(candidate, libc::LOCK_SH),
        state::acquisition_expired,
    )
}

// Keep the closed owner schema readable by existing route authorities.
// A different run or an interrupted publication cannot authorize eviction.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    token: String,
    run: String,
    images: Vec<String>,
    disks: Vec<String>,
}

impl Selection {
    fn new(token: &str, run: &str, plan: &StackImagePlan) -> Self {
        Self {
            token: token.into(),
            run: run.into(),
            images: plan
                .images
                .iter()
                .map(|image| image.image_ref.clone())
                .collect(),
            disks: plan.disks.iter().map(|disk| disk.path.clone()).collect(),
        }
    }
}

pub(super) fn record(project: &Enrollment, plan: &StackImagePlan) -> Result<(), CandidateError> {
    let run = project.owner.run.as_deref().ok_or_else(changed)?;
    // A killed writer's temporary file must not block the next cold start.
    state::write_with_pending(
        &project.root.join("images.json"),
        &project
            .root
            .join(format!("images-{run}-{}.pending", state::scratch_id()?)),
        &Selection::new(&project.owner.token, run, plan),
        &|| Ok(()),
    )
}

/// Leave the frontend's transport allowance for delivery of the reply.
pub(super) fn after(
    action: &str,
    result: Result<serde_json::Value, CandidateError>,
    deadline: Instant,
    cleanup: impl FnOnce() -> Result<(), CandidateError>,
) -> Result<serde_json::Value, CandidateError> {
    if result.is_ok() && matches!(action, "up" | "down") && Instant::now() < deadline {
        let _ = cleanup();
    }
    result
}

pub(super) fn selection(
    root: &std::path::Path,
    owner: &ownership::Owner,
) -> Result<Selection, CandidateError> {
    let run = owner.run.as_ref().ok_or_else(changed)?;
    // A partial write for the current boot makes its pin set uncertain.
    // Previous attempts never reached start and cannot block a new run.
    let prefix = format!("images-{run}-");
    for file in fs::read_dir(root).map_err(state::io)? {
        let name = file.map_err(state::io)?.file_name();
        let name = name.to_str().ok_or_else(changed)?;
        if name.starts_with(&prefix) && name.ends_with(".pending") {
            return Err(changed());
        }
    }
    let selection: Selection = state::read(&root.join("images.json"))?;
    if selection.token != owner.token
        || selection.run != *run
        || !hex(run, 32)
        || selection.images.is_empty()
        || selection.disks.is_empty()
        || selection
            .images
            .iter()
            .any(|id| !id.strip_prefix("sha256:").is_some_and(|v| hex(v, 64)))
    {
        return Err(changed());
    }
    Ok(selection)
}

pub(super) fn collect(candidate: &Candidate, binary: &ImageStoreCli) -> Result<(), CandidateError> {
    let binary = binary.maintenance();
    let lease = inventory(candidate, libc::LOCK_EX)?;
    let store = default_store_root(candidate);
    state::check_private_directory(&store)?;
    let mut pins = image_tag_store::protected_image_ids(candidate)?;
    direct::retain_outputs(candidate, &mut pins)?;
    let mut stacks = BTreeSet::new();
    let projects = candidate.state_root.join("direct/projects");
    for entry in fs::read_dir(projects).map_err(state::io)? {
        let root = entry.map_err(state::io)?.path();
        let (owner, stack) = ownership::inventory_owner(candidate, &root)?;
        if !stacks.insert(stack) {
            return Err(changed());
        }
        let Some(run) = owner.run.as_ref() else {
            if owner.phase != Phase::Idle || owner.plan.is_some() || !owner.services.is_empty() {
                return Err(changed());
            }
            continue;
        };
        let selection = selection(&root, &owner)?;
        if owner.phase != Phase::Idle {
            // GC also unlinks unindexed orphan blobs. A pin alone is not
            // sufficient if the index lost or redirected a live disk.
            let plan = binary.plan_stack(&store, &selection.images)?;
            let current = Selection::new(&owner.token, run, &plan);
            if current.images != selection.images || current.disks != selection.disks {
                return Err(changed());
            }
        }
        pins.extend(selection.images);
    }
    let root = stacks_root(candidate);
    state::check_private_directory(&root)?;
    for entry in fs::read_dir(root).map_err(state::io)? {
        if !stacks.remove(&entry.map_err(state::io)?.path()) {
            return Err(changed());
        }
    }
    if !stacks.is_empty() {
        return Err(changed());
    }
    binary.gc(
        &store,
        Some(STORE_BUDGET),
        &pins.into_iter().collect::<Vec<_>>(),
        false,
        lease,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::direct_project::{Access, Scope};
    use serde_json::json;
    use std::{os::unix::fs::PermissionsExt, time::Duration};

    #[test]
    fn only_successful_up_and_down_with_time_left_attempt_cleanup_and_keep_the_reply() {
        let attempts = std::cell::Cell::new(0);
        let fail = || {
            attempts.set(attempts.get() + 1);
            Err(changed())
        };
        let later = Instant::now() + Duration::from_secs(5);
        for action in ["up", "down"] {
            assert!(after(action, Err(changed()), later, fail).is_err());
            assert_eq!(
                after(action, Ok(json!(1)), Instant::now(), fail).unwrap(),
                1
            );
        }
        for action in ["restart", "ps", "exec", "logs"] {
            after(action, Ok(json!(1)), later, fail).unwrap();
        }
        assert_eq!(attempts.get(), 0);
        for action in ["up", "down"] {
            assert_eq!(after(action, Ok(json!(2)), later, fail).unwrap(), 2);
        }
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn collection_protects_live_idle_and_build_disks_and_refuses_incomplete_inventory() {
        let root =
            crate::private_test_root(&std::env::temp_dir().canonicalize().unwrap(), "direct-gc");
        let candidate = Candidate::discover(&root).unwrap();
        let store = default_store_root(&candidate);
        state::private_directory(&store).unwrap();
        let id = |n| format!("sha256:{n:064x}");
        let enroll = |n, phase| {
            let path = root.join(format!("project{n}"));
            state::private_directory(&path).unwrap();
            let scope = Scope {
                run: format!("{n:032x}"),
                owner: format!("{n:x}").repeat(32),
                namespace: candidate.plan(&path).unwrap().namespace,
                project: path,
                branch: None,
            };
            let mut project = Enrollment::open(&candidate, &scope, Access::Create).unwrap();
            project.owner.run = Some(scope.run);
            project.owner.phase = phase;
            project.owner.boot = (phase == Phase::Running).then(|| "boot".into());
            project.owner.services = vec!["web".into()];
            project.save().unwrap();
            let plan: StackImagePlan = serde_json::from_value(json!({
                "block_size":"4k", "unique_layer_count":1, "total_layer_references":1,
                "deduplicated_layers_saved":0, "total_erofs_bytes":4096, "deduplicated_bytes_saved":0,
                "images":[{"image_ref":id(n),"erofs_devices":["vdb"]}],
                "disks":[{"id":"disk","path":format!("disk-{n}"),"format":"raw","read_only":true,
                    "guest_device":"vdb","diff_id":id(n),"erofs_sha256":id(n),"erofs_bytes":4096}]
            })).unwrap();
            record(&project, &plan).unwrap();
            (project, plan)
        };
        let (idle, idle_plan) = enroll(1, Phase::Idle);
        let (_live, live_plan) = enroll(2, Phase::Running);
        let (mut fresh, _) = enroll(5, Phase::Idle);
        fresh.owner.run = None;
        fresh.owner.services.clear();
        fresh.save().unwrap();
        fs::remove_file(fresh.root.join("images.json")).unwrap();
        image_tag_store::protect_service_image(&candidate, &id(6)).unwrap();
        let key = "a".repeat(64);
        let build = candidate
            .state_root
            .join("artifacts/direct-builds")
            .join(&key);
        state::private_directory(&build).unwrap();
        let receipt = build.join("image.json");
        state::write(
            &receipt,
            &json!({"key":key, "bases":"e".repeat(64), "config":id(3),"manifest":id(4)}),
        )
        .unwrap();
        let script = root.join("store");
        fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
  plan-stack) cat "$3/plan" ;;
  gc) test -d /dev/fd/0 || exit 9
      printf '%s\n' "$@" > "$3/args"
      if [ -f "$3/hold" ]; then
          # Keep only the grandchild's duplicate of the lease after GC returns.
          exec 3<&0
          (i=0; while [ -f "$3/hold" ] && [ "$i" -lt 100 ]; do
              sleep 0.05; i=$((i+1))
          done) <&3 >/dev/null 2>&1 &
      fi
      echo '{}' ;;
  *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let binary = ImageStoreCli::from_binary(script);
        let gc = || collect(&candidate, &binary);
        let args = store.join("args");
        state::write(&store.join("plan"), &live_plan).unwrap();
        let reader = selecting(&candidate, Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(gc().unwrap_err().code, "provider_busy");
        drop(reader);
        let hold = store.join("hold");
        fs::write(&hold, b"").unwrap();
        gc().unwrap();
        let busy = inventory(&candidate, libc::LOCK_SH);
        fs::remove_file(hold).unwrap();
        assert_eq!(busy.unwrap_err().code, "provider_busy");
        drop(selecting(&candidate, Instant::now() + Duration::from_secs(5)).unwrap());
        assert_eq!(
            fs::read_to_string(&args).unwrap(),
            format!(
                "gc\n--store\n{}\n--json\n--max-bytes\n17179869184\n--pin-ref\n{}\n--pin-ref\n{}\n--pin-ref\n{}\n--pin-ref\n{}\n",
                store.display(),
                id(1),
                id(2),
                id(3),
                id(6)
            )
        );
        fs::remove_file(&args).unwrap();

        // A lost index mapping could turn a live disk into a GC orphan.
        state::write(&store.join("plan"), &idle_plan).unwrap();
        assert!(gc().is_err());
        state::write(&store.join("plan"), &live_plan).unwrap();
        fs::remove_file(idle.root.join("images.json")).unwrap();
        assert!(gc().is_err());
        record(&idle, &idle_plan).unwrap();
        for pending in [
            idle.root.join("owner.pending"),
            idle.root.join(format!("images-{:032x}-partial.pending", 1)),
            build.join("image.pending"),
        ] {
            fs::write(&pending, b"{").unwrap();
            assert!(gc().is_err());
            // An interrupted pin writer cannot prevent a retry.
            record(&idle, &idle_plan).unwrap();
            fs::remove_file(pending).unwrap();
        }
        let unknown = stacks_root(&candidate).join("unknown");
        state::private_directory(&unknown).unwrap();
        assert!(gc().is_err());
        fs::remove_dir(unknown).unwrap();
        fs::write(receipt, b"{").unwrap();
        assert!(gc().is_err());
        assert!(!args.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
