use super::{Action, Change, Outcome};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::value::RawValue;

const PARSE: &str = "Failed to parse config JSON.";
const ROOT: &str = "Expected JSON object at config root.";
const SERVERS: &str = "Expected mcpServers to be a JSON object.";

// Preserve insertion order and exact scalar values, including numbers outside
// the JavaScript integer range. The shared reader rejects duplicate properties
// and excessive nesting before the ordered pass.
type Object = IndexMap<String, Node>;

#[derive(Serialize)]
#[serde(untagged)]
enum Node {
    Object(Object),
    Array(Vec<Node>),
    Scalar(Box<RawValue>),
}

impl Node {
    fn read(raw: &RawValue) -> Result<Self, &'static str> {
        let source = raw.get();
        match source.as_bytes().first() {
            Some(b'{') => {
                let entries: IndexMap<String, &RawValue> =
                    serde_json::from_str(source).map_err(|_| PARSE)?;
                Ok(Self::Object(
                    entries
                        .into_iter()
                        .map(|(name, value)| Ok((name, Self::read(value)?)))
                        .collect::<Result<_, &str>>()?,
                ))
            }
            Some(b'[') => {
                let list: Vec<&RawValue> = serde_json::from_str(source).map_err(|_| PARSE)?;
                Ok(Self::Array(
                    list.into_iter().map(Self::read).collect::<Result<_, _>>()?,
                ))
            }
            _ => Ok(Self::Scalar(raw.to_owned())),
        }
    }
    fn truthy(&self) -> bool {
        let Self::Scalar(value) = self else {
            return true;
        };
        match value.get() {
            "false" | "null" | "\"\"" => false,
            raw => raw.parse::<f64>() != Ok(0.0),
        }
    }
}

fn parse(text: &str) -> Result<Object, &'static str> {
    hack_config_compiler::read_document(text.as_bytes()).map_err(|_| PARSE)?;
    let raw: &RawValue = serde_json::from_str(text).map_err(|_| PARSE)?;
    let Node::Object(root) = Node::read(raw)? else {
        return Err(ROOT);
    };
    Ok(root)
}

pub(super) fn edit(text: &str, action: Action, template: &str, bundle: bool) -> Change {
    let mut root = if text.is_empty() {
        Object::new()
    } else {
        parse(text)?
    };
    let Node::Object(servers) = root
        .entry("mcpServers".to_owned())
        .or_insert_with(|| Node::Object(Object::new()))
    else {
        return Err(SERVERS);
    };
    match action {
        Action::Check => {
            return Ok(Outcome::Check(
                servers.get("hack").is_some_and(Node::truthy),
            ));
        }
        Action::Remove => {
            if servers.shift_remove("hack").is_none() {
                return Ok(Outcome::Same(None));
            }
            if servers.is_empty() {
                root.shift_remove("mcpServers");
            }
        }
        Action::Install => {
            if !bundle && let Some(existing) = servers.get("hack") {
                if !matches!(existing, Node::Object(_)) {
                    return Err("Invalid Hack MCP configuration");
                }
                return Ok(Outcome::Same(None));
            }
            update(servers, template)?;
        }
    }
    let mut next = serde_json::to_string_pretty(&root).map_err(|_| PARSE)?;
    next.push('\n');
    Ok(Outcome::Write(next))
}

pub(super) fn snippet(
    launch: &super::bundle::Launch,
    claude: bool,
) -> Result<String, &'static str> {
    #[derive(Serialize)]
    struct Entry<'a> {
        #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
        mode: Option<&'static str>,
        #[serde(flatten)]
        launch: &'a super::bundle::Launch,
    }
    let entry = Entry {
        mode: claude.then_some("stdio"),
        launch,
    };
    serde_json::to_string_pretty(
        &[(
            "mcpServers",
            [("hack", entry)].into_iter().collect::<IndexMap<_, _>>(),
        )]
        .into_iter()
        .collect::<IndexMap<_, _>>(),
    )
    .map_err(|_| PARSE)
}

fn update(servers: &mut Object, template: &str) -> Result<(), &'static str> {
    let Some(Node::Object(mut selected)) = parse(template)?.shift_remove("mcpServers") else {
        return Err(SERVERS);
    };
    let Some(Node::Object(mut entry)) = selected.shift_remove("hack") else {
        return Err(SERVERS);
    };
    if let Some(existing) = servers.get_mut("hack") {
        let Node::Object(previous) = existing else {
            return Err("Invalid Hack MCP configuration");
        };
        let invalid = "Cannot replace a non-stdio or invalid Hack MCP configuration";
        if previous.contains_key("url") || previous.get("type").is_some_and(|value|!matches!(value,Node::Scalar(raw) if serde_json::from_str::<String>(raw.get()).is_ok_and(|s|s=="stdio"))) {
            return Err(invalid);
        }
        let Some(Node::Object(next_env)) = entry.shift_remove("env") else {
            return Err(invalid);
        };
        previous.extend(entry);
        let Node::Object(env) = previous
            .entry("env".to_string())
            .or_insert_with(|| Node::Object(Object::new()))
        else {
            return Err(invalid);
        };
        env.extend(next_env);
    } else {
        servers.insert("hack".to_owned(), Node::Object(entry));
    }
    Ok(())
}
