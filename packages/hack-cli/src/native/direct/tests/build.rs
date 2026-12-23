//! Exercise capability negotiation across the actual subprocess boundary.
//! The runtime here is a deterministic protocol peer, not an image builder.
use super::super::{
    state::Admission,
    submit::{Launch, Start},
};
use super::*;
use hack_runtime_core::Candidate;

const PEER: &str = r#"
    cd "$2"
    mode=$(cat mode)
    name=$5
    cat > request
    if test "$name" = check && ! grep -q '"builds":' request; then name=probe; fi
    echo "$name" >> calls
    mv request "request-$name"
    case "$name:$mode" in
        probe:legacy) echo '{"eligible":false}' ;;
        probe:late) echo '# late' >> ../project/.hack/docker-compose.yml; echo '{"eligible":false}' ;;
        probe:unexpected) echo '{"eligible":true}' ;;
        probe:negative) echo '{"eligible":false,"oci_builds":false}' ;;
        probe:null) echo '{"eligible":false,"oci_builds":null}' ;;
        probe:invalid) echo '{"eligible":false,"oci_builds":"yes"}' ;;
        probe:*) echo '{"eligible":false,"oci_builds":true}' ;;
        check:refuse) echo '{"eligible":false}' ;;
        check:lost) echo '{' ;;
        check:*) echo '{"eligible":true}' ;;
        enroll:*) echo '{"enrolled":true}' ;;
        up:*) cat boot ;;
        restart:*) echo '{' ;;
        *) exit 7 ;;
    esac"#;

fn exercise(mode: &str, calls: &[&str]) {
    let (_base, p, h) = fixture();
    review::tests::example(&p);
    let file = p.dir.join("docker-compose.yml");
    let contents = fs::read_to_string(&file)
        .unwrap()
        .replace("image: nginx:1.27-alpine", "build: ../site");
    fs::write(file, contents).unwrap();
    fs::create_dir(p.root.join("site")).unwrap();
    fs::write(p.root.join("site/Dockerfile"), b"FROM nginx:1.27-alpine\n").unwrap();
    fs::write(h.join("mode"), mode).unwrap();
    let path = respond(&h, PEER);
    let candidate = Candidate::discover_installed(&h).unwrap();
    let signal = AtomicUsize::new(0);
    let client = Client {
        project: &p,
        branch: None,
        home: &h,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let launch = Launch {
        candidate: &candidate,
        options: review::tests::options(&p, h.parent().unwrap()),
        timeout_ms: 600_000,
        shared_source: true,
        tag_mode: Some("offline"),
    };
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let lock = store.acquire().unwrap();
    // Creating .internal affects the source inventory. Acquire it before review.
    let review = launch.review(&client).unwrap();
    let start = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    let mut published = 0;
    let result = start.bind_after(&mut store, true, || {
        published += 1;
        Some(true)
    });
    let request = |op: &str| -> Value {
        serde_json::from_slice(&fs::read(h.join(format!("request-{op}"))).unwrap()).unwrap()
    };
    match mode {
        "ok" => {
            let Some(Admission::Fresh(run)) = result else {
                panic!("expected fresh ownership")
            };
            let owner = crate::saved::direct::Lifetime::begin(&store, &run).unwrap();
            let mut ready = view();
            ready["services"] = json!(["web"]);
            ready["completed"] = json!([]);
            ready["containers"].as_array_mut().unwrap().truncate(1);
            ready["plan"] = json!(review.id);
            fs::write(h.join("boot"), ready.to_string()).unwrap();
            let (run, status) = start.boot(&mut store, &run, &owner).unwrap();
            assert!(status.ready());
            assert!(start.start(&store, &run, true).is_none());
        }
        "legacy" | "refuse" => assert!(matches!(result, Some(Admission::Pool))),
        _ => assert!(result.is_none()),
    }
    assert_eq!(published, usize::from(mode == "ok"));
    assert_eq!(store.run().is_some(), mode == "ok");
    assert_eq!(
        fs::read_to_string(h.join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        calls
    );
    let probe = request("probe");
    assert!(probe["input"].get("builds").is_none());
    for &op in &calls[1..] {
        let call = request(op);
        for key in ["plan", "original", "profiles", "environment"] {
            assert_eq!(call["input"][key], probe["input"][key]);
        }
        assert_eq!(
            call["input"]["builds"],
            json!({
                "web":{"context":"site","dockerfile":"Dockerfile","target":null,"args":{},"policy":"missing"}
            })
        );
    }
}

#[test]
fn only_an_explicit_negative_on_current_inputs_can_return_to_pool_selection() {
    for mode in [
        "legacy",
        "unexpected",
        "negative",
        "null",
        "invalid",
        "late",
    ] {
        exercise(mode, &["probe"]);
    }
    for mode in ["refuse", "lost"] {
        exercise(mode, &["probe", "check"]);
    }
}

#[test]
fn all_effects_receive_the_same_build_map_and_an_uncertain_restart_is_not_replayed() {
    exercise("ok", &["probe", "check", "enroll", "up", "restart"]);
}
