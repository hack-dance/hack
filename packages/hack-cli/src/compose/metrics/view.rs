use super::{Snapshot, Value};
use crate::output::{self, display};
use std::io::{self, IsTerminal, Write};

fn number(value: &Value) -> String {
    value
        .as_number()
        .map_or_else(|| "n/a".into(), ToString::to_string)
}
fn label(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn bytes(value: &Value) -> String {
    let Some(raw) = value.as_f64() else {
        return "n/a".into();
    };
    let mut size = raw.abs();
    let mut unit = 0;
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    while size >= 1024. && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    let count = if size >= 10. || unit == 0 {
        size.round().to_string()
    } else {
        output::tenths(size)
    };
    format!(
        "{}{} {}",
        if raw < 0. { "-" } else { "" },
        count,
        UNITS[unit]
    )
}
fn percent(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "n/a".into(), |n| format!("{}%", output::tenths(n)))
}
fn memory(row: &Value) -> String {
    if row["memUsedBytes"].is_null() || row["memLimitBytes"].is_null() {
        return "n/a".into();
    }
    format!(
        "{} / {} ({})",
        bytes(&row["memUsedBytes"]),
        bytes(&row["memLimitBytes"]),
        percent(&row["memPercent"])
    )
}
fn table(
    out: &mut dyn Write,
    header: [&str; 5],
    values: &[Value],
    map: fn(&Value) -> [String; 5],
    color: bool,
) -> io::Result<()> {
    let owned = values.iter().map(map).collect::<Vec<_>>();
    let rows = owned
        .iter()
        .map(|row| row.each_ref().map(String::as_str))
        .collect::<Vec<_>>();
    display::write_table(out, header, &rows, color)
}
fn project(row: &Value) -> [String; 5] {
    [
        label(&row["project"]),
        percent(&row["cpuPercent"]),
        memory(row),
        number(&row["pids"]),
        number(&row["containers"]),
    ]
}
fn container(row: &Value) -> [String; 5] {
    let mounts = row["mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| format!("{}:{}", label(&m["type"]), label(&m["destination"])))
        .collect::<Vec<_>>()
        .join(", ");
    [
        label(&row["name"]),
        percent(&row["cpuPercent"]),
        bytes(&row["memUsedBytes"]),
        number(&row["pids"]),
        if mounts.is_empty() {
            "none".into()
        } else {
            mounts
        },
    ]
}
fn host(row: &Value) -> [String; 5] {
    let pids = row["pids"]
        .as_array()
        .into_iter()
        .flatten()
        .map(number)
        .collect::<Vec<_>>()
        .join(",");
    [
        label(&row["name"]),
        percent(&row["cpuPercent"]),
        bytes(&row["memBytes"]),
        if pids.is_empty() { "n/a".into() } else { pids },
        number(&row["processes"]),
    ]
}

impl Snapshot {
    fn containers(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        table(
            out,
            ["Container", "CPU", "Memory", "PIDs", "Mounts"],
            &self.report.containers,
            container,
            color,
        )
    }
    fn projects(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        table(
            out,
            ["Project", "CPU", "Memory", "PIDs", "Containers"],
            &self.report.projects,
            project,
            color,
        )
    }
    fn hosts(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        table(
            out,
            ["Host", "CPU", "Memory", "PIDs", "Processes"],
            &self.host.rows,
            host,
            color,
        )
    }
    pub(super) fn text(&self, out: &mut dyn Write, color: bool, details: bool) -> io::Result<()> {
        let columns = io::stdout()
            .is_terminal()
            .then(crossterm::terminal::size)
            .and_then(Result::ok)
            .map(|(w, _)| usize::from(w))
            .unwrap_or(80);
        let host = &self.host.total;
        let total = &self.report.total;
        if let Some(err) = &self.runtime {
            display::panel(out, "Runtime unavailable", err, columns)?;
        } else if let Some(err) = &self.error {
            display::panel(out, "Usage", err, columns)?;
        } else if self.report.projects.is_empty() && self.host.rows.is_empty() {
            return display::panel(
                out,
                "Usage",
                "No running containers or host processes found.",
                columns,
            );
        } else {
            if details {
                self.containers(out, color)?;
            }
            if !self.report.projects.is_empty() {
                self.projects(out, color)?;
            }
        }
        if !self.host.rows.is_empty() {
            self.hosts(out, color)?;
        }
        if self.runtime.is_some() || self.error.is_some() {
            return Ok(());
        }
        if !total.is_null() {
            display::panel(
                out,
                "Total",
                &format!("CPU: {}", percent(&total["cpuPercent"])),
                columns,
            )?;
            display::wrapped(out, &format!("Memory: {}", memory(total)), columns)?;
            display::wrapped(out, &format!("PIDs: {}", number(&total["pids"])), columns)?;
            display::wrapped(
                out,
                &format!("Containers: {}", number(&total["containers"])),
                columns,
            )?;
        }
        if !host.is_null() {
            display::panel(
                out,
                "Host total",
                &format!("CPU: {}", percent(&host["cpuPercent"])),
                columns,
            )?;
            display::wrapped(
                out,
                &format!("Memory: {}", bytes(&host["memBytes"])),
                columns,
            )?;
            display::wrapped(
                out,
                &format!("Processes: {}", number(&host["processes"])),
                columns,
            )?;
        }
        Ok(())
    }

    pub(super) fn frame(
        &self,
        out: &mut dyn Write,
        interval: u64,
        cpu: &str,
        mem: &str,
    ) -> io::Result<()> {
        use crossterm::terminal::{Clear, ClearType};
        writeln!(
            out,
            "{}\x1b[Hhack usage --watch (interval {interval}ms)  {}",
            Clear(ClearType::All),
            output::now()
        )?;
        if let Some(err) = self.runtime.as_ref().or(self.error.as_ref()) {
            writeln!(out, "\nErrors:\n- {err}")?;
        }
        if self.report.projects.is_empty() {
            writeln!(out, "\nProjects: none")?;
        } else {
            writeln!(out, "\nProjects")?;
            self.projects(out, false)?;
        }
        if !self.report.containers.is_empty() {
            writeln!(out, "\nContainers")?;
            self.containers(out, false)?;
        }
        if !self.host.rows.is_empty() {
            writeln!(out, "\nHost processes")?;
            self.hosts(out, false)?;
        } else if self.report.projects.is_empty() {
            writeln!(out, "\nHost processes: none")?;
        }
        let host = &self.host.total;
        let total = &self.report.total;
        if !total.is_null() || !host.is_null() {
            writeln!(out, "\nTotals")?;
        }
        if !total.is_null() {
            writeln!(
                out,
                "Containers: CPU {} | Memory {} | PIDs {}",
                percent(&total["cpuPercent"]),
                memory(total),
                number(&total["pids"])
            )?;
        }
        if !host.is_null() {
            writeln!(
                out,
                "Host: CPU {} | Memory {} | Processes {}",
                percent(&host["cpuPercent"]),
                bytes(&host["memBytes"]),
                number(&host["processes"])
            )?;
        }
        writeln!(
            out,
            "\nTrends (most recent right)\nCPU: {cpu} {}\nMEM: {mem} {}",
            percent(&total["cpuPercent"]),
            percent(&total["memPercent"])
        )
    }
}
