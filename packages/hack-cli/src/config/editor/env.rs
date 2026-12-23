//! Collapse duplicate keys only after classifying every active layer.
//! One private occurrence hides the key's values in every scope and layer.
use super::*;

#[derive(Serialize)]
pub(super) struct Row {
    key: String,
    scope: String,
    values: Vec<Value>,
    winning: Option<String>,
}

pub(super) fn rows(
    layers: &[Layer],
    issues: &mut Vec<Value>,
) -> Option<(Vec<Row>, BTreeSet<String>)> {
    let mut rows = IndexMap::new();
    let mut private = BTreeSet::new();
    for layer in layers.iter().filter(|l| l.kind == "env" && l.active) {
        let Some(raw) = layer.contents() else {
            continue;
        };
        let Some(yaml) = serde_yaml_ng::from_str::<Yaml>(raw)
            .ok()
            // Bun's read-only viewer keeps the last member of a repeated
            // mapping. Keep the mutation parser strict and redact against
            // the entire original source, including shadowed values.
            .or_else(|| {
                serde_yaml_ng::from_str::<Value>(raw)
                    .ok()
                    .and_then(|document| serde_yaml_ng::to_value(document).ok())
            })
            .filter(environment::layers::valid_document)
        else {
            issues.push(json!({"layer":layer.id,"path":[],"line":null,"code":"E_CONFIG_PARSE","message":"Check the env YAML and its values."}));
            continue;
        };
        for (scope, values) in yaml.get("values")?.as_mapping()? {
            let scope = scope.as_str()?;
            if privacy::private(scope) {
                continue;
            }
            for (key, cell) in values.as_mapping()? {
                let key = key.as_str()?;
                if privacy::private(key) {
                    continue;
                }
                let row = rows
                    .entry((scope.to_owned(), key.to_owned()))
                    .or_insert_with(|| Row {
                        key: key.to_owned(),
                        scope: scope.to_owned(),
                        values: vec![],
                        winning: None,
                    });
                let entry = if cell.is_null() {
                    row.winning = None;
                    json!({"layer":layer.id,"secret":false,"unset":true})
                } else {
                    row.winning = Some(layer.id.clone());
                    if cell.is_mapping()
                        || privacy::sensitive(key)
                        || cell.as_str().is_some_and(privacy::private)
                    {
                        private.insert(key.to_owned());
                        json!({"layer":layer.id,"secret":true})
                    } else {
                        json!({"layer":layer.id,"secret":false,"value":serde_json::to_value(cell).ok()?})
                    }
                };
                row.values.push(entry);
            }
        }
    }
    let mut rows: Vec<_> = rows.into_values().collect();
    for row in &mut rows {
        if private.contains(&row.key) {
            for cell in &mut row.values {
                if cell.get("unset").is_none() {
                    *cell = json!({"secret":true,"layer":cell["layer"]});
                }
            }
        }
    }
    Some((rows, private))
}
