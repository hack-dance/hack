//! Docker emits rounded counters (for example 1.20MB). Keep the
//! rounding uncertainty, and do not turn missing readings into zeroes.
use crate::settings;
use regex_automata::meta::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

static PERCENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-?[0-9]+(?:\.[0-9]+)?").unwrap());

fn percent(raw: &str) -> Option<f64> {
    let range = PERCENT.find(raw)?.range();
    finite(&raw[range])
}
fn finite(raw: &str) -> Option<f64> {
    let n: f64 = raw.parse().ok()?;
    n.is_finite().then_some(n)
}
fn pids(raw: &str) -> Option<f64> {
    let raw = settings::trim(raw);
    let digits = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let len = digits.bytes().take_while(u8::is_ascii_digit).count();
    finite(&raw[..raw.len() - digits.len() + len])
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    bytes: f64,
    error: f64,
}

fn bytes(raw: &str) -> Option<Reading> {
    let raw = settings::trim(raw);
    let end = raw
        .bytes()
        .position(|b| !b.is_ascii_digit() && b != b'.' && b != b'-')
        .unwrap_or(raw.len());
    let (digits, unit) = raw.split_at(end);
    let unsigned = digits.strip_prefix('-').unwrap_or(digits);
    if unsigned.starts_with('.') || unsigned.ends_with('.') {
        return None;
    }
    let value = finite(digits)?;
    let multiplier = match settings::trim(unit).to_ascii_lowercase().as_str() {
        "" | "b" => 1.,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "kib" => 1024.,
        "mib" => 1_048_576.,
        "gib" => 1_073_741_824.,
        "tib" => 1_099_511_627_776.,
        _ => return None,
    };
    let places = digits.split_once('.').map_or(0, |(_, part)| part.len());
    let error = if multiplier == 1. && places == 0 {
        0.
    } else {
        (multiplier / 10_f64.powi(places as i32) / 2.).ceil()
    };
    Some(Reading {
        bytes: value * multiplier,
        error,
    })
}

fn pair(raw: &str) -> [Option<Reading>; 2] {
    let mut parts = raw.split('/');
    std::array::from_fn(|_| parts.next().and_then(bytes))
}

pub(super) fn number(value: Option<f64>) -> Value {
    match value {
        Some(0.0) => json!(0),
        Some(n) if n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.0 => json!(n as i64),
        _ => json!(value),
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Values {
    pub cpu: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub pids: Option<f64>,
    pub io: [Option<f64>; 4],
}

pub(super) struct Sample {
    pub id: Option<String>,
    pub values: Values,
    percent: Option<f64>,
    error: [Option<f64>; 4],
}
impl Sample {
    pub fn parse(line: &str) -> Option<Self> {
        let row: Value = serde_json::from_str(line).ok()?;
        row.as_object()?;
        let field = |k: &str| row[k].as_str().unwrap_or_default();
        let mem = pair(field("MemUsage")).map(|r| r.map(|m| m.bytes));
        let [rx, tx] = pair(field("NetIO"));
        let [read, write] = pair(field("BlockIO"));
        let counters = [rx, tx, read, write];
        Some(Self {
            id: row["ID"]
                .as_str()
                .or_else(|| row["Container"].as_str())
                .map(settings::trim)
                .map(str::to_owned),
            values: Values {
                cpu: percent(field("CPUPerc")),
                used: mem[0],
                limit: mem[1],
                pids: pids(field("PIDs")),
                io: counters.map(|v| v.map(|r| r.bytes)),
            },
            percent: percent(field("MemPerc")),
            error: counters.map(|v| v.map(|r| r.error)),
        })
    }
    pub fn detail(&self) -> Value {
        let [rx, tx, read, write] = self.error.map(number);
        let mut result = json!({"containerId":self.id});
        self.values.fields(&mut result, self.percent);
        result["ioCounterErrorBytes"] =
            json!({"netInput":rx,"netOutput":tx,"blockInput":read,"blockOutput":write});
        result["pids"] = number(self.values.pids);
        result
    }
}

pub(super) fn sum(total: &mut Option<f64>, next: Option<f64>) {
    if let Some(n) = next {
        *total = Some(total.unwrap_or_default() + n);
    }
}
impl Values {
    fn fields(&self, dst: &mut Value, percent: Option<f64>) {
        dst["cpuPercent"] = number(self.cpu);
        dst["memUsedBytes"] = number(self.used);
        dst["memLimitBytes"] = number(self.limit);
        dst["memPercent"] = number(percent);
        for (key, n) in [
            "netInputBytes",
            "netOutputBytes",
            "blockInputBytes",
            "blockOutputBytes",
        ]
        .into_iter()
        .zip(self.io)
        {
            dst[key] = number(n);
        }
    }
    pub fn memory_percent(&self) -> Option<f64> {
        let limit = self.limit?;
        if limit <= 0.0 {
            return None;
        }
        Some(self.used? / limit * 100.)
    }
}

#[derive(Default)]
pub(super) struct Group {
    pub count: usize,
    pub values: Values,
}
impl Group {
    pub fn add(&mut self, s: &Sample) {
        let v = &mut self.values;
        self.count += 1;
        sum(&mut v.cpu, s.values.cpu);
        sum(&mut v.used, s.values.used);
        sum(&mut v.limit, s.values.limit);
        sum(&mut v.pids, s.values.pids);
        for (total, next) in v.io.iter_mut().zip(s.values.io) {
            sum(total, next);
        }
    }
    pub fn project(&self, name: &str) -> Value {
        if self.count == 0 {
            return Value::Null;
        }
        let mut value = json!({"project":name,"containers":self.count});
        self.values.fields(&mut value, self.values.memory_percent());
        value["pids"] = number(self.values.pids);
        value
    }
    pub fn service(&self, project: &str, service: &str) -> Value {
        json!({"composeProject":project,"service":service,"containers":self.count,
   "cpuPercent":number(self.values.cpu),"memUsedBytes":number(self.values.used),"memLimitBytes":number(self.values.limit)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn docker_units_preserve_precision_and_invalid_counts_stay_unknown() {
        for (source, value, error) in [
            ("0B", 0., 0.),
            ("1.20 MB", 1_200_000., 5000.),
            ("2GiB", 2147483648., 536870912.),
            ("5.5KiB", 5632., 52.),
            ("7.00B", 7., 1.),
        ] {
            assert_eq!(
                bytes(source),
                Some(Reading {
                    bytes: value,
                    error
                })
            );
        }
        for invalid in ["1e4", "-", "9.", "+1B", "1.1.1", "--", "42 XB", ".5GB"] {
            assert_eq!(bytes(invalid), None)
        }
        let mut group = Group::default();
        group.add(&Sample::parse(r#"{"ID":"a","CPUPerc":"3.5%","MemUsage":"1MiB / 2MiB","MemPerc":"99.9%","PIDs":"4"}"#).unwrap());
        group.add(&Sample::parse(r#"{"ID":"b","MemUsage":"0B / 2MiB"}"#).unwrap());
        let total = group.project("total");
        assert_eq!(total["memPercent"], 25);
        assert_eq!(total["cpuPercent"], 3.5);
        assert_eq!(total["pids"], 4);
        assert!(total["blockInputBytes"].is_null());
    }
}
