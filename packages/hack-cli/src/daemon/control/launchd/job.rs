//! Parse the immediate launchctl service block. Inherited and default
//! environments, coalitions and their nested PIDs are not the job's own.
use super::definition::Program;
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Job {
    Absent,
    Idle,
    Running(i32),
}

fn value<'a>(table: &mut BTreeMap<&'a str, &'a str>, key: &'a str, val: &'a str) -> Option<()> {
    (!key.is_empty() && table.insert(key, val).is_none()).then_some(())
}
impl Job {
    pub fn read(output: &str, target: &str, plist: &Path, expected: &Program) -> Option<Self> {
        let mut lines = output.lines().map(str::trim).filter(|s| !s.is_empty());
        if lines.next()? != format!("{target} = {{") {
            return None;
        }
        let mut fields = BTreeMap::new();
        let mut args = None;
        let mut env = None;
        loop {
            let entry = lines.next()?;
            if entry == "}" {
                break;
            }
            let Some(block) = entry.strip_suffix(" = {") else {
                if let Some((key, val)) = entry.split_once(" = ")
                    && matches!(key, "program" | "pid" | "path" | "state")
                {
                    value(&mut fields, key, val)?;
                }
                continue;
            };
            let mut entries = Vec::new();
            let mut depth = 0usize;
            loop {
                let line = lines.next()?;
                if line == "}" {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                } else if line.ends_with(" = {") {
                    if matches!(block, "arguments" | "environment") {
                        return None;
                    }
                    depth += 1
                } else if depth == 0 && matches!(block, "arguments" | "environment") {
                    entries.push(line)
                }
            }
            match block {
                "arguments" => {
                    if args.replace(entries).is_some() {
                        return None;
                    }
                }
                "environment" => {
                    let mut values = BTreeMap::new();
                    for row in entries {
                        let (k, v) = row.split_once(" => ")?;
                        value(&mut values, k, v)?;
                    }
                    if env.replace(values).is_some() {
                        return None;
                    }
                }
                _ => (),
            }
        }
        let exe = expected.exe.to_str()?;
        let env = env?;
        if lines.next().is_some()
            || args?.as_slice() != [exe, "daemon", "start", "--foreground"]
            || fields.get("program").is_some_and(|v| *v != exe)
            || fields.get("path").is_some_and(|v| Path::new(v) != plist)
            || env.get("PATH").copied() != Some(expected.search.as_str())
            || env
                .get("HOME")
                .is_some_and(|v| Path::new(v) != expected.home)
            || env.contains_key("HACK_HOME")
        {
            return None;
        }
        if let Some(pid) = fields.get("pid") {
            let pid = pid.parse().ok()?;
            return (pid > 1).then_some(Self::Running(pid));
        }
        match fields.get("state").copied()? {
            "not running" | "waiting" | "exited" | "inactive" => Some(Self::Idle),
            _ => None,
        }
    }
}
