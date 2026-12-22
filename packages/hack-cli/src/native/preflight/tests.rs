use super::*;
use serde_json::json;

#[test]
fn project_and_service_failures_have_different_granularity() {
    let base = Path::new("/project");
    let dir = base.join(".hack");
    let doc = json!({"services":{"web":{"image":"app","platform":"linux/amd64","build":{"network":"host"}},"db":{"build":{"platforms":[]},"platform":"linux/amd64"}},"volumes":{"one":{"external":true},"two":{"external":{"name":"other"}}}});
    let policy = Policy {
        builds: true,
        ..Policy::default()
    };
    // One external volume feature, one build feature, two build form
    // findings and two foreign platforms.
    assert_eq!(services::blockers(&doc, base, &dir, &policy).len(), 6);
    let doc = json!({"services":{"app":{"build":{"context":"..","args":["PORT=8080"]},"labels":{"com.docker.compose.project":"ignored","caddy":"test"}}},"networks":{"hack-dev":{"external":true}}});
    assert_eq!(services::blockers(&doc, base, &dir, &policy).len(), 0);
    assert_eq!(
        services::blockers(&doc, base, &dir, &Policy::default()).len(),
        2
    );
}
#[test]
fn explicit_probe_start_interval_is_optional_and_bounded() {
    let mut value = json!({"path":"/","port":80,"interval_ms":100,"timeout_ms":200,"retries":3,"start_period_ms":0});
    assert!(probe(&value));
    value["start_interval_ms"] = json!(100);
    assert!(probe(&value));
    value["start_interval_ms"] = json!(101);
    assert!(!probe(&value));
    value["extra"] = Value::Null;
    value["start_interval_ms"] = json!(50);
    assert!(!probe(&value));
}

#[test]
#[ignore = "run tests/e2e/rust-cli-native-preflight.sh with the pinned Bun"]
fn compare_file_checks() {
    let dir =
        std::path::PathBuf::from(env::var_os("HACK_TEST_PREFLIGHT_CASES").expect("case directory"));
    let input = settings::read_regular(&dir.join("matrix.json"), 1024 * 1024).unwrap();
    type Case = (String, Option<usize>, Option<usize>, Option<usize>);
    let matrix: Vec<Case> = serde_json::from_slice(&input).unwrap();
    let mut failures = 0;
    assert!(!matrix.is_empty());
    for (name, b, w, c) in matrix {
        assert!(word(&name));
        let root = dir.join(&name);
        let actual = match inspect(&root, &root.join(".hack")) {
            Some(Assessment::Compose(counts)) => (
                Some(counts.blockers),
                Some(counts.warnings),
                Some(counts.consent),
            ),
            Some(Assessment::OtherInput) => (None, None, None),
            None => {
                eprintln!("transfer: {name}");
                failures += 1;
                continue;
            }
        };
        if actual != (b, w, c) {
            eprintln!("mismatch: {name}: {actual:?} expected {b:?} {w:?} {c:?}");
            failures += 1;
        }
    }
    assert_eq!(failures, 0);
}
