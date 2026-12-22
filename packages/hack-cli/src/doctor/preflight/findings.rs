//! Read-only findings share the public wording of the CLI audit. Only
//! validated identifiers, literal source names and counts may appear here.
use crate::native::preflight::{HostAliases, Issue, Notice};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Finding<'a> {
    pub(super) code: &'static str,
    pub(super) severity: &'static str,
    pub(super) gate: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) service: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) field: Option<&'a str>,
    pub(super) message: String,
    pub(super) fix: String,
}
impl<'a> Finding<'a> {
    pub(super) fn from_issue(issue: &'a Issue) -> Option<Self> {
        let (code, service, field, message, fix) = match issue {
            Issue::ComposeFile => (
                "compose_file_unreadable",
                None,
                None,
                "The Compose file is missing, too large, not valid YAML, or has no services mapping.",
                "Check the project's Compose file. Native reads this one file and does not merge override files.",
            ),
            Issue::NativeSettings => (
                "native_settings_invalid",
                None,
                None,
                "The native machine settings for this project, or a native setting in the environment, could not be read.",
                "Run hack doctor for the native settings check. The settings file must be private to you (directory 0700, file 0600) and list this project root.",
            ),
            Issue::ProjectConfig => (
                "project_config_invalid",
                None,
                None,
                "The project configuration file is not valid.",
                "Fix .hack/hack.config.json; hack doctor shows the parse error.",
            ),
            Issue::ExternalNetwork => (
                "external_network",
                None,
                None,
                "The Compose file uses an external network.",
                "Declare the network in this file, or list it under isolatedNetworks in .hack/native/adaptation.json so native replaces it with an isolated one.",
            ),
            Issue::ExternalVolume => (
                "external_volume",
                None,
                None,
                "The Compose file uses an external volume.",
                "Declare a named volume in this file instead. Native does not attach volumes it did not create.",
            ),
            Issue::UnsupportedBuild => (
                "unsupported_build",
                None,
                None,
                "A service build uses a field native builds do not implement.",
                "Keep build to context, dockerfile, target and args, without image beside it; or run this project on the Compose backend.",
            ),
            Issue::ForeignPlatform(name) => (
                "foreign_platform",
                Some(name.as_str()),
                Some("platform"),
                "A service asks for a platform other than linux/arm64.",
                "Remove platform, use an arm64 image, or opt the service in to amd64 emulation in .hack/native/adaptation.json.",
            ),
            Issue::MissingImage(name) => (
                "missing_image",
                Some(name.as_str()),
                Some("image"),
                "The service names no image and has no admitted build.",
                "Give the service an image, or a build that native builds accept.",
            ),
            Issue::BuildForm(name) => (
                "unsupported_build_form",
                Some(name.as_str()),
                Some("build"),
                "The service build is not in a form native builds accept.",
                "Use a local context inside the project, a relative Dockerfile, and literal args; do not set image beside build.",
            ),
            Issue::Logging(name) => (
                "unsupported_logging",
                Some(name.as_str()),
                Some("logging"),
                "The service sends logs to a logging driver other than json-file, local or none.",
                "Remove logging. Native keeps its own bounded container logs; read them with hack logs.",
            ),
            Issue::Restart(name) => (
                "invalid_restart",
                Some(name.as_str()),
                Some("restart"),
                "The service restart policy is not a string.",
                "Use one of no, always, unless-stopped or on-failure.",
            ),
            Issue::HttpProbe(name) => (
                "invalid_http_probe",
                Some(name.as_str()),
                Some("healthcheck.x-hack-http"),
                "The service's native HTTP probe is not valid.",
                "Give healthcheck.x-hack-http a port and path, with interval_ms, timeout_ms, retries and start_period_ms as whole numbers.",
            ),
            Issue::ExtraHosts { service, aliases } => {
                return Some(Self::host_aliases(service, aliases));
            }
            Issue::MissingFile { service, path } => {
                return Some(Self::environment(
                    service,
                    "env_file",
                    path,
                    "the required source is missing",
                ));
            }
            Issue::FileSyntax(service) => {
                return Some(Self::environment(
                    service,
                    "env_file",
                    "env_file",
                    "use a path or path/required/format entry with omitted, empty or raw format",
                ));
            }
            Issue::NonScalar(service) => {
                return Some(Self::environment(
                    service,
                    "environment",
                    "environment",
                    "environment values must be scalar",
                ));
            }
            Issue::Duplicate(service) => return Some(Self {
                severity: "blocker",
                gate: "cli",
                code: "managed_env_unreadable",
                service: None,
                field: None,
                message: format!(
                    "Native project input refused: service {service} field environment must be a mapping or a list of unique NAME or NAME=value entries; values omitted"
                ),
                fix: "Check the environment declarations and run hack env list to see the problem."
                    .into(),
            }),
            Issue::Other => return None,
        };
        Some(Self {
            code,
            service,
            field,
            severity: "blocker",
            gate: "cli",
            message: message.into(),
            fix: fix.into(),
        })
    }
    fn environment(service: &'a str, field: &'static str, source: &str, reason: &str) -> Self {
        Self {
            code:"environment_file_input",gate:"cli",severity:"blocker",service:Some(service),field:Some(field),
            message:format!("Native environment input for service {service} field {field} source \"{source}\" refused: {reason}; values omitted."),
            fix:"Check the named source and environment declaration; use owned regular files that are not writable by others.".into(),
        }
    }

    pub(super) fn notice(notice: &'a Notice, file: &str) -> Self {
        let (code,service,field,message)=match notice{
            Notice::Root=>("root_dotenv_ignored",None,None,"Project-root .env is ignored: native interpolation uses .env beside the selected Compose file. Move required variables beside that file or into Hack managed env.".into()),
            Notice::Unresolved{service,key,unset}=>{
                let effect=if *unset {"unset"} else {"empty"};
                ("environment_notice",Some(service.as_str()),Some("environment"),
                format!("Service {service} source \"{file}\" key {key}: an unresolved input is {effect}."))
            }
        };
        Self {
            code,
            service,
            field,
            message,
            gate: "cli",
            severity: "warning",
            fix: "Review the named environment input; values are omitted.".into(),
        }
    }

    fn host_aliases(service: &'a str, summary: &HostAliases) -> Self {
        let HostAliases {
            docker,
            routes,
            others,
        } = *summary;
        let count = usize::from(docker) + routes + others;
        let mut reasons = Vec::new();
        if docker {
            reasons.push("host.docker.internal usually reaches a process on this machine (a database proxy, a dev server or a tunnel)".to_string());
        }
        if routes > 0 {
            reasons.push(format!("{routes} name(s) ending in .hack are usually Hack routes sent to the host proxy (Compose internal DNS compatibility)"));
        }
        if others > 0 {
            reasons.push(format!("{others} other name(s) are usually tunnels or remote names that a process on this machine serves"));
        }
        let name = if docker && count == 1 {
            r#""host.docker.internal""#
        } else {
            r#""<alias>""#
        };
        let mut fix = String::new();
        if !reasons.is_empty() {
            fix.push_str(&reasons.join("; "));
            fix.push_str(". ");
        }
        fix.push_str(&format!(r#"Native has no general route from its VM to this machine, so each alias needs a binding to the one host listener it uses: add {{"version": 2, "dependencies": [{{"binding": "<name>", "aliases": [{name}], "guest_port": <port the container connects to>, "host_port": <listening port on this machine>, "host_executable": "/absolute/path/to/the/listener"}}]}} to a file selected by HACK_NATIVE_DEPENDENCIES or the dependencies setting (an entry without "services" covers every service that declares the alias; use host_pid instead of host_executable for a listener that does not change). One alias reaches one host listener; hack up names each unbound alias. To drop one instead, remove it from the service's extra_hosts."#));
        let message = if count == 0 {
            "The service declares extra_hosts, but no host dependency binding is selected."
                .to_string()
        } else {
            let inclusion = if docker {
                ", including host.docker.internal"
            } else {
                ""
            };
            format!(
                "The service declares {count} host-gateway alias(es) in extra_hosts{inclusion}, but no host dependency binding is selected."
            )
        };
        Self {
            code: "extra_hosts_without_dependencies",
            gate: "cli",
            severity: "blocker",
            field: Some("extra_hosts"),
            service: Some(service),
            message,
            fix,
        }
    }

    pub(super) fn print(&self) -> String {
        let location = match (self.service, self.field) {
            (Some(name), Some(field)) => format!(" (service {name}, {field})"),
            (Some(name), None) => format!(" (service {name})"),
            (None, Some(field)) => format!(" ({field})"),
            _ => String::new(),
        };
        format!(
            "- {}{location} [{}]\n  Fix: {}\n",
            self.message, self.code, self.fix
        )
    }
}
