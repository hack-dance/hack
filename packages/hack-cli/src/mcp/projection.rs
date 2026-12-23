//! Value-free views and command envelopes shared by structured and text
//! replies. Refusals and invalid child output must not restore raw env data.
use super::{CATALOG, arguments::Plan, command::LIMIT};
use crate::project;
use serde_json::{Value, json};

fn known_codes() -> &'static [Value] {
    CATALOG["outputSchema"]["properties"]["error"]["properties"]["code"]["enum"]
        .as_array()
        .unwrap()
}
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn strings(v: &Value) -> Option<Vec<&str>> {
    Some(v.as_array()?.iter().filter_map(Value::as_str).collect())
}
fn env_key(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn env_data(v: &Value, explain: bool) -> Value {
    if !v.is_object() {
        return Value::Null;
    }
    if explain {
        return json!({
            "key":v["key"].as_str().filter(|k|env_key(k)),
            "available":v["available"].as_bool(),"secret":v["secret"].as_bool(),
            "format":v["format"].as_str(),"environment":v["environment"].as_str(),
            "requested_scope":v["requested_scope"].as_str(),"effective_scope":v["effective_scope"].as_str(),
            "target":v["target"].as_str(),"delivered_to":strings(&v["delivered_to"]),
            "source":v["source"].as_str(),"precedence":strings(&v["precedence"]),
        });
    }
    let keys=items(&v["vars"]).filter_map(|row|{
        let key=row["key"].as_str().filter(|k|env_key(k))?;
        let source=row["source"].as_str();
        Some(json!({"key":key,"secret":source==Some("keychain"),"required":row["required"].as_bool(),
            "source":source,"resolved_from":row["resolved_from"].as_str(),"services":strings(&row["services"])}))
    }).collect::<Vec<_>>();
    let missing = items(&v["missing_required"])
        .filter_map(Value::as_str)
        .filter(|k| env_key(k))
        .collect::<Vec<_>>();
    json!({"format":v["format"].as_str(),"environment":v["env_selection"]["effective"].as_str(),
        "selected_scope":v["selected_scope"].as_str(),"scopes":strings(&v["scopes"]),"keys":keys,"missing_required":missing})
}
fn instance(runtime: &Value, branch: Option<&str>) -> Option<Value> {
    runtime.as_object()?;
    let services = items(&runtime["services"])
        .filter_map(|s| {
            let service = s["service"].as_str()?;
            let containers = items(&s["containers"]).filter(|c| c.is_object()).count();
            let running = items(&s["containers"])
                .filter(|c| c["state"] == "running")
                .count();
            Some(json!({"service":service,"containers":containers,"running":running}))
        })
        .collect::<Vec<_>>();
    Some(
        json!({"branch":branch,"compose_project":runtime["project"].as_str(),"working_dir":runtime["working_dir"].as_str(),"services":services}),
    )
}
fn instances(v: &Value, name: &str) -> Value {
    let view = items(&v["projects"])
        .find(|v| v["name"].as_str().and_then(project::slug).as_deref() == Some(name));
    let mut list = Vec::new();
    if let Some(p) = view {
        list.extend(instance(&p["runtime"], None));
        list.extend(
            items(&p["branch_runtime"])
                .filter_map(|b| instance(&b["runtime"], Some(b["branch"].as_str()?))),
        );
    }
    json!({"project":name,"found":view.is_some(),"runtime_ok":v["runtime_ok"].as_bool(),"instances":list})
}

fn read_data(text: &str, wait: u64) -> Option<Value> {
    let mut events = vec![];
    let mut last = None;
    for line in text.lines().filter(|s| !s.trim().is_empty()) {
        let mut row: Value = serde_json::from_str(line).ok()?;
        if row["type"] == "read.end" {
            row.as_object_mut()?.remove("type");
            last = Some(row);
        } else {
            events.push(row);
        }
    }
    let mut data = last?;
    data["events"] = Value::Array(events);
    data["limits"] = json!({"waitMs":wait});
    Some(data)
}

fn background(tool: &str, wait: u64, v: &Value, payload: &mut Value) -> Option<()> {
    if v["ok"] == false {
        let e = &v["error"];
        let code = e["code"].as_str()?;
        let message = e["message"].as_str()?;
        payload["error"] = json!({"code":if known_codes().contains(&e["code"]){code}else{"E_UNEXPECTED"},"reason":"command_error","message":message});
        payload["ok"] = json!(false);
    } else {
        if tool == "command.read" {
            payload["data"] = read_data(payload["stdout"].as_str()?, wait)?;
        } else if v["ok"] == true {
            if let Some(data) = v.get("data") {
                payload["data"] = data.clone();
            }
        } else {
            return None;
        }
        payload["ok"] = json!(true);
    }
    payload["stdout"] = json!("");
    payload.as_object_mut()?.remove("timedOut");
    Some(())
}

pub(super) fn project(plan: &Plan<'_>, payload: &mut Value) {
    let tool = plan.tool;
    let truncated = payload["outputTruncated"] == true;
    let env = matches!(tool, "env.explain" | "env.keys");
    let hidden = env || matches!(tool, "instances" | "target" | "task.list" | "task.inspect");
    let read_json = || {
        serde_json::from_str::<Value>(payload["stdout"].as_str()?)
            .ok()
            .filter(Value::is_object)
    };
    let data = if truncated {
        None
    } else {
        match tool {
            "exec" => Some(json!({"limits":{"timeoutMs":plan.timeout,"outputBytes":LIMIT}})),
            "run" => Some(json!({"limits":{"timeoutMs":plan.timeout}})),
            "hack.projects.list" | "status" | "open" | "doctor" => {
                Some(read_json().unwrap_or_default())
            }
            "env.keys" | "env.explain" => Some(env_data(
                &read_json().unwrap_or_default(),
                tool == "env.explain",
            )),
            "instances" => Some(instances(
                &read_json().unwrap_or_default(),
                plan.project.as_deref().unwrap(),
            )),
            "target" | "task.list" | "task.inspect" => Some(
                project::inspection_envelope(&read_json().unwrap_or_default(), tool, known_codes())
                    .unwrap_or_default(),
            ),
            name if name.starts_with("command.") => {
                let _ = background(
                    name,
                    plan.timeout.saturating_sub(20_000),
                    &read_json().unwrap_or_default(),
                    payload,
                );
                None
            }
            _ => None,
        }
    };
    if hidden {
        payload["stdout"] = json!("");
    }
    if env {
        let ok = payload["exitCode"] == 0;
        payload["ok"] = json!(ok);
        payload.as_object_mut().unwrap().remove("timedOut");
        payload["stderr"] = if ok {
            json!("")
        } else {
            CATALOG["envWithheld"].clone()
        };
    }
    if let Some(data) = data {
        payload["data"] = data;
    }
}
