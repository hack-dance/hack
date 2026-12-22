//! Fixed diagnostic commands. External values occupy one argv slot.
//! Only container state and network details are inspected, never Env,
//! health-check output, labels or command-line arguments.
use super::reader::{Client, Reply};
use serde_json::Value;
use std::{collections::HashSet, io};

pub(super) struct Probe {
    pub name: String,
    pub args: Vec<String>,
}
fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).into()).collect()
}
fn probe(name: &str, args: &[&str]) -> Probe {
    Probe {
        name: name.to_owned(),
        args: words(args),
    }
}

pub(super) fn initial(root: Option<&str>, window: &str, darwin: bool) -> Vec<Probe> {
    let mut commands = vec![
        probe("hack_version", &["hack", "version"]),
        probe("hack_daemon_status", &["hack", "daemon", "status"]),
        probe("docker_version", &["docker", "version"]),
        probe("docker_info", &["docker", "info"]),
        probe(
            "docker_ps_all",
            &[
                "docker",
                "ps",
                "-a",
                "--format",
                "{{.Names}}\t{{.Image}}\t{{.Status}}\t{{.RunningFor}}",
            ],
        ),
        probe("docker_system_df", &["docker", "system", "df"]),
        probe(
            "hack_daemon_logs",
            &["hack", "daemon", "logs", "--no-follow"],
        ),
        probe(
            "hack_global_status",
            &["hack", "global", "status", "--json"],
        ),
        probe(
            "hack_global_logs_caddy",
            &[
                "hack",
                "global",
                "logs",
                "caddy",
                "--no-follow",
                "--tail",
                "200",
            ],
        ),
    ];
    for network in ["hack-dev", "hack-logging"] {
        commands.push(probe(
            &format!("docker_network_inspect_{network}"),
            &["docker", "network", "inspect", network],
        ));
    }
    commands.push(probe(
        "ps_orbstack_processes",
        &["ps", "-Ao", "pid,ppid,etime,comm"],
    ));
    if let Some(root) = root {
        commands.extend([
            probe("hack_doctor_project", &["hack", "doctor", "--path", root]),
            probe("hack_ps_project", &["hack", "ps", "--json", "--path", root]),
            probe(
                "hack_logs_project",
                &["hack", "logs", "--json", "--no-follow", "--path", root],
            ),
        ]);
    }
    if darwin {
        for (name, predicate) in [
            (
                "mac_log_orbstack",
                r#"process CONTAINS[c] "OrbStack" OR process CONTAINS[c] "OrbStack Helper""#,
            ),
            (
                "mac_log_kernel_container_events",
                r#"process == "kernel" AND (eventMessage CONTAINS[c] "veth" OR eventMessage CONTAINS[c] "bridge" OR eventMessage CONTAINS[c] "killed" OR eventMessage CONTAINS[c] "SIGKILL")"#,
            ),
        ] {
            commands.push(probe(
                name,
                &[
                    "/usr/bin/log",
                    "show",
                    "--last",
                    window,
                    "--style",
                    "compact",
                    "--predicate",
                    predicate,
                ],
            ));
        }
    }
    commands
}

pub(super) fn compose_project(output: &Reply) -> Option<String> {
    if output.code != 0 || output.clipped {
        return None;
    }
    let doc = serde_json::from_str::<Value>(&output.stdout).ok()?;
    let name = doc["composeProject"].as_str()?.trim();
    crate::compose::valid_project(name).then(|| name.to_owned())
}

pub(super) fn containers(client: &Client<'_>, project: &str) -> io::Result<Vec<String>> {
    let reply = client.request(&words(&[
        "docker",
        "ps",
        "-a",
        "--filter",
        &format!("label=com.docker.compose.project={project}"),
        "--format",
        "{{.Names}}",
    ]))?;
    if reply.code != 0 || reply.clipped {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    Ok(reply
        .stdout
        .lines()
        .map(str::trim)
        .filter(|s| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && seen.insert(*s)
        })
        .map(str::to_owned)
        .collect())
}

pub(super) fn service(name: &str) -> [Probe; 2] {
    const FORMAT: &str = r#"{"Id":{{json .Id}},"Name":{{json .Name}},"Image":{{json .Image}},"RestartCount":{{json .RestartCount}},"State":{"Status":{{json .State.Status}},"ExitCode":{{json .State.ExitCode}},"OOMKilled":{{json .State.OOMKilled}},"StartedAt":{{json .State.StartedAt}},"FinishedAt":{{json .State.FinishedAt}}},"Networks":{{json .NetworkSettings.Networks}}}"#;
    [
        probe(
            &format!("docker_inspect_{name}"),
            &[
                "docker",
                "inspect",
                "--type",
                "container",
                "--format",
                FORMAT,
                name,
            ],
        ),
        probe(
            &format!("docker_logs_{name}"),
            &["docker", "logs", "--timestamps", "--tail", "300", name],
        ),
    ]
}
