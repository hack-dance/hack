//! Match spawn-env-limit.ts before writing an override or launching Compose.
//! Diagnostics carry only byte counts. The largest string wins over ARG_MAX.
use super::{Error, Values};
use std::{collections::BTreeMap, env, os::unix::ffi::OsStrExt};

const POINTER: usize = 8;
const RESERVE: usize = 64 * 1024;
const SINGLE: usize = 128 * 1024;
const REDUCE: &str = "To reduce it, make large env values smaller or remove them (for example, mount a large credential as a file and pass its path), set a value once in the global scope instead of in each service scope, or unset large variables in the shell that runs hack.";

struct Size {
    total: usize,
    largest: usize,
}

impl Size {
    fn new() -> Self {
        Self {
            total: POINTER,
            largest: 0,
        }
    }

    fn add(&mut self, name: usize, value: usize) -> Option<()> {
        // NAME, '=', value and terminating NUL, then its envp pointer.
        let bytes = name.checked_add(value)?.checked_add(2)?;
        self.total = self.total.checked_add(bytes)?.checked_add(POINTER)?;
        self.largest = self.largest.max(bytes);
        Some(())
    }

    fn check(&self, arg_max: usize, linux: bool) -> Result<(), Error> {
        let kib = |bytes: usize| bytes.div_ceil(1024);
        let budget = arg_max.saturating_sub(RESERVE);
        let (limit, bytes, allowed, message) = if linux && self.largest > SINGLE {
            (
                "MAX_ARG_STRLEN",
                self.largest,
                SINGLE,
                format!(
                    "One Compose environment variable is {} KiB, over the {} KiB Linux limit for a single NAME=value string (MAX_ARG_STRLEN), so Hack did not start docker compose. {REDUCE}",
                    kib(self.largest),
                    kib(SINGLE)
                ),
            )
        } else if self.total > budget {
            let platform = if linux { "Linux" } else { "macOS" };
            (
                "ARG_MAX",
                self.total,
                budget,
                format!(
                    "The Compose environment needs {} KiB, over the {} KiB Hack allows under the {} KiB {platform} limit for a new process's arguments and environment (ARG_MAX), so Hack did not start docker compose. {REDUCE}",
                    kib(self.total),
                    kib(budget),
                    kib(arg_max)
                ),
            )
        } else {
            return Ok(());
        };
        Err(Error::EnvironmentSize {
            message,
            detail: serde_json::json!({"limit":limit,"bytes":bytes,"limitBytes":allowed}),
        })
    }
}

pub(super) fn check(
    values: &Values,
    omitted: &BTreeMap<String, usize>,
) -> Option<Result<(), Error>> {
    let mut size = Size::new();
    for (name, value) in env::vars_os() {
        if !name.to_str().is_some_and(|k| values.contains_key(k)) {
            size.add(name.as_bytes().len(), value.as_bytes().len())?;
        }
    }
    for (name, value) in values {
        let bytes = omitted.get(name).copied().unwrap_or(value.len());
        size.add(name.len(), bytes)?;
    }
    Some(size.check(super::argument_bytes()?, cfg!(target_os = "linux")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_and_total_boundaries_include_nuls_and_pointers() {
        let mut size = Size::new();
        size.add(4, SINGLE - 6).unwrap();
        assert_eq!(size.total, SINGLE + 2 * POINTER);
        assert!(size.check(2 * SINGLE, true).is_ok());
        size.add(3, SINGLE - 4).unwrap();
        size.add(7, SINGLE).unwrap();
        let linux = size.check(2 * SINGLE, true).unwrap_err();
        assert_eq!(
            linux.report().detail.unwrap(),
            &serde_json::json!({
                "limit":"MAX_ARG_STRLEN", "limitBytes": SINGLE, "bytes": SINGLE + 9
            })
        );
        assert!(size.check(size.total + RESERVE, false).is_ok());
        let mac = size.check(size.total + RESERVE - 1, false).unwrap_err();
        assert_eq!(
            mac.report().detail.unwrap(),
            &serde_json::json!({
                "limit":"ARG_MAX", "limitBytes":size.total - 1, "bytes":size.total
            })
        );
    }
}
