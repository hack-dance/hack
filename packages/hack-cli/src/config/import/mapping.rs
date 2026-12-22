use super::*;

fn overlay(raw: &Value) -> Option<String> {
    let s = settings::trim(raw.as_str()?);
    if !s
        .split(['-', '_', ' '])
        .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric()))
    {
        return None;
    }
    Some(s.to_ascii_lowercase().replace(['_', ' '], "-"))
}

fn overlays(cfg: &Value, out: &mut Value, fields: &mut Fields) {
    let mut aliases = Vec::new();
    for key in ["defaultEnvConfig", "default_env_config"] {
        if let Some(v) = cfg.get(key) {
            aliases.push((pointer("", key), v));
        }
    }
    if let Some(env) = cfg.get("env") {
        if env.is_object() {
            fields.exact(CONFIG, "/env", "/environment");
            for key in ["defaultOverlay", "default_overlay"] {
                if let Some(v) = env.get(key) {
                    aliases.push((pointer("/env", key), v));
                }
            }
        } else {
            fields.refuse(CONFIG, "/env", "invalid_environment_selection");
        }
    }
    if aliases.is_empty() {
        return;
    }
    let parsed = overlay(aliases[0].1);
    if let Some(value) = parsed
        .as_deref()
        .filter(|_| aliases.iter().all(|(_, v)| overlay(v) == parsed))
    {
        out["environment"] = json!({"default_overlay":value});
        for (path, v) in aliases {
            fields.mark(
                CONFIG,
                &path,
                "/environment/default_overlay",
                if v == value {
                    "exact"
                } else {
                    "overlay_normalized"
                },
                false,
            );
        }
    } else {
        for (path, _) in aliases {
            fields.refuse(CONFIG, &path, "invalid_or_conflicting_overlay_alias");
        }
    }
}

fn worktree(cfg: &Value, out: &mut Value, fields: &mut Fields) {
    let Some(w) = cfg.get("worktree") else {
        return;
    };
    if !w.is_object() {
        fields.refuse(CONFIG, "/worktree", "invalid_worktree_policy");
        return;
    }
    fields.exact(CONFIG, "/worktree", "/worktree");
    let mut result = json!({});
    for (key, alias) in [
        ("auto_branch", "autoBranch"),
        ("inherit_local", "inheritLocal"),
    ] {
        let Some(v) = w.get(key).or_else(|| w.get(alias)) else {
            continue;
        };
        let valid = v.is_boolean() && w.get(alias).is_none_or(|a| a == v);
        if valid {
            result[key] = v.clone();
        }
        for k in [key, alias] {
            if w.get(k).is_none() {
                continue;
            }
            let path = pointer("/worktree", k);
            if valid {
                fields.exact(CONFIG, &path, &pointer("/worktree", key));
            } else {
                fields.refuse(CONFIG, &path, "invalid_or_conflicting_worktree_alias");
            }
        }
    }
    out["worktree"] = result;
}

fn settings_map(cfg: &Value, out: &mut Value, fields: &mut Fields) {
    for (key, allowed) in [
        ("min_cli_version", &[][..]),
        ("internal", &["dns", "tls", "extra_hosts"]),
        ("oauth", &["enabled", "tld"]),
        ("sessions", &["mux"]),
        (
            "logs",
            &[
                "follow_backend",
                "snapshot_backend",
                "clear_on_down",
                "retention_period",
            ],
        ),
        ("tools", &[]),
        ("requires", &[]),
        ("native", &["sourceLimitMiB", "startTimeoutSeconds"]),
        ("localDirectories", &[]),
    ] {
        let Some(raw) = cfg.get(key) else {
            continue;
        };
        let path = pointer("", key);
        if allowed.is_empty() || !raw.is_object() {
            out[key] = raw.clone();
            fields.mark(CONFIG, &path, &path, "exact", true);
        } else {
            let mut data = json!({});
            for field in allowed {
                if let Some(v) = raw.get(*field) {
                    data[*field] = v.clone();
                    let child = pointer(&path, field);
                    fields.mark(CONFIG, &child, &child, "exact", true);
                }
            }
            out[key] = data;
            fields.exact(CONFIG, &path, &path);
        }
        if !matches!(key, "min_cli_version" | "tools" | "requires" | "oauth") {
            fields.refuse(CONFIG, &path, "native_application_pending");
        }
    }
    if let Some(host) = cfg.get("dev_host") {
        out["dev_host"] = host.clone();
        fields.exact(CONFIG, "/dev_host", "/dev_host");
    }
    if cfg.get("compose").is_some() {
        fields.refuse(CONFIG, "/compose", "compose_budgets_not_carried");
    }
    if let Some(remotes) = cfg.get("remotes") {
        if remotes.as_object().is_some_and(|o| o.is_empty()) {
            fields.mark(CONFIG, "/remotes", "", "empty_remotes_dropped", false);
        } else {
            fields.refuse(CONFIG, "/remotes", "remotes_unsupported");
        }
    }
}

pub(super) struct Inputs {
    pub cfg: Value,
    pub doc: Value,
    pub output: Value,
    pub fields: Fields,
}
pub(super) fn common(config: &str, compose: &str) -> Result<Inputs, Report> {
    let config = parser::parse(CONFIG, config);
    let compose = parser::parse(COMPOSE, compose);
    let mut fields = Fields::default();
    for field in config.fields.into_iter().chain(compose.fields) {
        fields.add(field);
    }
    let (Some(cfg), Some(doc)) = (config.value, compose.value) else {
        return Err(Report::new(fields.sorted(), false));
    };
    let mut output = json!({"schema_version":1});
    if let Some(project) = cfg["name"].as_str().filter(|s| name(s)) {
        output["name"] = json!(project);
        fields.exact(CONFIG, "/name", "/name");
    } else {
        fields.refuse(CONFIG, "/name", "explicit_canonical_name_required");
    }
    if cfg["$schema"].is_string() {
        fields.mark(CONFIG, "/$schema", "", "editor_metadata", false);
    }
    if let Some(engine @ ("compose" | "native")) = cfg["runtime"]["engine"].as_str() {
        output["runtime"] = json!({"engine":engine});
        fields.exact(CONFIG, "/runtime", "/runtime");
        fields.exact(CONFIG, "/runtime/engine", "/runtime/engine");
    }
    if let Some(project) = doc.get("name") {
        if project.is_string() && *project == cfg["name"] {
            fields.exact(COMPOSE, "/name", "/name");
        } else {
            fields.refuse(COMPOSE, "/name", "runtime_identity_conflict");
        }
    }
    overlays(&cfg, &mut output, &mut fields);
    worktree(&cfg, &mut output, &mut fields);
    workload::services(&doc["services"], &mut output, &mut fields);
    Ok(Inputs {
        cfg,
        doc,
        output,
        fields,
    })
}
pub(super) fn convert(config: &str, compose: &str) -> (Report, Option<Value>) {
    let Inputs {
        cfg,
        doc,
        mut output,
        mut fields,
    } = match common(config, compose) {
        Ok(i) => i,
        Err(report) => return (report, None),
    };
    settings_map(&cfg, &mut output, &mut fields);
    let owned_network = !routes::checkout(&cfg, &doc, &mut output, &mut fields)
        && cfg["name"].is_string()
        && network::map(&doc, &mut output, &mut fields);
    resources::files(&doc, &mut output, &mut fields);
    resources::binds(&doc, &mut output, &mut fields);
    if cfg["dev_host"].as_str().is_some_and(|s| !s.is_empty())
        && cfg.get("worktree").is_none()
        && owned_network
        && doc.get("volumes").is_some()
        && storage::Plan::read(&cfg, &doc).is_some()
    {
        fields.visit(COMPOSE, "/volumes", false, |f| {
            if f.status == "refused" && f.code == "unsupported_field" {
                f.code = STORAGE;
            }
        });
    }
    let report = Report::new(fields.sorted(), true);
    let candidate = report.complete.then_some(output);
    (report, candidate)
}

pub(super) fn owner<'a>(candidate: &'a mut Value, service: &str) -> Option<&'a mut Value> {
    let group = if candidate["jobs"].get(service).is_some() {
        "jobs"
    } else {
        "services"
    };
    candidate.get_mut(group)?.get_mut(service)
}
pub(super) fn target(candidate: &Value, path: &str) -> String {
    if let Some(s) = path
        .strip_prefix("/services/")
        .and_then(|s| s.split('/').next())
        && candidate["jobs"].get(s).is_some()
    {
        path.replacen("/services/", "/jobs/", 1)
    } else {
        path.to_owned()
    }
}
