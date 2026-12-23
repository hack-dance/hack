use super::super::{Container, Endpoint, Inspection, Network, Observation, Purpose, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn container() -> Container {
    Container {
        service: "retry".into(),
        status: "running".into(),
        exit_code: 0,
        health: None,
        oneoff: false,
        previous: false,
        name: "demo-retry-1".into(),
        id: "a".repeat(64),
        endpoints: BTreeMap::from([(
            "demo_default".into(),
            Endpoint {
                id: Some("b".repeat(64)),
                aliases: Some(vec!["demo-retry-1".into(), "retry".into()]),
            },
        )]),
    }
}

fn scan(c: Container, entries: Value, retry: bool) -> Result<Observation> {
    let services = if retry {
        BTreeSet::from(["retry".into()])
    } else {
        BTreeSet::new()
    };
    let row = json!({"name":"demo_default","id":"b".repeat(64),"containers":entries});
    let net = Network::observe(&row, std::slice::from_ref(&c), "demo", &services)?;
    c.check_endpoint(
        &c.endpoints["demo_default"],
        Some(&net),
        &[],
        Purpose::Strict,
    )?;
    Ok(Observation {
        containers: vec![c],
        networks: BTreeMap::from([("demo_default".into(), net)]),
        volumes: BTreeMap::new(),
    })
}

fn placeholder() -> Value {
    json!({"ep-sandbox":{"Name":"demo-retry-1"}})
}

#[track_caller]
fn observe(c: Container, entries: Value) -> Observation {
    scan(c, entries, true).unwrap_or_else(|_| panic!("valid restart scan refused"))
}

#[test]
fn either_scan_can_straddle_a_restart_but_both_need_membership_to_settle() {
    let present = || observe(container(), json!({(container().id):{}}));
    for absent in [json!({}), placeholder()] {
        let mut c = container();
        c.status = "restarting".into();
        let gap = observe(c, absent.clone());
        assert!(matches!(gap.confirm(present()), Ok(Inspection::Restarting)));
        assert!(matches!(
            present().confirm(observe(container(), absent)),
            Ok(Inspection::Transient)
        ));
    }
    let gap = observe(container(), json!({}));
    assert!(matches!(
        gap.confirm(observe(container(), json!({}))),
        Ok(Inspection::Transient)
    ));
    assert!(matches!(
        present().confirm(present()),
        Ok(Inspection::Settled(_))
    ));
}

#[test]
fn a_second_scan_placeholder_needs_confirmation_even_in_restart_backoff() {
    let restarting = |entries| {
        let mut c = container();
        c.status = "restarting".into();
        observe(c, entries)
    };
    let gap = restarting(json!({}));
    assert!(matches!(
        gap.confirm(restarting(json!({}))),
        Ok(Inspection::Restarting)
    ));
    assert!(matches!(
        gap.confirm(restarting(placeholder())),
        Ok(Inspection::Transient)
    ));
    assert!(Inspection::Transient.settled().is_err());
    assert!(Inspection::Restarting.settled().is_err());
}

#[test]
fn only_a_selected_current_live_retry_can_wait_and_aliases_and_network_stay_bound() {
    assert!(scan(container(), json!({}), false).is_err());
    assert!(scan(container(), placeholder(), false).is_err());
    for change in [
        (|c: &mut Container| c.oneoff = true) as fn(&mut Container),
        |c| c.previous = true,
        |c| c.status = "paused".into(),
        |c| c.service = "other".into(),
        |c| c.name = "other".into(),
        |c| c.endpoints.get_mut("demo_default").unwrap().id = Some("c".repeat(64)),
        |c| c.endpoints.get_mut("demo_default").unwrap().aliases = None,
    ] {
        let mut c = container();
        change(&mut c);
        assert!(scan(c, json!({}), true).is_err());
    }
}

#[test]
fn placeholders_cannot_mask_foreign_members_or_persist() {
    for invalid in [
        json!({("d".repeat(64)): {}}),
        json!({"other": {"Name":"demo-retry-1"}}),
        json!({"ep-a": {"Name":"foreign"}}),
        json!({"ep-a": {}}),
        json!({"ep-a":{"Name":"demo-retry-1"},"ep-b":{"Name":"demo-retry-1"}}),
        json!({(container().id):{}, "ep-a":{"Name":"demo-retry-1"}}),
    ] {
        assert!(scan(container(), invalid, true).is_err());
    }
    let pending = || observe(container(), placeholder());
    assert!(pending().confirm(pending()).is_err());
    let mut stopped = container();
    stopped.status = "exited".into();
    let absent = observe(stopped, json!({}));
    assert!(absent.confirm(pending()).is_err());
    assert!(
        absent
            .confirm(observe(container(), json!({(container().id):{}})))
            .is_err()
    );
}
