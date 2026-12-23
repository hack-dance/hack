use super::*;

pub(in crate::compose::global) fn subnet(value: &[u8]) -> bool {
    serde_json::from_slice::<Vec<Value>>(value).is_ok_and(|items| {
        items.iter().any(|v| {
            v.pointer("/IPAM/Config")
                .and_then(Value::as_array)
                .is_some_and(|configs| configs.iter().any(|c| c["Subnet"] == "172.30.0.0/16"))
        })
    })
}
pub(in crate::compose::global::up) fn fast(stack: &Stack, signal: &AtomicUsize) -> bool {
    let Some(s) = Task::inspect(
        stack
            .command()
            .args(["version", "--format", "{{.Server.Version}}"]),
        signal,
        Duration::from_secs(5),
    )
    .and_then(|s| String::from_utf8(s).ok()) else {
        return false;
    };
    let version = s.trim_start();
    version
        .strip_prefix('v')
        .unwrap_or(version)
        .split_once('.')
        .is_some_and(|(n, _)| {
            n.bytes().all(|c| c.is_ascii_digit()) && n.parse::<u32>().is_ok_and(|n| n >= 25)
        })
}

pub(super) fn ensure(
    stack: &Stack,
    signal: &AtomicUsize,
    valid: &dyn Fn() -> bool,
) -> Result<bool, Problem> {
    let mut fixed = false;
    for name in ["hack-dev", "hack-logging"] {
        let ingress = name == "hack-dev";
        let inspect = || {
            Task::inspect(
                stack.command().args(["network", "inspect", name]),
                signal,
                Duration::from_secs(15),
            )
        };
        if !valid() {
            return Err(Problem::changed());
        }
        let found = if let Some(existing) = inspect() {
            subnet(&existing)
        } else {
            let mut cmd = stack.command();
            cmd.args(["network", "create", name]);
            if ingress {
                cmd.args(["--subnet", "172.30.0.0/16", "--gateway", "172.30.0.1"]);
            }
            if !valid() {
                return Err(Problem::changed());
            }
            if Task::inspect(&mut cmd, signal, Duration::from_secs(30)).is_some() {
                ingress
            } else {
                // A concurrent installer may have won creation. Inspect the
                // actual network once. Never retry a failed create.
                if !valid() {
                    return Err(Problem::changed());
                }
                let raw = inspect().ok_or_else(|| {
                    Problem::failed(&format!(
                        "Cannot create or inspect the shared Docker network {name}."
                    ))
                })?;
                subnet(&raw)
            }
        };
        if ingress {
            fixed = found;
        }
    }
    Ok(fixed)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_requested_subnet_enables_fixed_addresses() {
        assert!(subnet(
            br#"[{"IPAM":{"Config":[{"Subnet":"::/0"},{"Subnet":"172.30.0.0/16"}]}}]"#
        ));
        for invalid in [
            r#"[{"Subnet":"172.30.0.0/16"}]"#,
            r#"[{"IPAM":{"Config":[{"Subnet":"172.30.0.0/24"}]}}]"#,
            "null",
            "{",
        ] {
            assert!(!subnet(invalid.as_bytes()))
        }
    }
}
