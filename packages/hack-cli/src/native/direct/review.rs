//! Bind the original and normalized project to the same namespace using
//! runtime-core. A normalized plan is only reusable while the reviewed files,
//! selectors, environment and advertised route hosts still agree.
use super::input::Input;
use crate::{
    compose::{Compose, NativeIdentity},
    project::Project,
    settings,
};
use hack_runtime_core::{
    Candidate,
    project::{self, NormalizedComposeOptions, PlanOptions},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::AtomicUsize,
};

pub(super) const FILE: &str = ".hack/docker-compose.yml";

#[derive(PartialEq)]
pub(super) struct Review {
    pub input: Input,
    pub namespace: String,
    pub id: String,
    pub profiles: Vec<String>,
    pub routes: BTreeMap<String, project::RoutingPlan>,
    pub https: Option<u16>,
}

#[derive(Clone, Copy)]
pub(super) enum Purpose<'a> {
    Launch,
    Pull { retained_namespace: Option<&'a str> },
}

pub(super) struct Options<'a> {
    pub purpose: Purpose<'a>,
    pub project: &'a Project,
    pub settings_home: &'a Path,
    pub name: &'a str,
    pub branch: Option<&'a str>,
    pub overlay: Option<Option<String>>,
    pub profiles: Option<Vec<String>>,
    pub https: Option<u16>,
    pub metadata: bool,
}

impl Options<'_> {
    pub fn review(&self, candidate: &Candidate, signal: &AtomicUsize) -> Option<Review> {
        self.review_with(candidate, signal, |_| Some(()))
    }
    pub(super) fn review_with(
        &self,
        candidate: &Candidate,
        signal: &AtomicUsize,
        inspect: impl FnOnce(project::PlanData) -> Option<()>,
    ) -> Option<Review> {
        let p = self.project;
        #[cfg(direct_authored)]
        if crate::inputs::Authored::selected_path(p, &p.root).is_some() {
            return super::authored::review(self, candidate, signal);
        }
        let profiles = super::input::profiles(
            p,
            self.settings_home,
            self.overlay.clone(),
            self.profiles.as_deref(),
            signal,
        )?;
        settings::valid_profiles(&profiles)?;
        let mut input = Input::read(
            p,
            self.settings_home,
            self.overlay.clone(),
            &profiles,
            super::input::Target::Project,
            signal,
        )?;
        let source = input.compose_mut()?;
        let path = Path::new(FILE);
        let original = project::plan(
            candidate,
            PlanOptions {
                project: &p.root,
                branch: self.branch,
                compose_file: path,
                profiles: &profiles,
            },
        )
        .ok()?
        .plan;
        if original.compose_sha256 != source.original {
            return None;
        }
        let namespace = original.namespace;
        let mut hosts = BTreeMap::new();
        if self.metadata || !source.builds.is_empty() {
            let mut doc = serde_yaml_ng::from_slice(&source.normalized).ok()?;
            super::input::build::pin(&mut doc, &source.builds)?;
            if self.metadata {
                let config = Compose::settings(p, &p.root)?;
                *source.local = super::directories::Plan::read(p, &config)?;
                source.local.apply(&source.original, &mut doc)?;
                let identity = NativeIdentity {
                    project: p,
                    settings: &config,
                    name: self.name,
                    branch: self.branch,
                    https: self.https,
                };
                hosts = identity.decorate(&mut doc)?;
            }
            source.normalized = serde_json::to_vec(&doc).ok()?;
        }
        let options = NormalizedComposeOptions {
            project: &p.root,
            branch: self.branch,
            expected_namespace: &namespace,
            compose_file: path,
            expected_compose_sha256: &source.original,
            compose_bytes: &source.normalized,
            profiles: &profiles,
        };
        let mut reviewed = project::plan_normalized(candidate, options).ok()?;
        let delivery: Vec<_> = source.environment.keys().cloned().collect();
        project::review_start_delivery(&mut reviewed, &delivery).ok()?;
        // A retained pull only refreshes images. Validate the current input,
        // active services and routes against the selected namespace without
        // requiring a new enrollment or a launchable graph.
        match self.purpose {
            Purpose::Pull {
                retained_namespace: Some(saved),
            } => {
                if namespace != saved {
                    return None;
                }
            }
            _ if !reviewed.start_refusals.is_empty() || !reviewed.plan.enrollment_compatible => {
                return None;
            }
            _ => {}
        }
        if reviewed.plan.namespace != namespace
            || reviewed.plan.branch.as_deref() != self.branch
            || reviewed.plan.original_compose_sha256.as_ref() != Some(&source.original)
        {
            return None;
        }
        let active: BTreeSet<_> = reviewed
            .plan
            .services
            .iter()
            .filter(|(_, s)| s.active)
            .map(|(name, _)| name.clone())
            .collect();
        if active != input.services {
            return None;
        }
        let mut routes = BTreeMap::new();
        if self.metadata {
            for name in &active {
                let routing = reviewed.plan.services.get(name)?.routing.as_ref();
                if routing.map(|r| &r.hostnames) != hosts.get(name) {
                    return None;
                }
                if let Some(route) = routing {
                    routes.insert(name.clone(), route.clone());
                }
            }
        }
        inspect(reviewed.plan)?;
        Some(Review {
            input,
            namespace,
            id: reviewed.plan_id,
            profiles,
            routes,
            https: self.https,
        })
    }
}
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;
    use std::{
        fs,
        io::Write,
        process::{Command, Stdio},
    };

    pub(in crate::native::direct) fn example(project: &Project) {
        fs::write(
            project.dir.join("hack.config.json"),
            r#"{"name":"shop","dev_host":"shop.hack.local"}"#,
        )
        .unwrap();
        fs::write(
            project.dir.join("docker-compose.yml"),
            r#"name: shop
services:
  web:
    image: nginx:1.27-alpine
    environment:
      HACK_SERVICE_NAME: declared
    labels:
      caddy: shop.hack.local
      caddy.reverse_proxy: "{{upstreams 80}}"
      caddy.tls: internal
  admin:
    image: redis:7-alpine
    profiles: [tools]
"#,
        )
        .unwrap();
        fs::write(project.dir.join("hack.env.default.yaml"),"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: public-test\n  admin:\n    MODE: off-profile\n").unwrap();
    }
    pub(in crate::native::direct) fn options<'a>(p: &'a Project, h: &'a Path) -> Options<'a> {
        Options {
            purpose: Purpose::Launch,
            project: p,
            settings_home: h,
            name: "shop",
            branch: None,
            overlay: Some(None),
            profiles: Some(vec![]),
            https: None,
            metadata: true,
        }
    }
    #[test]
    fn migrated_file_store_does_not_supply_native_values() {
        use crate::config::ExecutionEnv;
        use serde_json::json;
        let (_base, project, home) = fixture();
        example(&project);
        let cfg = json!({"name":"shop","dev_host":"shop.hack.local",
            "controlPlane":{"secrets":{"backend":"encrypted_file","allowEnvAuthRefs":false,
                "encryptedFile":{"path":"previous.json","keyPath":"previous.key"}}}});
        super::super::prepare::ordinary(&cfg).unwrap();
        fs::write(project.dir.join("hack.config.json"), cfg.to_string()).unwrap();
        let candidate = Candidate::discover_installed(&home).unwrap();
        let signal = AtomicUsize::new(0);
        let root = home.parent().unwrap();
        let opts = options(&project, root);
        let compose = Compose::read(&project, &project.root).unwrap();
        let fresh = || super::super::prepare::fresh_inputs(&project, &home, &compose, None);
        assert!(fresh().is_some());
        let reviewed = opts.review(&candidate, &signal).unwrap();
        assert_eq!(
            reviewed.input.compose().unwrap().environment["web"]["MODE"],
            "public-test"
        );
        let file = project.dir.join("docker-compose.yml");
        let original = fs::read_to_string(&file).unwrap();
        let with_storage = |mount: &str, definition: &str| {
            let value = original.replace(
                "    image: nginx",
                &format!("    volumes: [{mount}]\n    image: nginx"),
            );
            fs::write(&file, format!("{value}\nvolumes:\n  data: {definition}\n")).unwrap();
        };
        for mount in [
            "data:/data",
            "data:/data:rw",
            "{type: volume, source: data, target: /data, read_only: false}",
        ] {
            with_storage(mount, "{}");
            assert!(fresh().is_some(), "guest-only startup {mount}");
            let storage = opts
                .review(&candidate, &signal)
                .expect("owned guest volume alongside managed values");
            assert_eq!(
                storage.input.compose().unwrap().environment["web"]["MODE"],
                "public-test"
            );
            assert_ne!(storage.id, reviewed.id);
        }
        for (mount, definition) in [
            ("../:/data", "{}"),
            ("{type: bind, source: .., target: /data}", "{}"),
            (
                "data:/data",
                "{driver_opts: {type: none, device: .., o: bind}}",
            ),
            ("data:/data", "{external: true}"),
            ("data:/data", "{driver: remote}"),
            (
                "{type: volume, source: data, target: /data, bind: {create_host_path: true}}",
                "{}",
            ),
            ("data:/data, ./other:/src", "{}"),
            ("${SOURCE}:/data", "{}"),
        ] {
            with_storage(mount, definition);
            assert!(
                fresh().is_none(),
                "ineligible before preparing a Native home {mount} {definition}"
            );
            assert!(
                opts.review(&candidate, &signal).is_none(),
                "unexpected input {mount} {definition}"
            );
        }
        // A dormant profile still cannot expose the host.
        fs::write(
            &file,
            original.replace(
                "    profiles: [tools]",
                "    profiles: [tools]\n    volumes: [..:/src]",
            ),
        )
        .unwrap();
        assert!(opts.review(&candidate, &signal).is_none());
        assert!(fresh().is_none());
        for spec in [
            "build: ./src",
            "volumes: [./src:/src]",
            "env_file: [../previous.json]",
        ] {
            fs::write(
                &file,
                original.replace("    image: nginx", &format!("    {spec}\n    image: nginx")),
            )
            .unwrap();
            assert!(opts.review(&candidate, &signal).is_none(), "{spec}");
            assert!(fresh().is_none(), "{spec}");
        }
        fs::write(file, original).unwrap();
        let dotenv = project.dir.join(".env");
        fs::write(&dotenv, "").unwrap();
        assert!(fresh().is_none());
        fs::rename(dotenv, project.dir.join("unused-dotenv")).unwrap();
        assert!(fresh().is_some());
        let captured =
            ExecutionEnv::native(project.clone(), root.to_owned(), Some(None), &signal).unwrap();
        let layer = project.dir.join("hack.env.default.yaml");
        fs::rename(&layer, project.dir.join("moved.yaml")).unwrap();
        assert!(captured.compose_globals(&signal).is_none());
        assert!(opts.review(&candidate, &signal).is_none());
        fs::write(&layer, "version: 1\nvalues: []\n").unwrap();
        assert!(opts.review(&candidate, &signal).is_none());
        assert!(!project.root.join("previous.json").exists());
        assert!(!project.root.join("previous.key").exists());
        assert!(!project.dir.join(".internal/native-runs").exists());
    }

    #[test]
    fn disabled_compose_settings_leave_direct_admission_unchanged() {
        use super::super::prepare;
        use serde_json::json;
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../scripts/fixtures/runtime-bench/.hack/hack.config.json"
        ))
        .unwrap();
        assert!(prepare::ordinary(&fixture).is_some());
        for changed in [
            json!({"internal":{"dns":true}}),
            json!({"internal":{"tls":"false"}}),
            json!({"internal":{"extra_hosts":{"db":"127.0.0.1"}}}),
            json!({"oauth":{"enabled":true}}),
            json!({"oauth":{"enabled":"false"}}),
            json!({"oauth":{"unexpected":false}}),
            json!({"ownership":{"mode":"shared"}}),
            json!({"ownership":{"mode":"local","owner_id":"previous"}}),
            json!({"localDirectories":[".generated", ".generated/inner"]}),
            json!({"prerequisites":{"selected":["remote"]}}),
        ] {
            let mut config = fixture.clone();
            config
                .as_object_mut()
                .unwrap()
                .extend(changed.as_object().unwrap().clone());
            assert!(prepare::ordinary(&config).is_none());
        }
    }

    #[test]
    fn legacy_source_limit_matches_runtime_plan_validation() {
        use super::super::prepare;
        use serde_json::json;
        let (_base, project, home) = fixture();
        example(&project);
        let candidate = Candidate::discover_installed(&home).unwrap();
        let signal = AtomicUsize::new(0);
        let opts = options(&project, home.parent().unwrap());
        for limit in [
            json!(1),
            json!(512),
            json!(0),
            json!(513),
            json!(1.5),
            json!("2"),
            json!(null),
        ] {
            let valid = matches!(limit.as_u64(), Some(1 | 512));
            let settings = json!({"name":"shop","dev_host":"shop.hack.local","native":{"sourceLimitMiB":limit}});
            fs::write(project.dir.join("hack.config.json"), settings.to_string()).unwrap();
            assert_eq!(prepare::ordinary(&settings).is_some(), valid, "{limit}");
            assert_eq!(opts.review(&candidate, &signal).is_some(), valid, "{limit}");
        }
        assert!(
            prepare::ordinary(&json!({"native":{"sourceLimitMiB":1,"unknown":false}})).is_none()
        );
    }

    #[test]
    fn legacy_settings_keep_the_selected_overlay_without_running_a_tool() {
        use super::super::prepare;
        use serde_json::json;
        let (_base, project, home) = fixture();
        example(&project);
        let settings = json!({
            "name":"shop","dev_host":"shop.hack.local",
            "min_cli_version":"1.0.0",
            "tools":{"cloud":{"bins":["fixture-missing-cli"],"install":"Use the project installer."}},
            "requires":{"login":{"check":["false"],"login":["false"],"tools":["cloud"]}},
            "ownership":{"mode":"local"},"localDirectories":[],
            "internal":{"dns":false,"tls":false},"oauth":{"enabled":false,"tld":"gy"},
            "compose":{"startupTimeoutMs":120000,"downTimeoutSeconds":20},
            "logs":{"follow_backend":"loki","retention_period":"48h","clear_on_down":true},
            "native":{"startTimeoutSeconds":180,"sourceLimitMiB":256},
            "controlPlane":{"usage":{"historySize":8},"tui":{"logs":{"maxEntries":200}},"daemon":{"autoStart":false}},
            "sessions":{"mux":"auto"},
            "open":{"prefer":"dev"},
            "default_env_config":"qa"
        });
        fs::write(project.dir.join("hack.config.json"), settings.to_string()).unwrap();
        fs::write(project.dir.join("hack.env.qa.yaml"),"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: qa-test\n").unwrap();
        let project_settings = Compose::read(&project, &project.root).unwrap();
        prepare::fresh_inputs(&project, &home, &project_settings, None)
            .expect("ordinary image project");
        let candidate = Candidate::discover_installed(&home).unwrap();
        let signal = AtomicUsize::new(0);
        let mut opts = options(&project, home.parent().unwrap());
        opts.overlay = None;
        let current = opts.review(&candidate, &signal).unwrap();
        assert_eq!(current.input.name.as_deref(), Some("qa"));
        assert_eq!(
            current.input.compose().unwrap().environment["web"]["MODE"],
            "qa-test"
        );
        opts.overlay = Some(None);
        let base = opts.review(&candidate, &signal).unwrap();
        assert_eq!(base.input.name, None);
        assert_eq!(
            base.input.compose().unwrap().environment["web"]["MODE"],
            "public-test"
        );
        assert!(!project.dir.join(".internal/native-runs").exists());
        assert!(!home.join(".hack-local/pool").exists());
        for (field, value) in [
            ("min_cli_version", json!("999.0.0")),
            ("open", json!({"prefer":"unexpected"})),
            (
                "requires",
                json!({"login":{"check":["false"],"login":["false"],"tools":["missing"]}}),
            ),
            ("remotes", json!({"cloud":{}})),
            ("sessions", json!({"mux":"zellij"})),
            (
                "controlPlane",
                json!({"extensions":{"remote":{"enabled":true}}}),
            ),
            (
                "controlPlane",
                json!({"secrets":{"storePlaintextInBackend":true}}),
            ),
            ("controlPlane", json!({"daemon":{"autoStart":"false"}})),
            ("controlPlane", json!({"tui":[] })),
            ("default_env_config", json!("..")),
            ("compose", json!({"unknown":true})),
            ("localDirectories", json!(["../.generated"])),
        ] {
            let mut invalid = settings.clone();
            invalid[field] = value;
            assert!(prepare::ordinary(&invalid).is_none(), "{field}");
        }
    }

    #[test]
    fn plan_selects_names_only_for_the_active_profile_and_tracks_route_changes() {
        let (_base, p, h) = fixture();
        example(&p);
        let candidate = Candidate::discover_installed(&h).unwrap();
        let signal = AtomicUsize::new(0);
        let mut opts = options(&p, h.parent().unwrap());
        let first = opts.review(&candidate, &signal).unwrap();
        assert_eq!(first.input.compose().unwrap().environment.len(), 1);
        assert_eq!(
            first.input.compose().unwrap().environment["web"]["MODE"],
            "public-test"
        );
        assert_eq!(first.routes["web"].hostnames, ["shop.hack.local"]);
        assert_eq!(first.routes["web"].port, 80);
        let text = std::str::from_utf8(&first.input.compose().unwrap().normalized).unwrap();
        assert!(!text.contains("public-test") && !text.contains("off-profile"));
        let doc: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            doc["services"]["web"]["environment"]["HACK_SERVICE_NAME"],
            "declared"
        );
        assert!(first == opts.review(&candidate, &signal).unwrap());
        opts.profiles = Some(vec!["*".into()]);
        let active = opts.review(&candidate, &signal).unwrap();
        assert_eq!(active.profiles, ["tools"]);
        assert_eq!(
            active.input.compose().unwrap().environment["admin"]["MODE"],
            "off-profile"
        );
        assert_ne!(active.id, first.id);
        opts.profiles = Some(vec![]);
        opts.branch = Some("work");
        let branch = opts.review(&candidate, &signal).unwrap();
        assert_ne!(branch.namespace, first.namespace);
        assert_eq!(branch.routes["web"].hostnames, ["work.shop.hack.local"]);
        opts.branch = None;
        let path = p.dir.join("docker-compose.yml");
        let updated = fs::read_to_string(&path)
            .unwrap()
            .replace("shop.hack.local", "alt.shop.hack.local");
        fs::write(path, updated).unwrap();
        let different = opts.review(&candidate, &signal).unwrap();
        assert!(different != first);
        assert_eq!(different.routes["web"].hostnames, ["alt.shop.hack.local"]);
        let (_other, other, _) = fixture();
        example(&other);
        let selected = options(&other, h.parent().unwrap())
            .review(&candidate, &signal)
            .unwrap();
        assert_ne!(selected.namespace, first.namespace);
    }

    #[test]
    fn native_https_reviews_the_local_alias_without_replacing_the_primary() {
        let (_base, project, home) = fixture();
        example(&project);
        let candidate = Candidate::discover_installed(&home).unwrap();
        let signal = AtomicUsize::new(0);
        let mut opts = options(&project, home.parent().unwrap());
        opts.https = Some(18443);
        for branch in [None, Some("work")] {
            opts.branch = branch;
            let review = opts.review(&candidate, &signal).unwrap();
            let prefix = branch.map_or_else(String::new, |b| format!("{b}."));
            let primary = format!("{prefix}shop.hack.local");
            let local = format!("web.{prefix}shop.localhost");
            let mut hosts = [primary.clone(), local.clone()];
            hosts.sort();
            assert_eq!(review.routes["web"].hostnames, hosts);
            let doc: serde_json::Value =
                serde_json::from_slice(&review.input.compose().unwrap().normalized).unwrap();
            let env = &doc["services"]["web"]["environment"];
            assert_eq!(env["HACK_SERVICE_URL"], format!("https://{primary}:18443"));
            assert_eq!(env["HACK_DEV_HOST"], primary);
            assert_eq!(
                serde_json::from_str::<Vec<String>>(env["HACK_SERVICE_URLS"].as_str().unwrap())
                    .unwrap(),
                [
                    format!("https://{primary}:18443"),
                    format!("https://{local}:18443")
                ]
            );
        }
    }

    #[test]
    #[ignore = "requires the TypeScript reference and pinned Bun"]
    fn public_metadata_matches_the_typescript_frontend() {
        let (_base, p, h) = fixture();
        example(&p);
        let settings = Compose::settings(&p, &p.root).unwrap();
        for (branch, port) in [(None, None), (Some("work"), Some(18443))] {
            let mut doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(
                &fs::read_to_string(p.dir.join("docker-compose.yml")).unwrap(),
            )
            .unwrap();
            let mut reference = doc.clone();
            if branch.is_some() {
                reference["services"]["web"]["labels"]["caddy"] = serde_yaml_ng::Value::String(
                    "work.shop.hack.local, web.work.shop.localhost".into(),
                );
            }
            NativeIdentity {
                project: &p,
                settings: &settings,
                name: "shop",
                branch,
                https: port,
            }
            .decorate(&mut doc)
            .unwrap();
            let mut child=Command::new("bun").current_dir(std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
                .env_clear().env("HOME",&h).env("PATH",std::env::var_os("PATH").unwrap())
                .args(["-e",r#"
                  import {applyNativeRuntimeMetadata} from "./src/backends/native-runtime-metadata.ts";
                  const [compose,branch,httpsPort]=await Bun.stdin.json();
                  const selection={projectName:"shop",devHost:"shop.hack.local",aliasHost:null};
                  const input={normalizedComposeJson:JSON.stringify(compose)};
                  process.stdout.write(applyNativeRuntimeMetadata({input,selection,branch,httpsPort}).input.normalizedComposeJson);
                "#]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&serde_json::to_vec(&(reference, branch, port)).unwrap())
                .unwrap();
            let captured = child.wait_with_output().unwrap();
            assert!(captured.status.success());
            assert_eq!(
                String::from_utf8(captured.stdout).unwrap(),
                serde_json::to_string(&doc).unwrap()
            );
        }
    }
}
