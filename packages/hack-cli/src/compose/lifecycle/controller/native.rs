//! Direct VM uses the same project and branch controller as Compose.
//! A worker must still own the exact row handed off by the launcher.
use super::*;

impl Controller {
    #[cfg(direct_authored)]
    pub(in crate::compose::lifecycle) fn bound_to(&self, hash: &str) -> Option<()> {
        self.entry
            .borrow()
            .as_ref()
            .is_none_or(|row| row["definitionHash"] == hash)
            .then_some(())
    }

    /// The saved row identifies a declaration. Prove the corresponding
    /// sessions and any adopted external listeners are still live too.
    #[cfg(direct_authored)]
    pub(in crate::compose::lifecycle) fn ready(&self, scope: &ProcessContext) -> Option<()> {
        let entry = self.entry.borrow();
        let mut names = std::collections::BTreeSet::new();
        if let Some(row) = entry.as_ref() {
            let records = row["processes"].as_array()?;
            if records.is_empty() {
                return None;
            }
            for item in records {
                if !names.insert(item["name"].as_str()?) {
                    return None;
                }
            }
            if row["backend"] == "tmux" {
                tmux::ready(scope, row)?;
            } else if row["backend"] == "supervisor" {
                let receipt = supervisor::observe(&scope.checkout.dir, row, scope.signal)?;
                if !receipt.unknown_process_names.is_empty()
                    || receipt.live_process_names.len() != names.len()
                    || !names.iter().all(|name| launch::running(&receipt, name))
                {
                    return None;
                }
            } else {
                return None;
            }
        }
        for step in scope.processes {
            if !names.remove(step.service.as_str()) {
                singleton::inspect(step).ok()??;
            }
        }
        if !names.is_empty() {
            return None;
        }
        self.unchanged(&scope.checkout.dir, scope.project)
    }

    pub(in crate::compose::lifecycle) fn for_native(
        dir: &Path,
        base: &str,
        project: &str,
        branch: Option<&str>,
        starting: bool,
    ) -> Option<Self> {
        let entry = current(dir, project)?;
        if let Some(row) = &entry {
            // A fresh VM cannot adopt or replace a host session from a
            // previous run. A repeat start uses the existing VM owner.
            if starting
                || row["projectName"] != base
                || row["branch"] != json!(branch)
                || row["ownershipToken"].as_str()?.is_empty()
                || (row["backend"] != "supervisor"
                    && !(row["backend"] == "tmux" && tmux::matches_name(row, project, branch)?))
            {
                return None;
            }
        }
        Some(Self {
            entry: RefCell::new(entry),
            ..Self::default()
        })
    }

    pub(in crate::compose::lifecycle) fn receipt(
        &self,
        dir: &Path,
        project: &str,
    ) -> Option<Option<String>> {
        self.unchanged(dir, project)?;
        let entry = self.entry.borrow();
        match entry.as_ref() {
            Some(row) => Some(Some(crate::compose::resource::digest(row)?)),
            None => Some(None),
        }
    }

    /// The TypeScript launcher's finalizer can win the controller lock
    /// after we publish idle. A missing journal or a replacement session
    /// is not positive evidence that it released this project.
    pub(in crate::compose::lifecycle) fn released(&self, dir: &Path, project: &str) -> Option<()> {
        if !self.active() {
            return None;
        }
        Self::empty_journal(dir, project)
    }
    pub(in crate::compose::lifecycle) fn vacant(
        &self,
        dir: &Path,
        project: &str,
        session: bool,
    ) -> Option<()> {
        if self.active() {
            return None;
        }
        if session {
            return Self::empty_journal(dir, project);
        }
        self.unchanged(dir, project)
    }
    fn empty_journal(dir: &Path, project: &str) -> Option<()> {
        let journal = Record::read(&dir.join(".internal/lifecycle/state.json"), 1024 * 1024)?;
        if current(dir, project)?.is_some() {
            return None;
        }
        journal.unchanged()
    }
    pub(in crate::compose::lifecycle) fn retire(
        &self,
        dir: &Path,
        project: &str,
        signal: &AtomicUsize,
        current: impl Fn() -> Option<()>,
    ) -> Option<()> {
        if !self.active() {
            return Some(());
        }
        let verify = || current().ok_or_else(conflict);
        self.with_lease(dir, project, signal, &verify, |lease| lease.stop())
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;

    #[test]
    fn external_release_needs_a_valid_journal_without_the_original_or_a_replacement() {
        let (_base, project, _home) = fixture();
        let parent = Directory::hold(&project.dir, false)
            .unwrap()
            .private_child(".internal")
            .unwrap()
            .private_child("lifecycle")
            .unwrap();
        let row = json!({"projectName":"sample","composeProject":"sample","sessionName":"sample--lifecycle","backend":"supervisor","branch":null,"ownershipToken":"initial","cleanupEpoch":"original","updatedAt":"2020-01-01T00:00:00Z","processes":[]});
        parent
            .publish_json("state.json", &json!({"entries":[row]}), 1024 * 1024)
            .unwrap();
        let publish = |rows: Value| {
            let bytes = serde_json::to_vec(&json!({"entries":rows})).unwrap();
            parent.replace(c"state.json", &bytes, || Ok(())).unwrap();
        };
        let controller =
            Controller::for_native(&project.dir, "sample", "sample", None, false).unwrap();
        let released = || controller.released(&project.dir, "sample").is_some();
        assert!(!released());
        let mut replacement = row.clone();
        replacement["cleanupEpoch"] = json!("adopted");
        publish(json!([replacement]));
        assert!(!released());
        let mut other = row.clone();
        other["composeProject"] = json!("other");
        publish(json!([other]));
        assert!(released());
        let idle = Controller::for_native(&project.dir, "sample", "sample", None, false).unwrap();
        let vacant = || idle.vacant(&project.dir, "sample", true).is_some();
        assert!(vacant());
        publish(json!([row]));
        assert!(!vacant());
        publish(Value::Null);
        assert!(!vacant());
        assert!(!released());
        std::fs::remove_file(parent.path().join("state.json")).unwrap();
        assert!(!vacant());
        assert!(idle.vacant(&project.dir, "sample", false).is_some());
        assert!(!released());
    }
}
