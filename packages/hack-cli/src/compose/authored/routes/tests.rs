use super::*;
use crate::compose::client::PROTOCOL;
use serde_json::{Value, json};
use std::collections::VecDeque;

fn formats() -> &'static Formats {
    &PROTOCOL.authored_routes
}
struct Fake {
    answers: VecDeque<Option<String>>,
    calls: Vec<Vec<String>>,
}

impl Fake {
    fn new(answers: impl IntoIterator<Item = Option<String>>) -> Self {
        Self {
            answers: answers.into_iter().collect(),
            calls: Vec::new(),
        }
    }
}
impl Probe for Fake {
    fn capture(&mut self, args: &[&str]) -> Result<Option<Vec<u8>>> {
        self.calls
            .push(args.iter().map(ToString::to_string).collect());
        Ok(self
            .answers
            .pop_front()
            .expect("unexpected engine read")
            .map(String::into_bytes))
    }
}

const TARGET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NETWORK: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PROXY: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn routes<'a>(sites: &'a [Site], names: &'a [String]) -> Routes<'a> {
    Routes {
        project: "app",
        owner: "owner",
        workloads: Workloads::Current("active"),
        network: NETWORK,
        proxy: PROXY,
        ip: "10.0.0.2",
        names,
        sites,
    }
}
fn row() -> Value {
    json!({"id":TARGET,"owner":null,"project":null,"instance":null,"generation":null,
        "sites":["https://other.test",null]})
}
fn check_inventory(value: &Value) -> bool {
    let mut fake = Fake::new(
        [json!(TARGET).to_string(), value.to_string()]
            .into_iter()
            .cycle()
            .take(4)
            .map(Some),
    );
    routes(&[], &["a.site.test".to_owned()])
        .inventory(&mut fake, formats())
        .is_ok()
}

#[test]
fn require_whole_rows_and_compare_all_advertised_hosts() {
    assert!(check_inventory(&row()));
    for bad in [
        json!([null, null]),
        json!([]),
        json!(["ok.test"]),
        json!([42, null]),
        json!(["https://unrelated.test, HTTP://A.site.test:80", null]),
        json!(["*.site.test", null]),
        json!([":443", null]),
        json!(["https://a.site.test/path", null]),
        json!(["https://me@other.test", null]),
    ] {
        let mut r = row();
        r["sites"] = bad;
        assert!(!check_inventory(&r));
    }
    for bad in ["id", "instance", "owner", "generation", "project", "sites"] {
        let mut r = row();
        r.as_object_mut().unwrap().remove(bad);
        assert!(!check_inventory(&r));
    }
    let mut owned = json!({"id":TARGET,"project":"app","instance":"app","owner":"owner","generation":"active","sites":["a.site.test",null]});
    assert!(check_inventory(&owned));
    for bad in ["project", "instance", "owner", "generation", "id"] {
        let mut r = owned.clone();
        r[bad] = json!("changed");
        assert!(!check_inventory(&r));
    }
    owned["extra"] = Value::Null;
    assert!(!check_inventory(&owned));
}

#[test]
fn retirement_requires_absence_even_without_advertising_labels() {
    let names = ["a.site.test".to_owned()];
    let mut check = routes(&[], &names);
    let inactive = json!({"id":TARGET,"project":"app","instance":"app","owner":"owner","generation":"prior","sites":[null]});
    let probe = || {
        Fake::new(
            [json!(TARGET).to_string(), inactive.to_string()]
                .into_iter()
                .cycle()
                .take(4)
                .map(Some),
        )
    };
    assert!(check.inventory(&mut probe(), formats()).is_ok());
    check.workloads = Workloads::Absent;
    assert!(check.inventory(&mut probe(), formats()).is_err());
}

#[test]
fn inspect_restarts_only_when_a_listed_id_vanished() {
    let listed = Some(json!(TARGET).to_string());
    let fresh = Some(json!(PROXY).to_string());
    let mut replacement = row();
    replacement["id"] = json!(PROXY);
    let pass = Some(replacement.to_string());
    let mut fake = Fake::new([
        listed.clone(),
        None,
        fresh.clone(),
        pass.clone(),
        fresh.clone(),
        pass,
    ]);
    let check = routes(&[], &[]);
    assert!(check.inventory(&mut fake, formats()).is_ok());
    assert!(fake.answers.is_empty());
    assert_eq!(fake.calls[3][4], PROXY);
    let mut fake = Fake::new([listed.clone(), None, listed.clone()]);
    assert!(check.inventory(&mut fake, formats()).is_err());
    let mut fake = Fake::new([listed.clone(), Some("{}".to_owned())]);
    assert!(check.inventory(&mut fake, formats()).is_err());
    let mut fake = Fake::new([listed, None, fresh, None].into_iter().cycle().take(17));
    assert!(check.inventory(&mut fake, formats()).is_err());
    assert!(fake.answers.is_empty());
}

#[test]
fn no_route_labels_on_exact_oneoff() {
    let allowed = json!({"id":TARGET,"routeLabels":[null]});
    for value in [
        &allowed,
        &json!({"id":PROXY,"routeLabels":[null]}),
        &json!({"id":TARGET,"routeLabels":[]}),
        &json!({"id":TARGET,"routeLabels":["caddy_0.tls",null]}),
        &json!({"id":TARGET,"routeLabels":[null],"extra":null}),
    ] {
        let mut fake = Fake::new([Some(value.to_string())]);
        assert_eq!(
            traffic::unexposed(&mut fake, formats(), TARGET).is_ok(),
            *value == allowed
        );
        assert_eq!(fake.calls[0][4], TARGET);
        assert!(fake.calls[0][3].contains("routeLabels"));
    }
}

fn observations() -> Vec<String> {
    let proxy = json!({"id":PROXY,"project":"hack-dev-proxy","service":"caddy","running":true,"network":NETWORK,"ip":"10.0.0.2"});
    let endpoint = json!({"id":TARGET,"project":"app","instance":"app","owner":"owner","service":"web","oneoff":"False","running":true,"network":NETWORK,"ip":"10.0.0.3","generation":"active"});
    let config = json!({"web":{"listen":[":443"], "routes":[{"match":[{"host":["a.site.test"]}],"terminal":true,"handle":[
        {"handler":"reverse_proxy","upstreams":[{"dial":"10.0.0.3:8080"}]}
    ]}]}});
    vec![
        json!({"name":"hack-dev","id":NETWORK}).to_string(),
        json!(PROXY).to_string(),
        proxy.to_string(),
        json!(TARGET).to_string(),
        endpoint.to_string(),
        format!("{config}\n200"),
        "404".to_owned(),
        format!("{config}\n200"),
    ]
}
#[test]
fn proxy_checks_coverage_tls_and_late_target_replacement() {
    let names = ["a.site.test".to_owned(), "retired.site.test".to_owned()];
    let sites = [Site {
        service: "web".into(),
        protocol: "http".into(),
        port: 8080,
        origins: vec!["https://a.site.test".into()],
        hostnames: vec![names[0].clone()],
    }];
    let routes = routes(&sites, &names);
    let proof = observations();
    let mut valid = Fake::new(proof.iter().cycle().take(16).cloned().map(Some));
    assert!(matches!(routes.active(&mut valid, formats()), Ok(true)));
    assert!(valid.answers.is_empty());
    assert_eq!(valid.calls[6][1], PROXY);
    assert!(
        valid.calls[6]
            .iter()
            .any(|a| a == "a.site.test:443:127.0.0.1")
    );
    assert!(valid.calls[6].iter().any(|a| a == "--head"));
    for (index, before, after) in [
        (0, "hack-dev", "other"),
        (1, PROXY, NETWORK),
        (2, "10.0.0.2", "10.0.0.9"),
        (3, TARGET, NETWORK),
        (4, "active", "retired"),
        (4, "10.0.0.3", "10.0.0.7"),
        (4, "False", "True"),
        (5, "200", "302"),
        (6, "404", "000"),
        (7, "8080", "8000"),
        (7, "a.site.test", "*.site.test"),
    ] {
        let mut changed = proof.clone();
        changed[index] = changed[index].replace(before, after);
        let mut fake = Fake::new(proof.iter().chain(&changed).cloned().map(Some));
        assert!(!matches!(routes.active(&mut fake, formats()), Ok(true)));
    }
}
