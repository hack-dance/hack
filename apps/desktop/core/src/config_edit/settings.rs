//! Config › Settings: the project options the form edits, how each reads
//! from the file and how it writes back as a text patch.
//!
//! Only options that are set are listed. The catalog below names every option
//! the form can add, with its group, label, one-line help, control and the
//! value Add option writes. The keys, types, enums and ranges mirror the
//! native schema and the compiler's checks (`packages/config-compiler`); the
//! legacy file uses the same keys. A setting the catalog doesn't know is
//! listed by key with Edit in Source.

use serde_json::{Value, json};

use super::{
    json::{JsonPath, Kind, Node},
    patch::Op,
    sections::Section,
    validate::DocKind,
};

/// The groups the rows are listed under, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Project,
    Routing,
    Sessions,
    Worktrees,
    Logs,
    Timing,
}

impl Group {
    pub const ALL: [Self; 6] = [
        Self::Project,
        Self::Routing,
        Self::Sessions,
        Self::Worktrees,
        Self::Logs,
        Self::Timing,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Routing => "Routing",
            Self::Sessions => "Sessions",
            Self::Worktrees => "Worktrees",
            Self::Logs => "Logs",
            Self::Timing => "Timing",
        }
    }
}

/// The control a field uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// A boolean.
    Switch,
    /// One switch for two booleans under `key` that are set together
    /// (`internal.dns` and `internal.tls`).
    Pair(&'static str, &'static str),
    /// One of a fixed set: (value, label).
    Choice(&'static [(&'static str, &'static str)]),
    /// Free text.
    Text,
    /// A whole number in a range, with its unit.
    Number {
        min: u64,
        max: u64,
        unit: &'static str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Dotted key (`sessions.mux`); for a [`Control::Pair`] the parent.
    pub key: &'static str,
    pub group: Group,
    pub label: &'static str,
    pub help: &'static str,
    pub control: Control,
    /// What Add option writes: the runtime default, or for text with no
    /// default, an example the user then edits.
    pub default: &'static str,
    /// Required by the native schema: never offered for removal there.
    pub required_native: bool,
}

impl Field {
    /// The keys shown under the label, as written in the file.
    pub fn keys(self) -> String {
        match self.control {
            Control::Pair(a, b) => format!("{0}.{a} · {0}.{b}", self.key),
            _ => self.key.to_owned(),
        }
    }

    /// Where the value lives.
    pub fn path(self) -> JsonPath {
        dotted(self.key)
    }

    /// The default, the unit and the allowed range, for a new row.
    pub fn detail(self) -> String {
        match self.control {
            Control::Number { min, max, unit } => {
                format!("Default {} {unit}. Allowed {min} to {max}.", self.default)
            }
            Control::Switch | Control::Pair(..) => format!(
                "Default {}.",
                if self.default == "true" { "on" } else { "off" }
            ),
            Control::Choice(options) => {
                let label = options
                    .iter()
                    .find(|(value, _)| *value == self.default)
                    .map_or(self.default, |(_, label)| *label);
                format!("Default {label}.")
            }
            Control::Text if self.default.is_empty() => "No default.".to_owned(),
            Control::Text => format!("No default; {} is an example.", self.default),
        }
    }

    fn default_value(self) -> Value {
        match self.control {
            Control::Switch => Value::Bool(self.default == "true"),
            Control::Pair(a, b) => {
                let on = self.default == "true";
                json!({ a: on, b: on })
            }
            Control::Number { .. } => self.default.parse::<u64>().map_or(Value::Null, Value::from),
            Control::Choice(_) | Control::Text => Value::String(self.default.to_owned()),
        }
    }
}

const OPEN_WITH: &[(&str, &str)] = &[
    ("auto", "Automatic"),
    ("alias", "OAuth alias"),
    ("dev", "Dev host"),
];
const MUX: &[(&str, &str)] = &[("auto", "auto"), ("tmux", "tmux"), ("none", "none")];
const BACKEND: &[(&str, &str)] = &[("compose", "Compose"), ("loki", "Loki")];

/// Every option the form can show and add.
pub const FIELDS: &[Field] = &[
    Field {
        key: "name",
        group: Group::Project,
        label: "Name",
        help: "Shown in the sidebar and used for container names.",
        control: Control::Text,
        default: "",
        required_native: true,
    },
    Field {
        key: "dev_host",
        group: Group::Project,
        label: "Dev host",
        help: "Base name for every route in this project.",
        control: Control::Text,
        default: "",
        required_native: false,
    },
    Field {
        key: "open.prefer",
        group: Group::Project,
        label: "Open with",
        help: "Which address Open uses.",
        control: Control::Choice(OPEN_WITH),
        default: "auto",
        required_native: false,
    },
    Field {
        key: "internal",
        group: Group::Routing,
        label: "Internal DNS and TLS",
        help: "Containers reach this project's routes by name, over HTTPS.",
        control: Control::Pair("dns", "tls"),
        default: "true",
        required_native: false,
    },
    Field {
        key: "oauth.enabled",
        group: Group::Routing,
        label: "OAuth alias",
        help: "Adds a second name for OAuth callbacks.",
        control: Control::Switch,
        default: "false",
        required_native: false,
    },
    Field {
        key: "oauth.tld",
        group: Group::Routing,
        label: "OAuth alias domain",
        help: "The last label of the OAuth alias, such as gy.",
        control: Control::Text,
        default: "gy",
        required_native: false,
    },
    Field {
        key: "sessions.mux",
        group: Group::Sessions,
        label: "Session multiplexer",
        help: "Where lifecycle processes run.",
        control: Control::Choice(MUX),
        default: "auto",
        required_native: false,
    },
    Field {
        key: "worktree.auto_branch",
        group: Group::Worktrees,
        label: "Branch instances",
        help: "New worktrees run as their own copy.",
        control: Control::Switch,
        default: "true",
        required_native: false,
    },
    Field {
        key: "worktree.inherit_local",
        group: Group::Worktrees,
        label: "Inherit local env",
        help: "New worktrees use this checkout's local env overrides.",
        control: Control::Switch,
        default: "true",
        required_native: false,
    },
    Field {
        key: "logs.follow_backend",
        group: Group::Logs,
        label: "Live logs from",
        help: "Where hack logs follows running output.",
        control: Control::Choice(BACKEND),
        default: "compose",
        required_native: false,
    },
    Field {
        key: "logs.snapshot_backend",
        group: Group::Logs,
        label: "Past logs from",
        help: "Where hack logs reads earlier output.",
        control: Control::Choice(BACKEND),
        // The CLI reads past logs from Loki unless told otherwise.
        default: "loki",
        required_native: false,
    },
    Field {
        key: "logs.retention_period",
        group: Group::Logs,
        label: "Keep logs for",
        help: "How long hack down keeps logs, such as 7d.",
        control: Control::Text,
        default: "7d",
        required_native: false,
    },
    Field {
        key: "logs.clear_on_down",
        group: Group::Logs,
        label: "Clear logs on down",
        help: "hack down deletes this project's logs.",
        control: Control::Switch,
        default: "false",
        required_native: false,
    },
    Field {
        key: "native.startTimeoutSeconds",
        group: Group::Timing,
        label: "Start timeout",
        help: "How long hack up waits for the native backend to start.",
        control: Control::Number {
            min: 60,
            max: 600,
            unit: "s",
        },
        default: "300",
        required_native: false,
    },
];

/// The field for a dotted key.
pub fn field(key: &str) -> Option<Field> {
    FIELDS.iter().copied().find(|field| field.key == key)
}

/// What a set field holds, as the form shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    On(bool),
    Text(String),
    /// A value of a type or shape the control can't show faithfully (a
    /// string where a switch belongs, DNS and TLS set apart): Edit in Source.
    Other,
}

/// A row of Settings: a known option that is set, or a key the form
/// doesn't know (listed with Edit in Source).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Field { field: Field, shown: Shown },
    Unknown { key: String },
}

/// The set options, in catalog order by group, then settings the catalog
/// doesn't cover (by key, in file order).
pub fn rows(root: &Node, kind: DocKind) -> Vec<Row> {
    let mut rows: Vec<Row> = FIELDS
        .iter()
        .copied()
        .filter_map(|field| read(root, field).map(|shown| Row::Field { field, shown }))
        .collect();
    rows.extend(
        unknown_keys(root, kind)
            .into_iter()
            .map(|key| Row::Unknown { key }),
    );
    rows
}

/// The catalog fields not set yet, for Add option.
pub fn addable(root: &Node) -> Vec<Field> {
    FIELDS
        .iter()
        .copied()
        .filter(|field| read(root, *field).is_none())
        .collect()
}

/// Add option's search over label and key, case-insensitive.
pub fn search(fields: &[Field], query: &str) -> Vec<Field> {
    let query = query.trim().to_lowercase();
    fields
        .iter()
        .copied()
        .filter(|field| {
            query.is_empty()
                || field.label.to_lowercase().contains(&query)
                || field.keys().to_lowercase().contains(&query)
        })
        .collect()
}

/// What `field` holds, or `None` when it isn't set.
pub fn read(root: &Node, field: Field) -> Option<Shown> {
    let node = root.get(&field.path())?;
    Some(match field.control {
        Control::Switch => match node.kind {
            Kind::Bool(on) => Shown::On(on),
            _ => Shown::Other,
        },
        Control::Pair(a, b) => {
            let get = |key: &str| match node.get(&JsonPath::parse(&format!("/{key}"))) {
                Some(Node {
                    kind: Kind::Bool(on),
                    ..
                }) => Some(Some(*on)),
                Some(_) => None,
                None => Some(None),
            };
            match (get(a), get(b)) {
                // Neither is set (only extra_hosts): not this option.
                (Some(None), Some(None)) => return None,
                (Some(a), Some(b)) => {
                    // Unset means on (the CLI's default); both must agree.
                    let (a, b) = (a.unwrap_or(true), b.unwrap_or(true));
                    if a == b { Shown::On(a) } else { Shown::Other }
                }
                _ => Shown::Other,
            }
        }
        Control::Choice(_) | Control::Text => match node.as_str() {
            Some(text) => Shown::Text(text.to_owned()),
            None => Shown::Other,
        },
        Control::Number { .. } => match node.to_value().as_u64() {
            Some(number) => Shown::Text(number.to_string()),
            None => Shown::Other,
        },
    })
}

/// Add `field` with its default. A pair writes its two keys one by one, so
/// other members of the object (`internal.extra_hosts`) stay.
pub fn add(field: Field) -> Vec<Op> {
    match field.control {
        Control::Pair(..) => set_on(field, field.default == "true"),
        _ => vec![Op::Set {
            path: field.path(),
            value: field.default_value(),
        }],
    }
}

/// Set a switch. A pair sets both of its keys.
pub fn set_on(field: Field, on: bool) -> Vec<Op> {
    match field.control {
        Control::Pair(a, b) => [a, b]
            .into_iter()
            .map(|key| Op::Set {
                path: field.path().key(key),
                value: Value::Bool(on),
            })
            .collect(),
        _ => vec![Op::Set {
            path: field.path(),
            value: Value::Bool(on),
        }],
    }
}

/// Set a choice or text field to `text`, or a number field to the number it
/// reads as. `None` when a number field holds no whole number: the draft
/// keeps its value and the input says why.
pub fn set_text(field: Field, text: &str) -> Option<Op> {
    let value = match field.control {
        Control::Number { .. } => Value::from(text.trim().parse::<u64>().ok()?),
        _ => Value::String(text.to_owned()),
    };
    Some(Op::Set {
        path: field.path(),
        value,
    })
}

/// Remove `field`, and its parent object when nothing else is left in it.
/// A pair removes only its two keys (and the object, if they were all).
pub fn remove(root: &Node, field: Field) -> Vec<Op> {
    if let Control::Pair(a, b) = field.control {
        let object = field.path();
        let Some(node) = root.get(&object) else {
            return Vec::new();
        };
        let present: Vec<&str> = [a, b]
            .into_iter()
            .filter(|key| node.get(&JsonPath::parse(&format!("/{key}"))).is_some())
            .collect();
        if present.len() == node.members().len() {
            return vec![Op::Remove { path: object }];
        }
        return present
            .into_iter()
            .map(|key| Op::Remove {
                path: object.key(key),
            })
            .collect();
    }
    let path = field.path();
    match path.parent() {
        Some((parent, _))
            if !parent.0.is_empty()
                && root
                    .get(&parent)
                    .is_some_and(|node| node.members().len() == 1) =>
        {
            vec![Op::Remove { path: parent }]
        }
        _ => vec![Op::Remove { path }],
    }
}

/// Why `text` can't be the value of `field`, mirroring the compiler.
pub fn problem(field: Field, text: &str) -> Option<&'static str> {
    match (field.key, field.control) {
        ("dev_host", _) if !domain(&text.to_ascii_lowercase()) => {
            Some("Use letters, digits, dots and dashes, such as acme-web.example.test.")
        }
        ("name", _) if text.trim().is_empty() => Some("Add a name."),
        ("oauth.tld", _) if !tld(text) => {
            Some("Use one label of lowercase letters, digits and dashes, such as gy.")
        }
        ("logs.retention_period", _) if text.trim().is_empty() => Some("Add a period, such as 7d."),
        (_, Control::Number { min, max, .. }) => match text.trim().parse::<u64>() {
            Ok(n) if (min..=max).contains(&n) => None,
            _ => Some(match field.key {
                "native.startTimeoutSeconds" => "Use a whole number of seconds from 60 to 600.",
                _ => "Use a whole number in the allowed range.",
            }),
        },
        (_, Control::Choice(options)) if !options.iter().any(|(value, _)| *value == text) => {
            Some("Choose one of the listed values.")
        }
        _ => None,
    }
}

/// The compiler's domain rule (`routing::domain`): DNS labels, with a dot
/// (or exactly `hack`), and a last label that isn't all digits.
fn domain(value: &str) -> bool {
    let labels: Vec<&str> = value.split('.').collect();
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    value.len() <= 253
        && labels.iter().all(|label| label_ok(label))
        && (value == "hack" || value.contains('.'))
        && !labels
            .last()
            .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The CLI's OAuth alias label (`parseOauthTld`).
fn tld(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    value
        .bytes()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Settings keys in the file the catalog doesn't cover, dotted, in file
/// order: a top-level Settings key, or a member of one the catalog covers
/// in part (`internal.extra_hosts`).
fn unknown_keys(root: &Node, kind: DocKind) -> Vec<String> {
    let known = |key: &str| {
        FIELDS.iter().any(|field| match field.control {
            Control::Pair(a, b) => {
                key == format!("{}.{a}", field.key) || key == format!("{}.{b}", field.key)
            }
            _ => field.key == key,
        })
    };
    let mut keys = Vec::new();
    for member in root.members() {
        if Section::of_key(&member.key, kind) != Some(Section::Settings)
            || member.key == "schema_version"
        {
            continue;
        }
        let parent_known = FIELDS
            .iter()
            .any(|field| field.key.split('.').next() == Some(member.key.as_str()));
        match &member.value.kind {
            Kind::Object(children) if parent_known && !known(&member.key) => {
                for child in children {
                    let key = format!("{}.{}", member.key, child.key);
                    if !known(&key) {
                        keys.push(key);
                    }
                }
            }
            _ if known(&member.key) => {}
            _ => keys.push(member.key.clone()),
        }
    }
    keys
}

fn dotted(key: &str) -> JsonPath {
    JsonPath::parse(&format!("/{}", key.replace('.', "/")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_edit::json;

    fn root(text: &str) -> Node {
        json::parse(text).unwrap()
    }

    #[test]
    fn only_set_options_are_rows_and_the_rest_can_be_added() {
        let tree = root(
            r#"{"schema_version": 1, "name": "shop", "sessions": {"mux": "none"},
                "internal": {"dns": true, "tls": true, "extra_hosts": {"db": "10.0.0.2"}},
                "native": {"sourceLimitMiB": 64}, "min_cli_version": "5.0.0"}"#,
        );
        let rows = rows(&tree, DocKind::Native);
        let keys: Vec<String> = rows
            .iter()
            .map(|row| match row {
                Row::Field { field, .. } => field.key.to_owned(),
                Row::Unknown { key } => key.clone(),
            })
            .collect();
        assert_eq!(
            keys,
            [
                "name",
                "internal",
                "sessions.mux",
                "internal.extra_hosts",
                "native.sourceLimitMiB",
                "min_cli_version"
            ]
        );
        let addable: Vec<&str> = addable(&tree).iter().map(|field| field.key).collect();
        assert!(addable.contains(&"dev_host") && !addable.contains(&"sessions.mux"));
        assert_eq!(addable.len(), FIELDS.len() - 3);
    }

    #[test]
    fn dns_and_tls_read_as_one_switch_only_when_they_agree() {
        let on = root(r#"{"internal": {"dns": true}}"#);
        assert_eq!(read(&on, field("internal").unwrap()), Some(Shown::On(true)));
        let apart = root(r#"{"internal": {"dns": true, "tls": false}}"#);
        assert_eq!(read(&apart, field("internal").unwrap()), Some(Shown::Other));
        let only_hosts = root(r#"{"internal": {"extra_hosts": {}}}"#);
        assert_eq!(read(&only_hosts, field("internal").unwrap()), None);
        let ops = set_on(field("internal").unwrap(), false);
        assert_eq!(ops.len(), 2);
    }

    #[test]
    fn add_writes_the_default_and_remove_drops_an_emptied_parent() {
        let mux = field("sessions.mux").unwrap();
        assert_eq!(
            add(mux),
            [Op::Set {
                path: JsonPath::parse("/sessions/mux"),
                value: json!("auto")
            }]
        );
        let timeout = field("native.startTimeoutSeconds").unwrap();
        assert_eq!(
            add(timeout),
            [Op::Set {
                path: JsonPath::parse("/native/startTimeoutSeconds"),
                value: json!(300)
            }]
        );
        // The DNS/TLS pair adds and removes its own keys only.
        let pair = field("internal").unwrap();
        let hosts = root(r#"{"internal": {"extra_hosts": {"db": "10.0.0.2"}}}"#);
        assert_eq!(
            add(pair),
            [
                Op::Set {
                    path: JsonPath::parse("/internal/dns"),
                    value: json!(true)
                },
                Op::Set {
                    path: JsonPath::parse("/internal/tls"),
                    value: json!(true)
                }
            ]
        );
        assert!(remove(&hosts, pair).is_empty());
        let both = root(r#"{"internal": {"dns": true, "tls": true, "extra_hosts": {}}}"#);
        assert_eq!(
            remove(&both, pair),
            [
                Op::Remove {
                    path: JsonPath::parse("/internal/dns")
                },
                Op::Remove {
                    path: JsonPath::parse("/internal/tls")
                }
            ]
        );
        let only = root(r#"{"internal": {"dns": false, "tls": false}}"#);
        assert_eq!(
            remove(&only, pair),
            [Op::Remove {
                path: JsonPath::parse("/internal")
            }]
        );
        let alone = root(r#"{"sessions": {"mux": "tmux"}}"#);
        assert_eq!(
            remove(&alone, mux),
            [Op::Remove {
                path: JsonPath::parse("/sessions")
            }]
        );
        let shared = root(r#"{"logs": {"clear_on_down": true, "follow_backend": "loki"}}"#);
        assert_eq!(
            remove(&shared, field("logs.clear_on_down").unwrap()),
            [Op::Remove {
                path: JsonPath::parse("/logs/clear_on_down")
            }]
        );
    }

    #[test]
    fn values_are_checked_as_the_compiler_checks_them() {
        let host = field("dev_host").unwrap();
        assert!(problem(host, "acme-web.example.test").is_none());
        assert!(problem(host, "hack").is_none());
        for bad in [
            "acme_web.example.test",
            "acme",
            "a..b",
            "-a.test",
            "a.123",
            "",
        ] {
            assert!(problem(host, bad).is_some(), "{bad}");
        }
        let timeout = field("native.startTimeoutSeconds").unwrap();
        assert!(problem(timeout, "300").is_none());
        assert!(problem(timeout, "59").is_some() && problem(timeout, "x").is_some());
        assert!(set_text(timeout, "x").is_none());
        let mux = field("sessions.mux").unwrap();
        assert!(problem(mux, "screen").is_some());
        assert!(problem(field("oauth.tld").unwrap(), "g.y").is_some());
    }

    #[test]
    fn add_option_writes_the_clis_own_defaults() {
        // Adding an option makes the current behaviour explicit; it must not
        // change it (src/commands/project.ts, src/lib/project.ts).
        for (key, default) in [
            ("open.prefer", "auto"),
            ("internal", "true"),
            ("oauth.enabled", "false"),
            ("sessions.mux", "auto"),
            ("worktree.auto_branch", "true"),
            ("worktree.inherit_local", "true"),
            ("logs.follow_backend", "compose"),
            ("logs.snapshot_backend", "loki"),
            ("logs.clear_on_down", "false"),
            ("native.startTimeoutSeconds", "300"),
        ] {
            assert_eq!(field(key).unwrap().default, default, "{key}");
        }
    }

    #[test]
    fn search_matches_label_and_key() {
        let all = FIELDS.to_vec();
        assert_eq!(search(&all, "MUX").len(), 1);
        assert_eq!(search(&all, "dns").len(), 1);
        assert!(search(&all, "retry").is_empty());
        assert_eq!(search(&all, "").len(), FIELDS.len());
    }
}
