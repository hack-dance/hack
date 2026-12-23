//! A direct VM can outlive the CLI that acquired its helpers. Bind a
//! detached worker and a later down request to the instance that they
//! actually observed. No child environment or upstream is part of this
//! record. The holder and per-helper claims keep their existing format.
use super::*;

#[derive(serde::Serialize, PartialEq)]
pub(crate) struct Ownership {
    home: PathBuf,
    holder: String,
    generation: Option<String>,
    operation: Option<String>,
    epoch: Option<String>,
    acquired: Vec<Id>,
}

impl Ownership {
    // This marker survives a VM shutdown. Its inputs contain no environment
    // values or process arguments. Use the same compact JSON tuple and
    // acquisition order in both frontends.
    pub(super) fn mark(&self, run: &str, owner: &str, generation: &str) -> Result<String> {
        use sha2::{Digest, Sha256};
        let ids = self
            .acquired
            .iter()
            .map(|id| (&id.name, id.port))
            .collect::<Vec<_>>();
        let payload = serde_json::to_vec(&(run, owner, &self.holder, generation, &self.epoch, ids))
            .map_err(|_| STATE)?;
        Ok(format!(
            "stopping:direct-v1:{:x}",
            hack_runtime_core::Hex(Sha256::digest(payload))
        ))
    }
    pub(crate) fn pending(&self, run: &str, owner: &str) -> Option<bool> {
        if self.operation.is_none() && self.acquired.is_empty() {
            return Some(false);
        }
        let expected = self.mark(run, owner, self.generation.as_deref()?).ok()?;
        (self.operation.as_deref() == Some(&expected)).then_some(true)
    }
    pub(super) fn resuming_stop(&self, run: &str, owner: &str) -> Result<bool> {
        if self
            .operation
            .as_deref()
            .is_some_and(|s| s.starts_with("stopping:"))
        {
            return self.pending(run, owner).ok_or_else(|| SUPERSEDED.into());
        }
        Ok(false)
    }
    pub(crate) fn session_bound(&self) -> bool {
        self.epoch.is_some()
    }
    pub(super) fn marked(&mut self, generation: Option<String>, operation: String) {
        self.generation = generation;
        self.operation = Some(operation);
    }
}
impl Instance {
    /// An interrupted release retains the exact acquisition ledger. Individual
    /// claim releases are idempotent. Never add targets from edited config.
    fn release_native(
        &self,
        held: &Locked,
        known: &Ownership,
        quiet: bool,
        validate: &dyn Fn() -> Option<()>,
    ) -> Result<()> {
        if self.ownership(held)? != *known
            || !known
                .operation
                .as_deref()
                .is_some_and(|s| s.starts_with("stopping:direct-v1:"))
        {
            return Err(SUPERSEDED.into());
        }
        let mut operation = self.slot(held, "operation")?;
        let mut ledger = self.slot(held, "acquired.json")?;
        validate().ok_or(STATE)?;
        let failed = self.release_checked(known.acquired.clone(), quiet, &|| {
            validate().ok_or(STATE)?;
            operation.valid()?;
            ledger.valid()?;
            if self.ownership(held).ok().as_ref() != Some(known) {
                return Err(STATE);
            }
            Ok(())
        });
        if !failed.is_empty() {
            return Err("Shared helper release incomplete. Retry hack down.".into());
        }
        // With both receipts held, no cooperating starter can replace the
        // session between the final claim release and the acknowledgement.
        if self.ownership(held)? != *known {
            return Err(SUPERSEDED.into());
        }
        validate().ok_or(STATE)?;
        ledger.clear()?;
        operation.clear().map_err(Into::into)
    }
    pub(super) fn ownership(&self, held: &Locked) -> Result<Ownership> {
        self.current()?;
        let state = Ownership {
            home: self.home.clone(),
            holder: self.holder.clone(),
            generation: self.generation.borrow().clone(),
            operation: self.slot(held, "operation")?.text()?.map(str::to_owned),
            epoch: self.slot(held, "session-epoch")?.text()?.map(str::to_owned),
            acquired: acquired(&self.slot(held, "acquired.json")?)?,
        };
        if let Some(start) = self.operation.borrow().as_ref()
            && (state.operation.as_ref() != Some(&start.name)
                || (start.epoch.is_some() && start.epoch != state.epoch))
        {
            return Err(SUPERSEDED.into());
        }
        Ok(state)
    }
}

impl Helpers {
    pub(crate) fn release_native_if(
        &self,
        quiet: bool,
        expected: &Ownership,
        validate: &dyn Fn() -> Option<()>,
    ) -> Result<()> {
        let state = self.0.as_ref().ok_or(STATE)?;
        state.lock(&AtomicUsize::new(0), state.timeout(), |held| {
            state.release_native(held, expected, quiet, validate)
        })
    }

    pub(crate) fn ownership(&self, signal: &AtomicUsize) -> Result<Option<Ownership>> {
        let Some(state) = &self.0 else {
            return Ok(None);
        };
        state
            .lock(signal, LOCK, |held| state.ownership(held))
            .map(Some)
    }

    pub(crate) fn abort_native(
        &self,
        expected: Option<&Ownership>,
        cleanup: impl FnOnce() -> bool,
    ) -> bool {
        // Persistent up.before commands can already be live when a later
        // command or helper fails, before there is an acquisition to undo.
        if self
            .0
            .as_ref()
            .is_some_and(|state| state.operation.borrow().is_none())
        {
            return cleanup();
        }
        self.committed() || self.abort_if(cleanup, true, expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;

    fn instance(home: &Path) -> Helpers {
        Helpers(Some(Box::new(Instance {
            home: home.into(),
            holder: "lab".into(),
            config: Vec::new(),
            operation: RefCell::new(None),
            generation: RefCell::new(None),
            keep: Cell::new(false),
        })))
    }

    #[test]
    fn a_direct_marker_is_bound_to_the_run_and_the_ordered_ledger() {
        let mut record = Ownership {
            home: "/unused".into(),
            holder: "lab".into(),
            generation: Some("generation".into()),
            operation: None,
            epoch: Some("session".into()),
            acquired: vec![
                Id {
                    name: "tools".into(),
                    port: 8000,
                },
                Id {
                    name: "preview".into(),
                    port: 1234,
                },
            ],
        };
        assert_eq!(record.pending("run", "owner"), None);
        let mark = record.mark("run", "owner", "generation").unwrap();
        assert_eq!(
            mark,
            "stopping:direct-v1:629088847356c4c2d99b6e9d86a0388bc295756c4c4cc9fff28e38ed92123a03"
        );
        record.operation = Some(mark);
        assert_eq!(record.pending("run", "owner"), Some(true));
        assert_eq!(record.pending("other", "owner"), None);
        assert_eq!(record.pending("run", "other"), None);
        record.acquired.reverse();
        assert_eq!(record.pending("run", "owner"), None);
        record.acquired.reverse();
        record.epoch = None;
        assert_eq!(record.pending("run", "owner"), None);
        record.epoch = Some("session".into());
        record.generation = Some("replacement".into());
        assert_eq!(record.pending("run", "owner"), None);
        record.operation = None;
        record.acquired.clear();
        assert_eq!(record.pending("run", "owner"), Some(false));
    }

    #[test]
    fn a_partial_helper_release_retains_the_ledger_and_never_acquires_another_claim() {
        let (_base, project, home) = fixture();
        let signal = AtomicUsize::new(0);
        let holder = instance(&home);
        holder
            .start(&project.root, &BTreeMap::new(), &signal, true)
            .unwrap();
        holder.session(&signal).unwrap();
        let state = holder.0.as_ref().unwrap();
        let ids = [
            Id {
                name: "first".into(),
                port: 37018,
            },
            Id {
                name: "second".into(),
                port: 37019,
            },
        ];
        state
            .lock(&signal, LOCK, |held| {
                state
                    .slot(held, "acquired.json")?
                    .json(&ids)
                    .map_err(Into::into)
            })
            .unwrap();
        let mut known = holder.ownership(&signal).unwrap().unwrap();
        holder
            .begin_stop(&signal, Some((&mut known, "run", "owner")))
            .unwrap();
        let claims=ids.iter().map(|id|{
            let dir=saved_dir(&home,&format!("{}-{}",id.name,id.port)).unwrap();
            let claim=dir.path().join(format!("{}.claim.json",id.name));
            let doc=serde_json::json!({"version":1,"helper":id.name,"port":id.port,"ownership":"adopted","holders":["lab"]});
            dir.publish_json(claim.file_name().unwrap().to_str().unwrap(),&doc,8192).unwrap();
            claim
        }).collect::<Vec<_>>();
        let changed = home.join("conflicting-link");
        std::fs::hard_link(&claims[0], &changed).unwrap();
        assert!(holder.release_native_if(true, &known, &|| None).is_err());
        assert!(claims.iter().all(|p| p.exists()));
        assert!(
            holder
                .release_native_if(true, &known, &|| Some(()))
                .is_err()
        );
        assert!(claims[0].is_file() && !claims[1].exists());
        std::fs::remove_file(changed).unwrap();
        let retry = instance(&home);
        let reader = retry.0.as_ref().unwrap();
        reader.generation.replace(known.generation.clone());
        let receipt = retry.ownership(&signal).unwrap().unwrap();
        assert_eq!(receipt.pending("run", "owner"), Some(true));
        assert!(known == receipt);
        retry
            .release_native_if(true, &receipt, &|| Some(()))
            .unwrap();
        assert!(!claims[0].exists());
        assert!(
            retry
                .release_native_if(true, &receipt, &|| Some(()))
                .is_err()
        );
        assert_eq!(
            retry
                .ownership(&signal)
                .unwrap()
                .unwrap()
                .pending("run", "owner"),
            Some(false)
        );
    }
    #[test]
    fn a_worker_cannot_mark_a_newer_operation_or_session_stopping() {
        for field in [
            "operation",
            "session-epoch",
            "shutdown-generation",
            "acquired.json",
            "none",
        ] {
            let (_base, project, home) = fixture();
            let signal = AtomicUsize::new(0);
            let launcher = instance(&home);
            let worker = instance(&home);
            launcher
                .start(&project.root, &BTreeMap::new(), &signal, true)
                .unwrap();
            launcher.session(&signal).unwrap();
            let receipt = launcher.ownership(&signal).unwrap().unwrap();
            assert!(worker.ownership(&signal).unwrap() == Some(receipt));
            let mut observed = worker.ownership(&signal).unwrap().unwrap();
            let state = worker.0.as_ref().unwrap();
            if field != "none" {
                state
                    .lock(&signal, LOCK, |held| {
                        let mut slot = state.slot(held, field)?;
                        match field {
                            "acquired.json" => slot.json(&[Id {
                                name: "later".into(),
                                port: 3000,
                            }])?,
                            _ => slot.write("newer")?,
                        }
                        Ok(())
                    })
                    .unwrap();
            }
            let result = worker.begin_stop(&signal, Some((&mut observed, "run", "owner")));
            if field == "none" {
                result.unwrap();
                assert!(launcher.superseded());
                worker
                    .release_native_if(true, &observed, &|| Some(()))
                    .unwrap();
            } else {
                assert!(result.is_err(), "{field}");
                let op = store::stamp(&home.join("shared-helpers"), "lab", "operation")
                    .unwrap()
                    .unwrap();
                assert!(!op.starts_with("stopping:"));
            }
        }
    }
    #[test]
    fn helper_release_is_conditional_even_after_marking_stopping() {
        for field in [
            "operation",
            "session-epoch",
            "shutdown-generation",
            "acquired.json",
            "none",
        ] {
            let (_base, project, home) = fixture();
            let signal = AtomicUsize::new(0);
            let owner = instance(&home);
            owner
                .start(&project.root, &BTreeMap::new(), &signal, true)
                .unwrap();
            owner.session(&signal).unwrap();
            let mut known = owner.ownership(&signal).unwrap().unwrap();
            owner
                .begin_stop(&signal, Some((&mut known, "run", "owner")))
                .unwrap();
            let state = owner.0.as_ref().unwrap();
            if field != "none" {
                state
                    .lock(&signal, LOCK, |held| {
                        let mut slot = state.slot(held, field)?;
                        match field {
                            "operation" => slot.write("stopping:replacement")?,
                            "acquired.json" => slot.json(&[Id {
                                name: "replacement".into(),
                                port: 32510,
                            }])?,
                            _ => slot.write("replacement")?,
                        };
                        Ok(())
                    })
                    .unwrap();
            }
            let result = owner.release_native_if(true, &known, &|| Some(()));
            if field == "none" {
                result.unwrap();
            } else {
                assert!(result.is_err(), "{field}");
                let op = store::stamp(&home.join("shared-helpers"), "lab", "operation")
                    .unwrap()
                    .unwrap();
                assert!(op.starts_with("stopping:"));
            }
        }
    }

    #[test]
    fn a_replaced_ledger_cannot_be_rolled_back() {
        let (_base, project, home) = fixture();
        let signal = AtomicUsize::new(0);
        let owner = instance(&home);
        owner
            .start(&project.root, &BTreeMap::new(), &signal, true)
            .unwrap();
        let known = owner.ownership(&signal).unwrap().unwrap();
        let state = owner.0.as_ref().unwrap();
        state
            .lock(&signal, LOCK, |held| {
                state.slot(held, "acquired.json")?.json(&[Id {
                    name: "later".into(),
                    port: 32510,
                }])?;
                Ok(())
            })
            .unwrap();
        assert!(!owner.abort_native(Some(&known), || panic!("replacement session")));
        assert!(
            store::stamp(&home.join("shared-helpers"), "lab", "operation")
                .unwrap()
                .is_some()
        );
    }
    #[test]
    fn retaining_compose_helpers_only_retires_the_original_session() {
        for replaced in [false, true] {
            let (_base, project, home) = fixture();
            let signal = AtomicUsize::new(0);
            let owner = instance(&home);
            owner
                .start(&project.root, &BTreeMap::new(), &signal, true)
                .unwrap();
            owner.session(&signal).unwrap();
            owner.keep();
            if replaced {
                let next = instance(&home);
                next.start(&project.root, &BTreeMap::new(), &signal, true)
                    .unwrap();
                next.session(&signal).unwrap();
                assert!(owner.ownership(&signal).is_err());
            }
            let observer = instance(&home);
            let before = observer.ownership(&signal).unwrap().unwrap();
            let mut called = false;
            assert!(owner.abort(
                || {
                    called = true;
                    true
                },
                true,
            ));
            assert_eq!(called, !replaced);
            assert!(observer.ownership(&signal).unwrap() == Some(before));
        }
    }

    #[test]
    fn a_failed_before_hook_still_retires_its_host_session_without_an_operation() {
        let (_base, _project, home) = fixture();
        let helpers = instance(&home);
        let mut called = false;
        assert!(!helpers.abort_native(None, || {
            called = true;
            false
        }));
        assert!(called);
    }
}
