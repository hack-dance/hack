//! Reconstruct inspection data from the public contract. In particular, a
//! failed recipe must never be relayed verbatim, even with an older CLI or
//! when the MCP command points to a user-supplied executable.
use super::{RULES, task};
use serde_json::{Value, json};

fn only(value: &Value, keys: &[&str]) -> Option<Value> {
    let mut out = json!({});
    for key in keys {
        out[*key] = value.get(*key)?.clone();
    }
    Some(out)
}
fn nullable(value: &Value) -> bool {
    value.is_string() || value.is_null()
}
fn digest(value: &Value, n: usize) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == n
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}
fn generation(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|s| s.strip_prefix("cfg-v0:"))
        .is_some_and(|id| digest(&json!(id), 32))
}
fn base(v: &Value, schema: &str) -> Option<Value> {
    if v["schema"] != schema
        || v["provisional"] != true
        || v["authority"] != "none"
        || !v["observed_at"].is_string()
    {
        return None;
    }
    only(v, &["schema", "provisional", "observed_at", "authority"])
}

fn target(v: &Value) -> Option<Value> {
    let mut out = base(v, "hack.target.v0")?;
    let selector = only(
        &v["selector"],
        &[
            "kind",
            "branch_explicit",
            "env_explicit",
            "expected_generation",
        ],
    )?;
    if !matches!(selector["kind"].as_str(), Some("project" | "path" | "cwd"))
        || !selector["branch_explicit"].is_boolean()
        || !selector["env_explicit"].is_boolean()
        || !(selector["expected_generation"].is_null()
            || generation(&selector["expected_generation"]))
    {
        return None;
    }
    out["selector"] = selector;
    let p = &v["project"];
    let mut project = only(p, &["name", "project_dir"])?;
    if !p["name"].is_string() || !p["project_dir"].is_string() {
        return None;
    }
    let reg = p.get("registration")?;
    project["registration"] = if reg.is_null() {
        Value::Null
    } else {
        if !reg["name"].is_string()
            || !reg["id"].is_string()
            || !matches!(reg["match"].as_str(), Some("root" | "worktree"))
        {
            return None;
        }
        only(reg, &["name", "id", "match"])?
    };
    out["project"] = project;
    let checkout = only(&v["checkout"], &["root", "kind", "git_branch"])?;
    let instance = only(&v["instance"], &["branch", "source", "compose_project"])?;
    let env = only(&v["env"], &["source", "overlay"])?;
    if !checkout["root"].is_string()
        || !nullable(&checkout["git_branch"])
        || !matches!(
            checkout["kind"].as_str(),
            Some("primary" | "linked" | "not_git")
        )
        || !instance["compose_project"].is_string()
        || !nullable(&instance["branch"])
        || !matches!(
            instance["source"].as_str(),
            Some("explicit" | "worktree" | "default")
        )
        || !nullable(&env["overlay"])
        || !matches!(
            env["source"].as_str(),
            Some("explicit" | "project_default" | "base")
        )
    {
        return None;
    }
    out["checkout"] = checkout;
    out["instance"] = instance;
    out["env"] = env;
    out["service"] = match v.get("service")? {
        Value::Null => Value::Null,
        s => json!({"name":s["name"].as_str()?}),
    };
    if !v["services"].as_array()?.iter().all(Value::is_string) {
        return None;
    }
    out["services"] = v["services"].clone();
    let g = &v["generation"];
    if !generation(&g["id"]) || g["scope"] != "hack_config" {
        return None;
    }
    let inputs = g["inputs"]
        .as_array()?
        .iter()
        .map(|i| Some(json!({"file":i["file"].as_str()?,"present":i["present"].as_bool()?})))
        .collect::<Option<Vec<_>>>()?;
    out["generation"] = json!({"scope":"hack_config","id":g["id"],"inputs":inputs});
    if v["runtime"]["observed"] != false || v["runtime"]["reason"] != "not_probed" {
        return None;
    }
    out["runtime"] = json!({"observed":false,"reason":"not_probed"});
    Some(out)
}

fn stale(v: &Value) -> Option<Value> {
    let definition = v.get("definition_sha256")?;
    if !(definition.is_null() || digest(definition, 64)) {
        return None;
    }
    let mut inputs = Vec::new();
    for pin in v["inputs"].as_array()? {
        if !digest(&pin["observed_sha256"], 64) {
            return None;
        }
        inputs
            .push(json!({"index":pin["index"].as_u64()?,"observed_sha256":pin["observed_sha256"]}));
    }
    Some(json!({"inputs":inputs,"definition_sha256":definition}))
}

fn detail(d: &Value, table: &str) -> Option<Value> {
    let reason = d["reason"].as_str()?;
    let spec = RULES[table].get(reason)?;
    if d["provisional"] != true
        || d["retry"] != spec["retry"]
        || d["stage"] != spec["stage"].as_str().unwrap_or(table)
    {
        return None;
    }
    let mut result = only(d, &["provisional", "reason", "retry", "stage"])?;
    match (table, reason) {
        ("target", _) => {
            if let Some(id) = d.get("observed_generation") {
                if reason != "stale_generation" || !generation(id) {
                    return None;
                }
                result["observed_generation"] = id.clone();
            }
        }
        ("recipe", "missing_capability") => {
            for cap in d["missing_capabilities"].as_array()? {
                if !["grants", "ungranted"]
                    .iter()
                    .any(|t| RULES[*t].as_array().unwrap().contains(cap))
                {
                    return None;
                }
            }
            result["missing_capabilities"] = d["missing_capabilities"].clone();
            result["unknown_capabilities"] = json!(d["unknown_capabilities"].as_u64()?);
        }
        ("recipe", "stale_recipe") => result["stale"] = stale(&d["stale"])?,
        _ => (),
    }
    if table != "target" && result.as_object()?.len() != d.as_object()?.len() {
        return None;
    }
    Some(result)
}

fn entry(v: &Value) -> Option<Value> {
    let id = v.get("id")?;
    if !(id.is_null() || id.as_str().is_some_and(task::valid_id)) {
        return None;
    }
    let mut out = json!({"index":v["index"].as_u64()?,"id":id,"status":v["status"]});
    match v["status"].as_str()? {
        "reviewed" if v["recipe"]["id"] == *id => out["recipe"] = task::reviewed(&v["recipe"])?,
        "refused" => out["refusal"] = detail(&v["refusal"], "recipe")?,
        _ => return None,
    }
    Some(out)
}

fn tasks(v: &Value, list: bool) -> Option<Value> {
    let mut result = base(
        v,
        if list {
            "hack.task.list.v0"
        } else {
            "hack.task.inspect.v0"
        },
    )?;
    if v["execution"] != "unavailable" {
        return None;
    }
    result["execution"] = json!("unavailable");
    result["target"] = target(&v["target"])?;
    let catalog = only(&v["catalog"], &["file", "present", "sha256"])?;
    if catalog["file"] != "tasks.json"
        || !(if catalog["present"].as_bool()? {
            digest(&catalog["sha256"], 64)
        } else {
            catalog["sha256"].is_null()
        })
    {
        return None;
    }
    result["catalog"] = catalog;
    if list {
        result["tasks"] = Value::Array(
            v["tasks"]
                .as_array()?
                .iter()
                .map(entry)
                .collect::<Option<Vec<_>>>()?,
        );
    } else {
        result["task"] = task::reviewed(&v["task"])?;
    }
    Some(result)
}

pub(crate) fn inspection_envelope(v: &Value, tool: &str, codes: &[Value]) -> Option<Value> {
    if v["ok"].as_bool()? {
        let data = if tool == "target" {
            target(&v["data"])?
        } else {
            tasks(&v["data"], tool == "task.list")?
        };
        return Some(json!({"ok":true,"data":data}));
    }
    let error = &v["error"];
    if !codes.contains(&error["code"]) || !error["message"].is_string() {
        return None;
    }
    let mut out = only(error, &["code", "message"])?;
    if let Some(d) = error.get("detail") {
        let table = match d["stage"].as_str()? {
            stage @ ("recipe" | "catalog") if tool != "target" => stage,
            _ => "target",
        };
        let spec = &RULES[table][d["reason"].as_str()?];
        if error["code"] != spec["code"] || error["message"] != spec["message"] {
            return None;
        }
        out["detail"] = detail(d, table)?;
    } else if tool == "target" && error["code"] != "E_USAGE" {
        return None;
    }
    Some(json!({"ok":false,"error":out}))
}
