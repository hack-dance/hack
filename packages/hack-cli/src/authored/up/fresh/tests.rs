use super::*;
use crate::authored::tests::{Store, parse};
use serde_json::json;

#[test]
fn live_status_must_be_for_every_selected_member_of_the_same_review() {
    let store = Store::new();
    let receipt = &store.wire["record"]["receipt"];
    let ready: Receipt = serde_json::from_value(receipt.clone()).unwrap();
    let run = "a".repeat(32);
    let current = store.reply(json!({"outcome":"status","snapshot":{
        "receipt":receipt,"observations":{"web":{"state":"running","health":"none"}}
    }}));
    goals(current.clone(), &run, &ready).unwrap();
    for pointer in [
        "/run",
        "/review",
        "/result/snapshot/receipt/owner",
        "/result/snapshot/receipt/resources/container:web/id",
    ] {
        let mut changed = current.clone();
        *changed.pointer_mut(pointer).unwrap() = json!("d".repeat(64));
        assert!(goals(changed, &run, &ready).is_none());
    }
    for observations in [
        json!({}),
        json!({"web":null}),
        json!({"web":{"state":"running","health":"unhealthy"}}),
        json!({"web":{"state":"exited","code":1}}),
        json!({"other":null,"web":{"state":"running","health":"healthy"}}),
    ] {
        let mut changed = current.clone();
        changed["result"]["snapshot"]["observations"] = observations;
        assert!(goals(changed, &run, &ready).is_none());
    }
    let cmd = parse(&["up", "--json"]);
    let report::Answer::Json(result) = report::started(
        &cmd,
        "sample",
        Instant::now(),
        &ready,
        None,
        &AtomicUsize::new(0),
    ) else {
        panic!()
    };
    let data = serde_json::to_value(result).unwrap();
    assert!(data.get("alreadyRunning").is_none());
    assert!(data.get("routes").is_none());
    assert_eq!(data["services"]["started"], json!(["web"]));
}

#[test]
fn a_handoff_requires_the_exact_next_message_and_a_connected_launcher() {
    let signal = AtomicUsize::new(0);
    let (mut sender, reader) = UnixStream::pair().unwrap();
    let by = Instant::now() + Duration::from_secs(1);
    assert!(waiting(&reader));
    sender.write_all(b"G").unwrap();
    assert!(!waiting(&reader));
    receive(&reader, b'G', by, &signal).unwrap();
    sender.write_all(b"K").unwrap();
    assert!(receive(&reader, b'R', by, &signal).is_none());
    sender.shutdown(std::net::Shutdown::Write).unwrap();
    drop(sender);
    assert!(!waiting(&reader));
    assert!(receive(&reader, b'K', by, &signal).is_none());
    let (_connected, reader) = UnixStream::pair().unwrap();
    signal.store(libc::SIGTERM as usize, Ordering::Relaxed);
    assert!(receive(&reader, b'P', by, &signal).is_none());
}

#[test]
fn a_worker_exit_does_not_erase_a_complete_buffered_reply() {
    let signal = AtomicUsize::new(0);
    let (mut writer, reader) = UnixStream::pair().unwrap();
    let by = Instant::now() + Duration::from_secs(1);
    writer.write_all(b"RA").unwrap();
    drop(writer);
    assert!(!waiting(&reader));
    receive(&reader, b'R', by, &signal).unwrap();
    receive(&reader, b'A', by, &signal).unwrap();
    assert!(next(&reader, by, &signal).is_none());
    let (_writer, reader) = UnixStream::pair().unwrap();
    assert!(next(&reader, Instant::now() + Duration::from_millis(5), &signal).is_none());
    assert!(waiting(&reader));
}

#[test]
fn detached_route_output_is_shared_by_up_and_restart() {
    let store = Store::new();
    let ready: Receipt = serde_json::from_value(store.wire["record"]["receipt"].clone()).unwrap();
    let signal = AtomicUsize::new(0);
    let url = "https://app.localhost:18443";
    for action in ["up", "restart"] {
        let answer = |flag| {
            report::started(
                &parse(&[action, flag]),
                "sample",
                Instant::now(),
                &ready,
                Some(url),
                &signal,
            )
        };
        let report::Answer::Json(data) = answer("--json") else {
            panic!()
        };
        let value = serde_json::to_value(data).unwrap();
        assert_eq!(
            value["routes"],
            json!([{"url":url,"host":"app.localhost","service":null,"serving":true,"dns":"resolves"}])
        );
        let report::Answer::Text(text) = answer(if action == "restart" {
            "--no-interactive"
        } else {
            "-d"
        }) else {
            panic!()
        };
        assert!(text.starts_with(&format!("{url}  ")));
        assert!(text.ends_with(&format!("\n  {url}  serving · dns: resolves")));
    }
}
