//! Form edits as small text patches on the draft.
//!
//! Every operation re-parses the draft, finds the byte range it touches and
//! splices new text into that range only. Everything outside the range stays
//! byte-identical, so key order, indentation, blank lines and the user's own
//! formatting survive. New text copies the indentation of its siblings, and a
//! container written on one line stays on one line.

use std::fmt;

use serde_json::Value;

use super::json::{self, JsonPath, Node, Segment, SyntaxError};

/// One form edit. Operations are recorded so a Merge can replay them onto a
/// file that changed on disk.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Replace the value at `path`, or add it. Missing parent objects are
    /// created; a missing array index can only be the next index (append).
    Set { path: JsonPath, value: Value },
    /// Insert `value` into the array at `array` before `index`
    /// (`index == len` appends).
    Insert {
        array: JsonPath,
        index: usize,
        value: Value,
    },
    /// Remove an object member or array item.
    Remove { path: JsonPath },
    /// Move an array item, keeping its text exactly as written.
    Move {
        array: JsonPath,
        from: usize,
        to: usize,
    },
    /// Rename an object member's key in place, keeping its value's text.
    Rename { path: JsonPath, to: String },
}

impl Op {
    /// The value this operation depends on. A Merge is safe only when this
    /// value is the same in the user's base and in the file on disk.
    /// A path through an array index anchors on the whole array, so any
    /// insert, removal or reorder there blocks Merge: an index means nothing
    /// once the array has changed.
    pub fn anchor(&self) -> JsonPath {
        match self {
            Self::Set { path, .. } | Self::Remove { path } => {
                match path
                    .0
                    .iter()
                    .position(|segment| matches!(segment, Segment::Index(_)))
                {
                    Some(index) => JsonPath(path.0[..index].to_vec()),
                    None => path.clone(),
                }
            }
            Self::Insert { array, .. } | Self::Move { array, .. } => array.clone(),
            // A rename depends on the whole object: a sibling with the new
            // name would collide.
            Self::Rename { path, .. } => path
                .parent()
                .map_or_else(JsonPath::root, |(parent, _)| parent),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatchError {
    /// The draft doesn't parse, so the form can't patch it.
    Syntax(SyntaxError),
    /// Nothing at this path, or the path runs through a value that isn't a
    /// container.
    Missing(JsonPath),
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(error) => write!(
                f,
                "Source has a syntax error on line {}. Fix it to use Form.",
                error.line
            ),
            Self::Missing(path) => write!(f, "{path} isn't in the file any more."),
        }
    }
}

/// The result of one operation.
#[derive(Clone, Debug, PartialEq)]
pub struct Patched {
    pub text: String,
    /// Objects this operation created to hold the new value, outermost first.
    pub created: Vec<JsonPath>,
}

pub fn apply(text: &str, op: &Op) -> Result<Patched, PatchError> {
    let root = json::parse(text).map_err(PatchError::Syntax)?;
    let doc = Doc { text, root: &root };
    match op {
        Op::Set { path, value } => doc.set(path, value),
        Op::Insert {
            array,
            index,
            value,
        } => {
            let node = doc.node(array)?;
            if !matches!(node.kind, json::Kind::Array(_)) || *index > node.items().len() {
                return Err(PatchError::Missing(array.index(*index)));
            }
            let raw = doc.render_child(array, value);
            Ok(doc.insert_raw(array, *index, None, &raw))
        }
        Op::Remove { path } => Ok(Patched {
            text: doc.remove(path)?,
            created: Vec::new(),
        }),
        Op::Rename { path, to } => {
            let (parent, segment) = path
                .parent()
                .ok_or_else(|| PatchError::Missing(path.clone()))?;
            let key = match segment {
                Segment::Key(key) => key.clone(),
                Segment::Index(index) => index.to_string(),
            };
            let node = doc.node(&parent)?;
            if key == *to {
                return Ok(Patched {
                    text: text.to_owned(),
                    created: Vec::new(),
                });
            }
            if node.members().iter().any(|member| &member.key == to) {
                return Err(PatchError::Missing(parent.key(to.clone())));
            }
            let member = node
                .members()
                .iter()
                .find(|member| member.key == key)
                .ok_or_else(|| PatchError::Missing(path.clone()))?;
            let mut out = text.to_owned();
            out.replace_range(
                member.key_span.clone(),
                &Value::String(to.clone()).to_string(),
            );
            Ok(Patched {
                text: out,
                created: Vec::new(),
            })
        }
        Op::Move { array, from, to } => {
            let node = doc.node(array)?;
            let items = node.items();
            if *from >= items.len() || *to >= items.len() {
                return Err(PatchError::Missing(array.index((*from).max(*to))));
            }
            if from == to {
                return Ok(Patched {
                    text: text.to_owned(),
                    created: Vec::new(),
                });
            }
            let raw = text[items[*from].span.clone()].to_owned();
            let removed = doc.remove(&array.index(*from))?;
            let root = json::parse(&removed).map_err(PatchError::Syntax)?;
            let doc = Doc {
                text: &removed,
                root: &root,
            };
            Ok(doc.insert_raw(array, *to, None, &raw))
        }
    }
}

struct Doc<'a> {
    text: &'a str,
    root: &'a Node,
}

impl Doc<'_> {
    fn node(&self, path: &JsonPath) -> Result<&Node, PatchError> {
        self.root
            .get(path)
            .ok_or_else(|| PatchError::Missing(path.clone()))
    }

    fn set(&self, path: &JsonPath, value: &Value) -> Result<Patched, PatchError> {
        if let Some(node) = self.root.get(path) {
            let parent_multiline = path
                .parent()
                .and_then(|(parent, _)| self.root.get(&parent))
                .is_none_or(|parent| self.multiline(parent));
            let rendered = if parent_multiline {
                render(
                    value,
                    &line_indent(self.text, node.span.start),
                    &self.unit(),
                )
            } else {
                compact(value)
            };
            let mut text = self.text.to_owned();
            if text[node.span.clone()] != rendered {
                text.replace_range(node.span.clone(), &rendered);
            }
            return Ok(Patched {
                text,
                created: Vec::new(),
            });
        }
        // Walk down to the deepest value that exists.
        let mut depth = 0;
        while depth < path.0.len()
            && self
                .root
                .get(&JsonPath(path.0[..=depth].to_vec()))
                .is_some()
        {
            depth += 1;
        }
        let parent = JsonPath(path.0[..depth].to_vec());
        let parent_node = self.node(&parent)?;
        // Wrap the value in the objects that don't exist yet.
        let mut wrapped = value.clone();
        let mut created = Vec::new();
        for (index, segment) in path.0.iter().enumerate().skip(depth + 1).rev() {
            // An index into a container that doesn't exist yet can't be
            // created: it would have to guess array or object.
            let Segment::Key(key) = segment else {
                return Err(PatchError::Missing(path.clone()));
            };
            let mut object = serde_json::Map::new();
            object.insert(key.clone(), wrapped);
            wrapped = Value::Object(object);
            created.push(JsonPath(path.0[..index].to_vec()));
        }
        created.reverse();
        let segment = &path.0[depth];
        match (&parent_node.kind, segment) {
            (json::Kind::Object(members), Segment::Key(_) | Segment::Index(_)) => {
                let key = match segment {
                    Segment::Key(key) => key.clone(),
                    Segment::Index(index) => index.to_string(),
                };
                let raw = self.render_child(&parent, &wrapped);
                let mut patched = self.insert_raw(&parent, members.len(), Some(&key), &raw);
                patched.created = created;
                Ok(patched)
            }
            (json::Kind::Array(items), Segment::Index(index)) if *index == items.len() => {
                let raw = self.render_child(&parent, &wrapped);
                let mut patched = self.insert_raw(&parent, *index, None, &raw);
                patched.created = created;
                Ok(patched)
            }
            _ => Err(PatchError::Missing(path.clone())),
        }
    }

    fn unit(&self) -> String {
        indent_unit(self.text)
    }

    /// A container written across lines.
    fn multiline(&self, node: &Node) -> bool {
        self.text[node.span.clone()].contains('\n')
    }

    fn container_multiline(&self, path: &JsonPath) -> bool {
        let Some(node) = self.root.get(path) else {
            return true;
        };
        let empty = node.members().is_empty() && node.items().is_empty();
        if !empty {
            return self.multiline(node);
        }
        // An empty container grows like its parent; an empty root grows
        // across lines.
        self.multiline(node)
            || path
                .parent()
                .and_then(|(parent, _)| self.root.get(&parent))
                .is_none_or(|parent| self.multiline(parent))
    }

    /// Render a value that will become a child of the container at `parent`.
    fn render_child(&self, parent: &JsonPath, value: &Value) -> String {
        if !self.container_multiline(parent) {
            return compact(value);
        }
        // Siblings that are all written on one line set the style for a new
        // one: a list of one-line steps gets another one-line step.
        if let Some(node) = self.root.get(parent) {
            let children: Vec<&Node> = node
                .members()
                .iter()
                .map(|member| &member.value)
                .chain(node.items())
                .collect();
            if children.iter().any(|child| child.is_container())
                && children
                    .iter()
                    .all(|child| !self.text[child.span.clone()].contains('\n'))
            {
                return compact(value);
            }
        }
        render(value, &self.child_indent(parent), &self.unit())
    }

    fn child_indent(&self, parent: &JsonPath) -> String {
        let node = self.root.get(parent).unwrap_or(self.root);
        let first = node
            .members()
            .last()
            .map(|member| member.key_span.start)
            .or_else(|| node.items().last().map(|item| item.span.start));
        match first {
            Some(start) if self.text[node.span.start..start].contains('\n') => {
                line_indent(self.text, start)
            }
            _ => format!("{}{}", line_indent(self.text, node.span.start), self.unit()),
        }
    }

    /// Insert already-rendered text as child `index` of the container at
    /// `parent`, with a key when the container is an object.
    fn insert_raw(&self, parent: &JsonPath, index: usize, key: Option<&str>, raw: &str) -> Patched {
        let node = self.root.get(parent).unwrap_or(self.root);
        let entry = key.map_or_else(
            || raw.to_owned(),
            |key| format!("{}: {raw}", Value::String(key.to_owned())),
        );
        let spans: Vec<std::ops::Range<usize>> = match &node.kind {
            json::Kind::Object(members) => members.iter().map(json::Member::span).collect(),
            _ => node.items().iter().map(|item| item.span.clone()).collect(),
        };
        let multiline = self.container_multiline(parent);
        let mut text = self.text.to_owned();
        if spans.is_empty() {
            let inner = node.span.start + 1..node.span.end - 1;
            let replacement = if multiline {
                let outer = line_indent(self.text, node.span.start);
                format!("\n{outer}{}{entry}\n{outer}", self.unit())
            } else if matches!(node.kind, json::Kind::Object(_)) {
                format!(" {entry} ")
            } else {
                entry
            };
            text.replace_range(inner, &replacement);
        } else {
            let separator = if multiline {
                format!("\n{}", self.child_indent(parent))
            } else {
                " ".to_owned()
            };
            if index >= spans.len() {
                let end = spans[spans.len() - 1].end;
                text.insert_str(end, &format!(",{separator}{entry}"));
            } else {
                let start = spans[index].start;
                text.insert_str(start, &format!("{entry},{separator}"));
            }
        }
        Patched {
            text,
            created: Vec::new(),
        }
    }

    fn remove(&self, path: &JsonPath) -> Result<String, PatchError> {
        let (parent, segment) = path
            .parent()
            .ok_or_else(|| PatchError::Missing(path.clone()))?;
        let node = self.node(&parent)?;
        let spans: Vec<std::ops::Range<usize>> = match &node.kind {
            json::Kind::Object(members) => members.iter().map(json::Member::span).collect(),
            json::Kind::Array(items) => items.iter().map(|item| item.span.clone()).collect(),
            _ => return Err(PatchError::Missing(path.clone())),
        };
        let index = match (segment, &node.kind) {
            (Segment::Key(key), json::Kind::Object(members)) => {
                members.iter().position(|member| &member.key == key)
            }
            (Segment::Index(index), json::Kind::Object(members)) => {
                let key = index.to_string();
                members.iter().position(|member| member.key == key)
            }
            (Segment::Index(index), json::Kind::Array(items)) => {
                (*index < items.len()).then_some(*index)
            }
            _ => None,
        }
        .ok_or_else(|| PatchError::Missing(path.clone()))?;
        let mut text = self.text.to_owned();
        let range = if spans.len() == 1 {
            node.span.start + 1..node.span.end - 1
        } else if index + 1 < spans.len() {
            spans[index].start..spans[index + 1].start
        } else {
            spans[index - 1].end..spans[index].end
        };
        text.replace_range(range, "");
        Ok(text)
    }
}

/// The file's indentation step: the leading whitespace of the first indented
/// line, or two spaces.
pub fn indent_unit(text: &str) -> String {
    text.lines()
        .map(|line| &line[..line.len() - line.trim_start().len()])
        .find(|indent| !indent.is_empty())
        .map_or_else(
            || "  ".to_owned(),
            |indent| {
                if indent.starts_with('\t') {
                    "\t".to_owned()
                } else {
                    indent.to_owned()
                }
            },
        )
}

/// Leading whitespace of the line that contains `offset`.
pub fn line_indent(text: &str, offset: usize) -> String {
    let start = text[..offset].rfind('\n').map_or(0, |newline| newline + 1);
    text[start..]
        .chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .collect()
}

/// Multi-line rendering in the file's style. Arrays of plain values stay on
/// one line, as people write `"exec": ["bun", "run", "dev"]`.
fn render(value: &Value, indent: &str, unit: &str) -> String {
    match value {
        Value::Object(map) if !map.is_empty() => {
            let inner = format!("{indent}{unit}");
            let members: Vec<String> = map
                .iter()
                .map(|(key, value)| {
                    format!(
                        "{inner}{}: {}",
                        Value::String(key.clone()),
                        render(value, &inner, unit)
                    )
                })
                .collect();
            format!("{{\n{}\n{indent}}}", members.join(",\n"))
        }
        Value::Array(items) if items.iter().any(|item| item.is_object() || item.is_array()) => {
            let inner = format!("{indent}{unit}");
            let items: Vec<String> = items
                .iter()
                .map(|item| format!("{inner}{}", render(item, &inner, unit)))
                .collect();
            format!("[\n{}\n{indent}]", items.join(",\n"))
        }
        _ => compact(value),
    }
}

/// One-line rendering with a space after each colon and comma.
fn compact(value: &Value) -> String {
    match value {
        Value::Object(map) if map.is_empty() => "{}".to_owned(),
        Value::Object(map) => {
            let members: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("{}: {}", Value::String(key.clone()), compact(value)))
                .collect();
            format!("{{ {} }}", members.join(", "))
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(compact).collect();
            format!("[{}]", items.join(", "))
        }
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const FILE: &str = r#"{
    "name": "acme-web",

    "dev_host": "acme-web.example.test",
    "lifecycle": {
        "up": {
            "before": [
                { "name": "migrate", "command": "bun run db:migrate" },
                { "name": "seed", "command": "bun run db:seed" }
            ]
        }
    },
    "worktree": { "auto_branch": true }
}
"#;

    fn set(text: &str, path: &str, value: Value) -> Patched {
        apply(
            text,
            &Op::Set {
                path: JsonPath::parse(path),
                value,
            },
        )
        .unwrap()
    }

    fn changed_lines(before: &str, after: &str) -> Vec<String> {
        let before: Vec<&str> = before.lines().collect();
        after
            .lines()
            .filter(|line| !before.contains(line))
            .map(ToOwned::to_owned)
            .collect()
    }

    #[test]
    fn changing_a_value_touches_only_its_range() {
        let patched = set(FILE, "/dev_host", json!("shop.example.test"));
        assert_eq!(
            patched.text,
            FILE.replace("acme-web.example.test", "shop.example.test")
        );
        let patched = set(
            FILE,
            "/lifecycle/up/before/1/command",
            json!("bun run seed"),
        );
        assert_eq!(
            changed_lines(FILE, &patched.text),
            vec![r#"                { "name": "seed", "command": "bun run seed" }"#]
        );
        // Writing the same value changes nothing.
        assert_eq!(set(FILE, "/name", json!("acme-web")).text, FILE);
    }

    #[test]
    fn a_new_key_copies_its_siblings_indentation() {
        let patched = set(FILE, "/open", json!({ "prefer": "https" }));
        assert!(patched.text.ends_with(
            "    \"worktree\": { \"auto_branch\": true },\n    \"open\": {\n        \"prefer\": \"https\"\n    }\n}\n"
        ));
        json::parse(&patched.text).unwrap();
        // A one-line object stays on one line.
        let patched = set(FILE, "/worktree/inherit_local", json!(false));
        assert!(
            patched
                .text
                .contains(r#""worktree": { "auto_branch": true, "inherit_local": false }"#)
        );
    }

    #[test]
    fn missing_parents_are_created_and_reported() {
        let patched = set(FILE, "/sessions/mux", json!("tmux"));
        assert_eq!(patched.created, vec![JsonPath::parse("/sessions")]);
        assert_eq!(
            json::parse(&patched.text).unwrap().to_value()["sessions"]["mux"],
            "tmux"
        );
        let patched = set(FILE, "/logs/retention/days", json!(7));
        assert_eq!(
            patched.created,
            vec![JsonPath::parse("/logs"), JsonPath::parse("/logs/retention")]
        );
        assert!(patched.text.contains(
            "    \"logs\": {\n        \"retention\": {\n            \"days\": 7\n        }\n    }"
        ));
    }

    #[test]
    fn items_insert_remove_and_move_with_commas_kept_right() {
        let step = json!({ "name": "lint", "command": "bun run lint" });
        let inserted = apply(
            FILE,
            &Op::Insert {
                array: JsonPath::parse("/lifecycle/up/before"),
                index: 1,
                value: step.clone(),
            },
        )
        .unwrap()
        .text;
        let before = &json::parse(&inserted).unwrap().to_value()["lifecycle"]["up"]["before"];
        assert_eq!(before[1], step);
        assert_eq!(before.as_array().unwrap().len(), 3);
        assert!(inserted.contains(
            "\n                { \"name\": \"lint\", \"command\": \"bun run lint\" },\n                { \"name\": \"seed\""
        ));

        let appended = apply(
            FILE,
            &Op::Insert {
                array: JsonPath::parse("/lifecycle/up/before"),
                index: 2,
                value: step,
            },
        )
        .unwrap()
        .text;
        json::parse(&appended).unwrap();

        let removed = apply(
            FILE,
            &Op::Remove {
                path: JsonPath::parse("/lifecycle/up/before/0"),
            },
        )
        .unwrap()
        .text;
        assert!(!removed.contains("migrate"));
        assert!(removed.contains(
            "\"before\": [\n                { \"name\": \"seed\", \"command\": \"bun run db:seed\" }\n            ]"
        ));
        let removed_last = apply(
            FILE,
            &Op::Remove {
                path: JsonPath::parse("/lifecycle/up/before/1"),
            },
        )
        .unwrap()
        .text;
        assert!(removed_last.contains("db:migrate\" }\n            ]"));

        let moved = apply(
            FILE,
            &Op::Move {
                array: JsonPath::parse("/lifecycle/up/before"),
                from: 1,
                to: 0,
            },
        )
        .unwrap()
        .text;
        assert!(moved.find("db:seed").unwrap() < moved.find("db:migrate").unwrap());
        // Moving back restores the original bytes.
        let back = apply(
            &moved,
            &Op::Move {
                array: JsonPath::parse("/lifecycle/up/before"),
                from: 0,
                to: 1,
            },
        )
        .unwrap()
        .text;
        assert_eq!(back, FILE);
    }

    #[test]
    fn removing_a_key_keeps_the_blank_lines_and_order_around_it() {
        let removed = apply(
            FILE,
            &Op::Remove {
                path: JsonPath::parse("/worktree"),
            },
        )
        .unwrap()
        .text;
        assert!(removed.ends_with("    }\n}\n"));
        assert!(removed.contains("\"acme-web\",\n\n    \"dev_host\""));
        let only = apply(
            "{ \"a\": 1 }",
            &Op::Remove {
                path: JsonPath::parse("/a"),
            },
        )
        .unwrap();
        assert_eq!(only.text, "{}");
    }

    #[test]
    fn empty_containers_grow_in_the_parents_style() {
        let patched = set("{}\n", "/name", json!("acme-web"));
        assert_eq!(patched.text, "{\n  \"name\": \"acme-web\"\n}\n");
        let patched = set("{\n\t\"before\": []\n}", "/before/0", json!("a"));
        assert_eq!(patched.text, "{\n\t\"before\": [\n\t\t\"a\"\n\t]\n}");
        let patched = set("{ \"a\": {} }", "/a/b", json!(1));
        assert_eq!(patched.text, "{ \"a\": { \"b\": 1 } }");
    }

    #[test]
    fn rename_changes_only_the_key() {
        let text = "{\n  \"processes\": {\n    \"dev\": { \"command\": { \"shell\": \"x\" } },\n    \"tunnel\": {}\n  }\n}";
        let renamed = apply(
            text,
            &Op::Rename {
                path: JsonPath::parse("/processes/dev"),
                to: "dev-proxy".into(),
            },
        )
        .unwrap()
        .text;
        assert_eq!(renamed, text.replace("\"dev\":", "\"dev-proxy\":"));
        assert!(matches!(
            apply(
                text,
                &Op::Rename {
                    path: JsonPath::parse("/processes/dev"),
                    to: "tunnel".into()
                }
            ),
            Err(PatchError::Missing(_))
        ));
    }

    #[test]
    fn numeric_object_keys_can_be_set_and_removed() {
        let text = "{ \"ports\": { \"3000\": \"api\" } }";
        let patched = set(text, "/ports/3000", json!("web"));
        assert_eq!(patched.text, "{ \"ports\": { \"3000\": \"web\" } }");
        let patched = set(text, "/ports/4010", json!("proxy"));
        assert!(patched.text.contains("\"4010\": \"proxy\""));
        let removed = apply(
            text,
            &Op::Remove {
                path: JsonPath::parse("/ports/3000"),
            },
        )
        .unwrap();
        assert_eq!(removed.text, "{ \"ports\": {} }");
        // An index into a missing container stays an error.
        assert!(matches!(
            apply(
                text,
                &Op::Set {
                    path: JsonPath::parse("/steps/0/command"),
                    value: json!("run")
                }
            ),
            Err(PatchError::Missing(_))
        ));
        // A key that only looks numeric stays a key.
        let zero = "{ \"ports\": { \"001\": \"a\" } }";
        assert_eq!(
            set(zero, "/ports/001", json!("b")).text,
            "{ \"ports\": { \"001\": \"b\" } }"
        );
    }

    #[test]
    fn a_broken_draft_or_missing_target_refuses_to_patch() {
        assert!(matches!(
            apply(
                "{\"a\": }",
                &Op::Remove {
                    path: JsonPath::parse("/a")
                }
            ),
            Err(PatchError::Syntax(_))
        ));
        assert!(matches!(
            apply(
                FILE,
                &Op::Remove {
                    path: JsonPath::parse("/nope")
                }
            ),
            Err(PatchError::Missing(_))
        ));
        assert!(matches!(
            apply(
                FILE,
                &Op::Set {
                    path: JsonPath::parse("/lifecycle/up/before/5"),
                    value: json!(1)
                }
            ),
            Err(PatchError::Missing(_))
        ));
    }
}
