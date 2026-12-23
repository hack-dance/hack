//! Shared ordered JSON edits. Prepare the whole document in memory before
//! publishing it beside the selected file. All return paths after publication
//! starts are final, including loss of a lock or an unchanged file.
use crate::{inputs::update::Update, output::Item};
use std::path::Path;
pub(crate) struct Edit {
    pub file: Update,
    pub document: Item,
}
impl Edit {
    pub fn read(path: &Path) -> Option<Self> {
        let file = Update::read(path)?;
        let document = match file.previous() {
            Some(text) => serde_json::from_str(text).ok()?,
            None => Item::Object(Default::default()),
        };
        Some(Self { file, document })
    }
    pub fn put(&mut self, path: &[String], value: Item) -> Result<(), String> {
        if path.len() >= 128 {
            return Err("Invalid config key.".into());
        }
        let Some((key, parents)) = path.split_last() else {
            return Err("Invalid config key.".into());
        };
        let mut object = &mut self.document;
        for (i, part) in parents.iter().enumerate() {
            let Item::Object(fields) = object else {
                return Err("Expected a JSON object.".into());
            };
            object = fields
                .entry(part.clone())
                .or_insert_with(|| Item::Object(Default::default()));
            if !matches!(object, Item::Object(_)) {
                return Err(format!(
                    "Cannot set {}: {} is not an object.",
                    path.join("."),
                    path[..=i].join(".")
                ));
            }
        }
        let Item::Object(fields) = object else {
            return Err("Expected a JSON object.".into());
        };
        fields.insert(key.clone(), value);
        Ok(())
    }

    pub fn encode(&mut self) -> Option<String> {
        self.document.order_keys();
        let mut next = String::new();
        stringify(&self.document, &mut next, 0)?;
        next.push('\n');
        (next.len() <= hack_config_compiler::MAX_INPUT_BYTES).then_some(next)
    }
}
fn stringify(value: &Item, out: &mut String, depth: usize) -> Option<()> {
    if depth >= 128 || out.len() > hack_config_compiler::MAX_INPUT_BYTES {
        return None;
    }
    match value {
        Item::Number(n) => {
            out.push_str(ryu_js::Buffer::new().format_finite(n.as_f64()?));
        }
        Item::Object(map) if !map.is_empty() => {
            out.push_str("{\n");
            let pad = "  ".repeat(depth + 1);
            for (i, (key, v)) in map.iter().enumerate() {
                if i != 0 {
                    out.push_str(",\n");
                }
                out.push_str(&pad);
                out.push_str(&serde_json::to_string(key).ok()?);
                out.push_str(": ");
                stringify(v, out, depth + 1)?;
            }
            out.push('\n');
            out.push_str(&pad[2..]);
            out.push('}');
        }
        Item::List(items) if !items.is_empty() => {
            out.push_str("[\n");
            let pad = "  ".repeat(depth + 1);
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.push_str(",\n");
                }
                out.push_str(&pad);
                stringify(item, out, depth + 1)?;
            }
            out.push('\n');
            out.push_str(&pad[2..]);
            out.push(']');
        }
        _ => out.push_str(&serde_json::to_string(value).ok()?),
    }
    Some(())
}
