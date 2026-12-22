use super::*;

fn sample() -> (Value, Value, String) {
    let project = "example";
    let owner = "1".repeat(32);
    let generation = "2".repeat(32);
    let identity = json!({"composeProject":project,"ownerToken":owner});
    let anchor = json!({"dev":7,"ino":11,"hash":"a".repeat(64)});
    let origin = "https://app.dev.test";
    let alias = "https://app.oauth.test";
    let network = json!({"io.hack.native-config.version":"1","io.hack.native-config.owner":owner,"io.hack.native-config.instance":project});
    let mut labels = network.clone();
    labels["io.hack.native-config.generation"] = json!(generation);
    labels["io.hack.native-config.workload"] = json!("service");
    labels["caddy_0"] = json!(format!("{origin}, {alias}"));
    labels["caddy_0.tls"] = json!("internal");
    labels["caddy_0.reverse_proxy"] = json!("{{upstreams http 3000}}");
    labels["caddy_ingress_network"] = json!("hack-dev");
    let names = json!(["app.dev.test", "app.oauth.test"]);
    let doc = json!({
        "name":project,"services":{"web":{"labels":labels,"networks":["default","ingress"]}},
        "networks":{"default":{"labels":network},"ingress":{"name":"hack-dev","external":true}},
        "x-hack-native-routing":{
            "version":1,"binding":{"engineId":"engine:1","networkId":"a".repeat(64),"proxyId":"b".repeat(64),"proxyIp":"172.23.1.1"},
            "reference":{"generationIdentity":generation,"attemptId":"3".repeat(32),"intent":anchor,"reservation":anchor},
            "hostnames":names,"routes":[{"service":"web","port":3000,"protocol":"http","hostnames":names,"origins":[origin,alias]}],
            "resolution":{
                "domain":"dev.test","domain_origin":"project","project_origin":origin,"open_origin":origin,
                "aliases":{"oauth":alias},"oauth_alias":"oauth","open_preference":"dev","open_preference_origin":"project",
                "routes":{"app":{"service":"web","port":3000,"protocol":"http","origin":origin,"aliases":{"oauth":alias}}}
            }
        }
    });
    (doc, identity, generation)
}

#[test]
fn explicit_auto_overrides_a_saved_dev_preference_but_only_with_a_declared_alias() {
    let (mut doc, id, generation) = sample();
    let route = read(doc.clone(), &id, &generation).unwrap().unwrap();
    for target in ["", "www", "app"] {
        assert_eq!(
            route.select(target, None).ok(),
            Some("https://app.dev.test")
        );
        assert_eq!(
            route.select(target, Some("auto")).ok(),
            Some("https://app.oauth.test")
        );
        assert_eq!(
            route.select(target, Some("alias")).ok(),
            Some("https://app.oauth.test")
        );
    }
    assert!(matches!(
        route.select("web", None),
        Err(OpenError::Unsupported)
    ));
    assert!(matches!(
        route.select("web", Some("invalid")),
        Err(OpenError::Preference)
    ));
    doc["x-hack-native-routing"]["resolution"]["aliases"]["oauth"] =
        json!("https://different.test");
    let route = read(doc, &id, &generation).unwrap().unwrap();
    assert!(matches!(
        route.select("", Some("alias")),
        Err(OpenError::Unsupported)
    ));
}

#[test]
fn disagreeing_claims_sites_labels_and_workload_owners_never_yield_a_url() {
    let (doc, id, generation) = sample();
    for (field, value) in [
        ("/services/web/labels/caddy_0", json!("https://other.test")),
        (
            "/services/web/labels/caddy_0.reverse_proxy",
            json!("{{upstreams http 42}}"),
        ),
        ("/services/web/labels/caddy_0.tls", json!("off")),
        (
            "/services/web/labels/io.hack.native-config.owner",
            json!("4".repeat(32)),
        ),
        (
            "/services/web/labels/io.hack.native-config.workload",
            json!("job"),
        ),
        ("/services/web/networks", json!(["default"])),
        (
            "/services/web/networks",
            json!({"default":{},"ingress":{"aliases":["other"]}}),
        ),
        ("/networks/ingress/name", json!("other")),
        (
            "/x-hack-native-routing/resolution/open_origin",
            json!("https://other.test"),
        ),
        (
            "/x-hack-native-routing/resolution/routes/app/port",
            json!(80),
        ),
        (
            "/x-hack-native-routing/resolution/aliases/oauth",
            json!("https://target@other.test"),
        ),
        (
            "/x-hack-native-routing/routes/0/origins/0",
            json!("https://app.dev.test/extra"),
        ),
        ("/x-hack-native-routing/hostnames", json!(["app.dev.test"])),
        ("/x-hack-native-routing/binding/proxyIp", json!("999.1.2.3")),
        (
            "/x-hack-native-routing/reference/intent/ino",
            json!(1_u64 << 53),
        ),
        (
            "/x-hack-native-routing/reference/generationIdentity",
            json!("5".repeat(32)),
        ),
    ] {
        let mut changed = doc.clone();
        *changed.pointer_mut(field).unwrap() = value;
        assert!(read(changed, &id, &generation).is_none(), "{field}");
    }
    let mut unclaimed = doc;
    unclaimed
        .as_object_mut()
        .unwrap()
        .remove("x-hack-native-routing");
    assert!(read(unclaimed, &id, &generation).is_none());
}
