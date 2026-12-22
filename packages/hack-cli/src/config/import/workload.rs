use super::*;
mod build;
pub(super) use build::inside;

/// Decode only escaped dollars. Interpolation depends on a runtime value
/// the preview may neither inspect nor save in the candidate.
pub(super) fn literal(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '\0' || c == '$' && chars.next() != Some('$') {
            return None;
        }
        out.push(c);
    }
    Some(out)
}
fn words(s: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut quote = None;
    let mut begun = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\0' {
            return None;
        }
        if quote.is_none() && matches!(c, ' ' | '\n' | '\r' | '\t') {
            if begun {
                parts.push(std::mem::take(&mut part));
                begun = false;
            }
            continue;
        }
        begun = true;
        if c == '\\' && quote != Some('\'') {
            part.push(chars.next().filter(|c| *c != '\0')?);
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if quote.is_none() && "&|;<>`()".contains(c) {
            return None;
        } else {
            part.push(c);
        }
    }
    if begun {
        parts.push(part);
    }
    quote.is_none().then_some(parts)
}
fn args(raw: &Value, entrypoint: bool) -> Option<Value> {
    let exec = if let Some(s) = raw.as_str() {
        literal(s)?;
        words(s)?
            .iter()
            .map(|word| literal(word))
            .collect::<Option<Vec<_>>>()?
    } else {
        raw.as_array()?
            .iter()
            .map(|v| literal(v.as_str()?))
            .collect::<Option<Vec<_>>>()?
    };
    if (!entrypoint && exec.is_empty()) || exec.first().is_some_and(String::is_empty) {
        return None;
    }
    Some(json!({"exec":exec}))
}
fn restart(v: &Value) -> Option<Value> {
    let s = v.as_str()?;
    if matches!(s, "no" | "always" | "unless-stopped" | "on-failure") {
        return Some(json!({"kind":s}));
    }
    let count = s.strip_prefix("on-failure:")?;
    if count.starts_with('0') || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(json!({"kind":"on-failure","max_retries":count.parse::<u32>().ok()?}))
}

const INVALID: &str = "invalid_or_ambiguous_value";
pub(super) struct Workload<'a> {
    pub src: String,
    dest: String,
    pub input: &'a Value,
    pub job: bool,
    data: Value,
    pub fields: &'a mut Fields,
}
impl Workload<'_> {
    pub fn refuse(&mut self, key: &str, code: &'static str) {
        self.fields.refuse(COMPOSE, &pointer(&self.src, key), code);
    }
    pub fn store(&mut self, key: &str, property: &str, value: Value, code: &'static str) {
        let src = pointer(&self.src, key);
        let target = format!("{}/{property}", self.dest);
        if let Some((group, field)) = property.split_once('/') {
            self.data[group][field] = value;
        } else {
            self.data[property] = value;
        }
        self.fields.mark(COMPOSE, &src, &target, code, true);
    }
    fn process_args(&mut self, key: &str, raw: &Value) {
        let src = pointer(&self.src, key);
        let target = pointer(&self.dest, key);
        if raw.is_null() {
            self.fields.mark(COMPOSE, &src, "", "image_default", false);
            return;
        }
        if key == "command" && raw.as_str().and_then(words).is_some_and(|v| v.is_empty()) {
            self.refuse(key, "empty_command_unrepresentable");
            return;
        }
        let Some(result) = args(raw, key == "entrypoint") else {
            self.refuse(key, INVALID);
            return;
        };
        self.store(key, key, result, "exact");
        if raw.is_string() {
            self.fields
                .mark(COMPOSE, &src, &target, "compose_string_exec_argv", false);
        } else if let Some(parts) = raw.as_array() {
            for (i, v) in parts.iter().enumerate() {
                if v.as_str().is_some_and(|s| s.contains("$$")) {
                    self.fields
                        .mark(COMPOSE, &src, &target, "escaped_dollar_literal", false);
                    self.fields.mark(
                        COMPOSE,
                        &format!("{src}/{i}"),
                        &format!("{target}/exec/{i}"),
                        "escaped_dollar_literal",
                        false,
                    );
                }
            }
        }
    }
    fn environment(&mut self, v: &Value) {
        let src = pointer(&self.src, "environment");
        let dest = pointer(&self.dest, "environment");
        if !(v.is_array() || v.is_object()) {
            self.refuse("environment", INVALID);
            return;
        }
        let mut env = json!({});
        let mut seen = BTreeSet::new();
        let mut valid = true;
        self.fields
            .mark(COMPOSE, &src, &dest, "managed_fallback", false);
        let mut review = |segment: &str, entry: Option<(&str, &str)>| {
            let path = pointer(&src, segment);
            if let Some((key, value)) = entry
                && seen.insert(key.to_owned())
                && key
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !value.contains(['$', '\0'])
            {
                env[key] = json!({"default":value});
                self.fields
                    .mark(COMPOSE, &path, &dest, "managed_fallback", true);
            } else {
                valid = false;
                self.fields.refuse(COMPOSE, &path, INVALID);
            }
        };
        if let Some(obj) = v.as_object() {
            for (key, val) in obj {
                review(key, val.as_str().map(|s| (key.as_str(), s)));
            }
        } else if let Some(list) = v.as_array() {
            for (i, item) in list.iter().enumerate() {
                review(
                    &i.to_string(),
                    item.as_str().and_then(|s| s.split_once('=')),
                );
            }
        }
        if valid {
            self.data["environment"] = env;
        }
    }
    fn rule(&mut self, key: &str, v: &Value, profiles: &mut BTreeSet<String>) {
        let mapped = match key {
            "image" | "working_dir" | "stop_signal" | "stop_grace_period" => {
                static_text(v).map(|s| json!(s))
            }
            "command" | "entrypoint" => return self.process_args(key, v),
            "environment" => return self.environment(v),
            "init" => v.as_bool().map(Value::Bool),
            "pull_policy" => {
                let valid = if self.input.get("build").is_some() {
                    v == "build"
                } else {
                    matches!(v.as_str(), Some("always" | "never" | "missing"))
                };
                valid.then(|| v.clone())
            }
            "restart" if self.job && v != "no" => {
                return self.refuse(key, "job_restart_policy_unsupported");
            }
            "restart" => restart(v),
            "profiles" => v
                .as_array()
                .filter(|xs| !xs.is_empty() && xs.iter().all(|x| x.as_str().is_some_and(name)))
                .map(|xs| {
                    profiles.extend(xs.iter().filter_map(Value::as_str).map(str::to_owned));
                    v.clone()
                }),
            _ => return,
        };
        let Some(value) = mapped else {
            self.refuse(key, INVALID);
            return;
        };
        let property = match key {
            "working_dir" => "working_directory",
            "stop_signal" => "shutdown/signal",
            "stop_grace_period" => "shutdown/grace",
            _ => key,
        };
        self.store(key, property, value, "exact");
    }
}
pub(super) fn services(src: &Value, out: &mut Value, fields: &mut Fields) {
    let Some(services) = src.as_object().filter(|m| !m.is_empty()) else {
        fields.refuse(COMPOSE, "/services", "services_required");
        return;
    };
    fields.exact(COMPOSE, "/services", "/services");
    out["services"] = json!({});
    let jobs = readiness::jobs(services);
    let mut profiles = BTreeSet::new();
    for (id, input) in services {
        let src = pointer("/services", id);
        let Some(map) = input.as_object() else {
            fields.refuse(COMPOSE, &src, "invalid_service");
            continue;
        };
        let job = jobs.contains(id.as_str());
        let group = if job { "jobs" } else { "services" };
        let dest = pointer(&format!("/{group}"), id);
        fields.mark(
            COMPOSE,
            &src,
            &dest,
            if job {
                "compose_completion_job"
            } else {
                "exact"
            },
            false,
        );
        let mut w = Workload {
            src,
            dest,
            input,
            job,
            data: json!({}),
            fields,
        };
        readiness::map(&mut w, &jobs, services);
        if let Some(labels) = input.get("labels") {
            if readiness::one_shot(labels) {
                w.fields.mark(
                    COMPOSE,
                    &pointer(&w.src, "labels"),
                    &w.dest,
                    "compose_one_shot_job",
                    true,
                );
            } else {
                w.refuse("labels", "one_shot_label_contract_unsupported");
            }
        }
        for (k, v) in map {
            w.rule(k, v, &mut profiles);
        }
        if let Some(build) = input.get("build") {
            if input.get("image").is_some() {
                w.refuse("build", "image_build_exclusive");
                w.refuse("image", "image_build_exclusive");
            } else if let Some(data) = build::map(build, &w.src, &w.dest, w.fields) {
                w.data["build"] = data;
            } else {
                w.refuse("build", "invalid_or_unsupported_build");
            }
        } else if input.get("image").is_none() {
            w.refuse("image", "image_required_in_first_slice");
        }
        if !name(id) {
            w.fields
                .refuse(COMPOSE, &w.src, "invalid_service_name_first_slice");
        }
        out[group][id] = w.data;
    }
    if out.get("jobs").is_some() {
        fields.mark(
            COMPOSE,
            "/services",
            "",
            "compose_workload_namespaces",
            false,
        );
    }
    if !profiles.is_empty() {
        out["profiles"] = json!(profiles);
    }
}
