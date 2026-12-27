//! Ephemeral executable values bound to an exact fresh review. Never serialize these structures.
use super::{PlanOptions, PlanReport, plan, source, yaml};
use crate::{Candidate, CandidateError};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Values are held only for delivery to the owned runtime. Intentionally not Debug or Serialize.
pub struct ServiceInputs {
    pub command: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    pub environment: Vec<String>,
    /// Canonical DNS aliases requiring explicit authenticated relay bindings.
    pub extra_hosts: BTreeMap<String, String>,
    pub health_test: Option<Vec<String>>,
    pub user: Option<String>,
}
/// Managed values are separate from engine configuration and cannot be serialized or debugged.
pub struct ScopedExecutionInputs {
    pub executable: ExecutionInputs,
    pub managed_environment: BTreeMap<String, BTreeMap<String, String>>,
}

pub struct ExecutionInputs {
    pub review: PlanReport,
    pub services: BTreeMap<String, ServiceInputs>,
    /// Services that receive at least one managed value through private delivery.
    managed_environment_services: std::collections::BTreeSet<String>,
}
impl ExecutionInputs {
    pub fn requires_managed_environment(&self) -> bool {
        !self.managed_environment_services.is_empty()
    }

    /// Whether this service's process depends on single-incarnation managed delivery.
    pub fn service_requires_managed_environment(&self, service: &str) -> bool {
        self.managed_environment_services.contains(service)
    }
}
fn error(code: &'static str, message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new(code, message)
}
const MAX_EXPANDED: usize = 1024 * 1024;

fn registry_environment(
    value: Option<&Value>,
    registry: Option<&super::registry::RegistryTemplate>,
    managed: Option<&BTreeMap<String, String>>,
) -> Result<Option<Value>, CandidateError> {
    let Some(registry) = registry else {
        return Ok(value.cloned());
    };
    let refused = || {
        error(
            "execution_registry_environment",
            "Registry credentials require private service-scoped environment delivery; values omitted.",
        )
    };
    let mut value = value
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    if value.is_null() {
        value = Value::Object(Default::default());
    }
    for key in &registry.required_environment {
        if !managed
            .and_then(|values| values.get(key))
            .is_some_and(|value| !value.is_empty())
        {
            return Err(refused());
        }
        match &mut value {
            Value::Object(values) => {
                if values.get(key).is_some_and(|value| !value.is_null()) {
                    return Err(refused());
                }
                values.insert(key.clone(), Value::Null);
            }
            Value::Array(values) => {
                if values.iter().any(|value| {
                    value
                        .as_str()
                        .is_some_and(|value| value.starts_with(&format!("{key}=")))
                }) {
                    return Err(refused());
                }
                if !values.iter().any(|value| value.as_str() == Some(key)) {
                    values.push(Value::String(key.clone()));
                }
            }
            _ => return Err(refused()),
        }
    }
    Ok(Some(value))
}
/// Static diagnostics for a declaration with no supplied values. Project
/// identity is unknown until review, so even a default for that name cannot
/// be selected. This never consults the environment, dotenv or a provider.
pub fn preview_compose_text(text: &str) -> Option<String> {
    if text.encode_utf16().take(65537).count() > 65536 {
        return None;
    }
    Resolver {
        values: &BTreeMap::new(),
        remaining: MAX_EXPANDED,
        managed: Default::default(),
        unbound_project: true,
    }
    .resolve(text)
    .ok()
}

struct Resolver<'a> {
    unbound_project: bool,
    values: &'a BTreeMap<String, String>,
    remaining: usize,
    /// Names Hack delivers privately to the service being compiled. A reference
    /// to one must never silently resolve to its default or to an empty value.
    managed: std::collections::BTreeSet<String>,
}
/// Compose nesting such as `${A:-${B:-${C:-${D:-word}}}}` is bounded at four levels.
const MAX_INTERPOLATION_DEPTH: usize = 4;
fn variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn unsupported_interpolation() -> CandidateError {
    error(
        "execution_interpolation",
        "Only braced :+ and :- operators on explicit inputs, nested at most four levels, are supported.",
    )
}
/// Length of a braced expression body: `text` follows `${`; the body ends at the
/// `}` that closes it, counting nested `${` and skipping `$$` as review does.
fn braced_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 1usize;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"$$") {
            index += 2;
            continue;
        }
        if bytes[index..].starts_with(b"${") {
            depth += 1;
            index += 2;
            continue;
        }
        if bytes[index] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}
impl Resolver<'_> {
    fn charge(&mut self, text: &str) -> Result<(), CandidateError> {
        if text.contains('\0') || text.len() > self.remaining {
            return Err(error(
                "execution_input_budget",
                "Executable values contain NUL or exceed the 1 MiB expanded budget.",
            ));
        }
        self.remaining -= text.len();
        Ok(())
    }
    /// Append one piece of a default/alternative word. Nested words are built
    /// before the top-level `resolve` charges them, so every intermediate is
    /// bounded by the remaining budget here; the budget itself is charged once,
    /// when `resolve` appends the finished value.
    fn append(&self, result: &mut String, piece: &str) -> Result<(), CandidateError> {
        if piece.len() > self.remaining.saturating_sub(result.len()) {
            return Err(error(
                "execution_input_budget",
                "Executable values contain NUL or exceed the 1 MiB expanded budget.",
            ));
        }
        result.push_str(piece);
        Ok(())
    }
    fn owned(&self, name: &str) -> Result<(), CandidateError> {
        if self.managed.contains(name) {
            return Err(error(
                "execution_environment_owner",
                "A Compose reference names a Hack-managed service input; managed values are delivered privately and never interpolated or replaced by defaults. Values omitted.",
            ));
        }
        Ok(())
    }
    fn lookup(&self, name: &str) -> Result<&str, CandidateError> {
        if !variable(name) {
            return Err(error(
                "execution_interpolation",
                "Unsupported environment reference; use a valid variable name or supported braced literal-word operator.",
            ));
        }
        self.owned(name)?;
        let value = self.values.get(name).ok_or_else(|| error("execution_environment_missing", "An explicitly required runtime input was not supplied; ambient environment is not consulted."))?;
        if value.len() > self.remaining || value.contains('\0') {
            return Err(error(
                "execution_input_budget",
                "Supplied value exceeds the expanded budget or contains NUL.",
            ));
        }
        Ok(value)
    }
    /// Evaluate one braced body. `live` is false for a default/alternative word
    /// Compose would not select: it is still validated and checked for managed
    /// names, but missing inputs inside it are not required.
    fn expression(
        &mut self,
        expression: &str,
        depth: usize,
        live: bool,
    ) -> Result<String, CandidateError> {
        let Some((name, suffix)) = expression.split_once(':') else {
            if !live {
                if !variable(expression) {
                    return Err(unsupported_interpolation());
                }
                return self.owned(expression).map(|()| String::new());
            }
            return self.lookup(expression).map(str::to_owned);
        };
        if !variable(name)
            || suffix.is_empty()
            || (live && self.unbound_project && name == super::compose::COMPOSE_PROJECT_NAME)
        {
            return Err(unsupported_interpolation());
        }
        self.owned(name)?;
        let (operator, word) = if let Some(word) = suffix.strip_prefix('+') {
            ("+", word)
        } else if let Some(word) = suffix.strip_prefix('-') {
            ("-", word)
        } else {
            return Err(unsupported_interpolation());
        };
        let value = if live && self.values.contains_key(name) {
            self.lookup(name)?.to_owned()
        } else {
            String::new()
        };
        let selected = matches!((operator, value.is_empty()), ("+", false) | ("-", true));
        let word = self.word(word, depth, live && selected)?;
        Ok(match (operator, value.is_empty()) {
            ("+", false) | ("-", true) => word,
            ("+", true) => String::new(),
            _ => value,
        })
    }
    /// A default/alternative word: literal text, `$$` escapes and nested braced
    /// expressions only. Unbraced references and command substitution are refused.
    fn word(&mut self, text: &str, depth: usize, live: bool) -> Result<String, CandidateError> {
        let mut result = String::new();
        let mut rest = text;
        loop {
            let index = rest.find('$').unwrap_or(rest.len());
            let literal = &rest[..index];
            if literal.contains(['{', '}']) {
                return Err(unsupported_interpolation());
            }
            if live {
                self.append(&mut result, literal)?;
            }
            if index == rest.len() {
                return Ok(result);
            }
            rest = &rest[index + 1..];
            if let Some(tail) = rest.strip_prefix('$') {
                if live {
                    self.append(&mut result, "$")?;
                }
                rest = tail;
                continue;
            }
            let braced = rest
                .strip_prefix('{')
                .ok_or_else(unsupported_interpolation)?;
            if depth >= MAX_INTERPOLATION_DEPTH {
                return Err(unsupported_interpolation());
            }
            let end = braced_end(braced).ok_or_else(unsupported_interpolation)?;
            let value = self.expression(&braced[..end], depth + 1, live)?;
            self.append(&mut result, &value)?;
            rest = &braced[end + 1..];
        }
    }
    fn resolve(&mut self, text: &str) -> Result<String, CandidateError> {
        let mut result = String::new();
        let mut rest = text;
        while let Some(index) = rest.find('$') {
            self.charge(&rest[..index])?;
            result.push_str(&rest[..index]);
            rest = &rest[index + 1..];
            // A slash cannot start a variable. Keep the end anchor in /pattern$/,
            // consuming a second dollar only for Compose's explicit $$ escape.
            if rest.starts_with(['$', '/']) {
                self.charge("$")?;
                result.push('$');
                rest = rest.strip_prefix('$').unwrap_or(rest);
                continue;
            }
            let value = if let Some(braced) = rest.strip_prefix('{') {
                let end = braced_end(braced).ok_or_else(|| {
                    error("execution_interpolation", "Unclosed environment reference.")
                })?;
                rest = &braced[end + 1..];
                self.expression(&braced[..end], 1, true)?
            } else {
                let end = rest
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                let name = &rest[..end];
                rest = &rest[end..];
                self.lookup(name)?.to_owned()
            };
            self.charge(&value)?;
            result.push_str(&value);
        }
        self.charge(rest)?;
        result.push_str(rest);
        Ok(result)
    }
    fn extra_hosts(
        &mut self,
        value: Option<&Value>,
    ) -> Result<BTreeMap<String, String>, CandidateError> {
        let mut result = BTreeMap::new();
        for (hostname, target) in super::extra_host_entries(value)? {
            let hostname =
                crate::provider::publication::normalize_hostname(&self.resolve(&hostname)?)
                    .map_err(|_| {
                        error(
                            "invalid_extra_hosts",
                            "Resolved alias is not an exact DNS name.",
                        )
                    })?;
            let target = self.resolve(&target)?;
            if target != "host-gateway" || result.insert(hostname, target).is_some() {
                return Err(error(
                    "invalid_extra_hosts",
                    "Resolved aliases must be unique and target explicit host-gateway bindings.",
                ));
            }
        }
        Ok(result)
    }
    fn inherited(&mut self, key: &str) -> Result<String, CandidateError> {
        let value = self.lookup(key)?.to_owned();
        self.charge(&value)?;
        Ok(value)
    }
    fn argv(&mut self, value: Option<&Value>) -> Result<Option<Vec<String>>, CandidateError> {
        match value {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => tokenize(&self.resolve(s)?).map(Some),
            Some(Value::Array(values)) if values.len() <= 4096 => values
                .iter()
                .map(|v| {
                    self.resolve(v.as_str().ok_or_else(|| {
                        error("execution_argv", "Executable argv entries must be strings.")
                    })?)
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            _ => Err(error(
                "execution_argv",
                "Executable command must be a string or an argv list.",
            )),
        }
    }
    fn environment(
        &mut self,
        value: Option<&Value>,
        managed: Option<&BTreeMap<String, String>>,
    ) -> Result<(Vec<String>, BTreeMap<String, String>), CandidateError> {
        let pairs: Vec<(String, Option<String>)> = match value {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(values)) => values
                .iter()
                .map(|(key, value)| {
                    let value = match value {
                        Value::Null => None,
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        Value::Bool(b) => Some(b.to_string()),
                        _ => {
                            return Err(error(
                                "execution_environment",
                                "Environment values must be scalar.",
                            ));
                        }
                    };
                    Ok((key.clone(), value))
                })
                .collect::<Result<_, _>>()?,
            Some(Value::Array(values)) => values
                .iter()
                .map(|v| {
                    let text = v.as_str().ok_or_else(|| {
                        error(
                            "execution_environment",
                            "Environment list must contain strings.",
                        )
                    })?;
                    Ok(match text.split_once('=') {
                        Some((k, v)) => (k.into(), Some(v.into())),
                        None => (text.into(), None),
                    })
                })
                .collect::<Result<_, CandidateError>>()?,
            _ => return Err(error("execution_environment", "Invalid environment form.")),
        };
        let mut result = BTreeMap::new();
        let mut scoped = BTreeMap::new();
        for (key, value) in pairs {
            if !variable(&key) || result.contains_key(&key) || scoped.contains_key(&key) {
                return Err(error(
                    "execution_environment",
                    "Invalid or duplicate environment key.",
                ));
            }
            self.charge(&key)?;
            self.charge("=")?;
            if let Some(managed) = managed {
                if value.is_none() {
                    let value = managed.get(&key).ok_or_else(|| error(
                        "execution_environment_missing",
                        "A declared service environment input was not supplied for that service.",
                    ))?;
                    self.charge(value)?;
                    scoped.insert(key, value.clone());
                    continue;
                }
                if managed.contains_key(&key) {
                    return Err(error(
                        "execution_environment_owner",
                        "Managed values cannot replace Compose-owned environment values.",
                    ));
                }
            }
            let value = match value {
                Some(v) => self.resolve(&v)?,
                None => self.inherited(&key)?,
            };
            result.insert(key, value);
        }
        if managed.is_some_and(|values| values.len() != scoped.len()) {
            return Err(error(
                "execution_environment_owner",
                "Managed environment contains undeclared service inputs.",
            ));
        }
        Ok((
            result
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect(),
            scoped,
        ))
    }
}

/// Bounded Compose-compatible word splitting for ordinary argv strings. This never runs a shell.
/// Unquoted control syntax is deliberately refused rather than silently truncating the command.
fn tokenize(text: &str) -> Result<Vec<String>, CandidateError> {
    let fail = || {
        error(
            "execution_argv",
            "Unclosed quote, escape, control syntax or excessive argv; use an explicit argv list or an explicitly quoted shell command.",
        )
    };
    let mut result = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' && quote != Some('\'') {
            word.push(chars.next().ok_or_else(fail)?);
            started = true;
        } else if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            started = true;
        } else if quote.is_none() && matches!(ch, ';' | '&' | '|' | '<' | '>' | '`') {
            return Err(fail());
        } else if quote.is_none() && matches!(ch, ' ' | '\t' | '\r' | '\n') {
            if started {
                result.push(std::mem::take(&mut word));
                started = false;
                if result.len() > 4096 {
                    return Err(fail());
                }
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if quote.is_some() {
        return Err(fail());
    }
    if started {
        result.push(word);
    }
    if result.len() > 4096 {
        return Err(fail());
    }
    Ok(result)
}

/// Resolve non-secret values only from the caller's explicitly supplied interpolation map.
/// This legacy path can place values in argv and engine configuration: never supply credentials.
/// No process environment, dotenv file, shell or ambient credential lookup occurs.
/// The fresh plan must match `expected_plan`; parsing uses those exact Compose bytes. Building
/// images and env_file loading remain separate gates and are rejected here.
pub fn compile(
    candidate: &Candidate,
    options: PlanOptions<'_>,
    expected_plan: &str,
    supplied: &BTreeMap<String, String>,
) -> Result<ExecutionInputs, CandidateError> {
    compile_inner(candidate, options, expected_plan, supplied, None, None)
        .map(|result| result.executable)
}

/// Compile service-scoped managed values separately from public executable configuration.
/// Managed values must correspond exactly to bare/null environment declarations on active services.
/// They cannot interpolate commands, health checks, users or literal environment expressions.
/// This is an in-memory compilation boundary, not a provider lease or a runtime delivery operation.
pub fn compile_scoped(
    candidate: &Candidate,
    options: PlanOptions<'_>,
    expected_plan: &str,
    non_secret: &BTreeMap<String, String>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<ScopedExecutionInputs, CandidateError> {
    compile_inner(
        candidate,
        options,
        expected_plan,
        non_secret,
        Some(managed),
        None,
    )
}

/// Compile explicitly normalized declarations without persisting private values or
/// weakening source-path exclusions. Replans the exact supplied bytes against the
/// pinned original project/configuration and applies the same scoped-value rules.
/// Provider graph admission still needs to carry this explicit input through its
/// own revalidation; this API alone does not start services.
pub fn compile_scoped_normalized(
    candidate: &Candidate,
    options: super::NormalizedComposeOptions<'_>,
    expected_plan: &str,
    non_secret: &BTreeMap<String, String>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<ScopedExecutionInputs, CandidateError> {
    compile_inner(
        candidate,
        PlanOptions {
            branch: options.branch,
            project: options.project,
            compose_file: options.compose_file,
            profiles: options.profiles,
        },
        expected_plan,
        non_secret,
        Some(managed),
        Some(&options),
    )
}

/// Revalidate live normalized plan inputs (including original Compose, project registry
/// template, source budget, and source selection) against the pre-compiled review without
/// repeating full service/environment compilation. Used when normalized compilation runs
/// before foreground owner publication and must confirm live inputs have not changed
/// before admitting graph effects.
pub fn verify_normalized_inputs(
    candidate: &Candidate,
    options: super::NormalizedComposeOptions<'_>,
    compiled: &ScopedExecutionInputs,
) -> Result<(), CandidateError> {
    let review = super::plan_normalized(candidate, options)?;
    if review.plan_id != compiled.executable.review.plan_id
        || review.plan.source_limit_bytes != compiled.executable.review.plan.source_limit_bytes
        || review.plan.hostname_change_sha256
            != compiled.executable.review.plan.hostname_change_sha256
    {
        return Err(error(
            "execution_plan_changed",
            "Executable inputs no longer match the reviewed plan.",
        ));
    }
    if !review.plan.enrollment_compatible {
        return Err(error(
            "execution_incompatible",
            "Blocking review diagnostics prevent executable compilation.",
        ));
    }
    let path = source::resolve(
        &review.plan.source,
        &review.plan.source,
        &review.plan.compose_file,
        false,
    )?;
    let original = source::read_compose(&path)?;
    if format!("{:x}", crate::Hex(Sha256::digest(&original))) != options.expected_compose_sha256 {
        return Err(error(
            "execution_plan_changed",
            "Original Compose input changed after normalized review.",
        ));
    }
    if format!("{:x}", crate::Hex(Sha256::digest(options.compose_bytes)))
        != review.plan.compose_sha256
    {
        return Err(error(
            "execution_plan_changed",
            "Compose bytes changed after review.",
        ));
    }
    Ok(())
}

fn compile_inner(
    candidate: &Candidate,
    options: PlanOptions<'_>,
    expected_plan: &str,
    supplied: &BTreeMap<String, String>,
    managed: Option<&BTreeMap<String, BTreeMap<String, String>>>,
    normalized: Option<&super::NormalizedComposeOptions<'_>>,
) -> Result<ScopedExecutionInputs, CandidateError> {
    let review = if let Some(input) = normalized {
        super::plan_normalized(candidate, *input)?
    } else {
        plan(candidate, options)?
    };
    if review.plan_id != expected_plan {
        return Err(error(
            "execution_plan_changed",
            "Executable inputs no longer match the reviewed plan.",
        ));
    }
    if !review.plan.enrollment_compatible {
        return Err(error(
            "execution_incompatible",
            "Blocking review diagnostics prevent executable compilation.",
        ));
    }
    let path = source::resolve(
        &review.plan.source,
        &review.plan.source,
        &review.plan.compose_file,
        false,
    )?;
    let original = source::read_compose(&path)?;
    if normalized.is_some_and(|input| {
        format!("{:x}", crate::Hex(Sha256::digest(&original))) != input.expected_compose_sha256
    }) {
        return Err(error(
            "execution_plan_changed",
            "Original Compose input changed after normalized review.",
        ));
    }
    let bytes = normalized.map_or(original.as_slice(), |input| input.compose_bytes);
    if format!("{:x}", crate::Hex(Sha256::digest(bytes))) != review.plan.compose_sha256 {
        return Err(error(
            "execution_plan_changed",
            "Compose bytes changed after review.",
        ));
    }
    let value = yaml::parse(bytes)?;
    let raw = value["services"]
        .as_object()
        .ok_or_else(|| error("execution_services", "Missing reviewed services."))?;
    // Compose supplies its project name to interpolation. Review bound it to
    // the reviewed document, so no caller can substitute a different value.
    let bound;
    let supplied = match &review.plan.compose_project_name {
        Some(name) => {
            if supplied.contains_key(super::compose::COMPOSE_PROJECT_NAME) {
                return Err(error(
                    "execution_environment_owner",
                    "COMPOSE_PROJECT_NAME is bound to the reviewed Compose project name and cannot be supplied separately.",
                ));
            }
            let mut values = supplied.clone();
            values.insert(super::compose::COMPOSE_PROJECT_NAME.into(), name.clone());
            bound = values;
            &bound
        }
        None => supplied,
    };
    let mut resolver = Resolver {
        values: supplied,
        remaining: MAX_EXPANDED,
        managed: Default::default(),
        unbound_project: false,
    };
    if let Some(managed) = managed {
        for (name, values) in managed {
            if !review
                .plan
                .services
                .get(name)
                .is_some_and(|service| service.active)
                || values
                    .keys()
                    .any(|key| !variable(key) || supplied.contains_key(key))
            {
                return Err(error(
                    "execution_environment_owner",
                    "Managed inputs require active service ownership and separate interpolation names.",
                ));
            }
        }
    }
    let empty = BTreeMap::new();
    let mut managed_environment = BTreeMap::new();
    let mut services = BTreeMap::new();
    for (name, service) in &review.plan.services {
        if !service.active {
            continue;
        }
        if service.build.is_some() || !service.environment_files.is_empty() {
            return Err(error(
                "execution_input_unsupported",
                "Build and env_file inputs require separately qualified delivery.",
            ));
        }
        let raw = raw
            .get(name)
            .and_then(Value::as_object)
            .ok_or_else(|| error("execution_services", "Reviewed service is missing."))?;
        let private = managed.map(|values| values.get(name).unwrap_or(&empty));
        resolver.managed = private
            .map(|values| values.keys().cloned().collect())
            .unwrap_or_default();
        let health_test = if service.healthcheck.as_ref().is_some_and(|h| h.disabled) {
            Some(vec!["NONE".into()])
        } else if service
            .healthcheck
            .as_ref()
            .is_some_and(|h| h.native_http.is_some())
        {
            // A native probe decides readiness and the engine check is NONE, so
            // an authored command it replaced (HACK-2324) is never resolved.
            None
        } else {
            match raw.get("healthcheck").and_then(|h| h.get("test")) {
                Some(Value::String(s)) => Some(vec!["CMD-SHELL".into(), resolver.resolve(s)?]),
                Some(v) => resolver.argv(Some(v))?,
                None => None,
            }
        };
        let user = match raw.get("user") {
            None => None,
            Some(Value::String(s)) => Some(resolver.resolve(s)?),
            Some(Value::Number(n)) => Some(resolver.resolve(&n.to_string())?),
            _ => return Err(error("execution_user", "Unsupported service user.")),
        };
        let environment = registry_environment(
            raw.get("environment"),
            review
                .plan
                .registry
                .as_ref()
                .filter(|_| service.dependency_cache.is_some()),
            private,
        )?;
        let (environment, scoped) = resolver.environment(environment.as_ref(), private)?;
        let unsets = &service.environment_unsets;
        if unsets.iter().any(|key| {
            private.is_some_and(|values| values.contains_key(key))
                || review.plan.registry.as_ref().is_some_and(|registry| {
                    service.dependency_cache.is_some()
                        && registry.required_environment.contains(key)
                })
        }) {
            return Err(error(
                "execution_environment_owner",
                "Environment removals cannot overlap private or registry-required bindings; values omitted.",
            ));
        }
        let mut environment = environment;
        // Docker Engine Config.Env accepts bare names as explicit removals from
        // image defaults. These entries contain no value and need no launcher.
        environment.extend(unsets.iter().cloned());
        environment.sort();
        if !scoped.is_empty() {
            managed_environment.insert(name.clone(), scoped);
        }
        services.insert(
            name.clone(),
            ServiceInputs {
                command: resolver.argv(raw.get("command"))?,
                entrypoint: resolver.argv(raw.get("entrypoint"))?,
                environment,
                extra_hosts: resolver.extra_hosts(raw.get("extra_hosts"))?,
                health_test,
                user,
            },
        );
    }
    if source::read_compose(&path)? != original {
        return Err(error(
            "execution_plan_changed",
            "Compose changed while executable inputs were compiled.",
        ));
    }
    if review
        .plan
        .services
        .values()
        .any(|s| s.active && s.dependency_cache.is_some())
        && super::registry::read(&review.plan.source)? != review.plan.registry
    {
        return Err(error(
            "execution_registry_changed",
            "Registry configuration changed during executable compilation; values omitted.",
        ));
    }
    Ok(ScopedExecutionInputs {
        executable: ExecutionInputs {
            review,
            services,
            managed_environment_services: managed_environment.keys().cloned().collect(),
        },
        managed_environment,
    })
}

#[cfg(test)]
mod preflight_tests {
    use super::preview_compose_text;
    #[test]
    fn literal_end_anchors_charge_each_output_byte_once() {
        for text in ["$/", "$$/"] {
            let values = Default::default();
            let mut resolver = super::Resolver {
                unbound_project: false,
                values: &values,
                managed: Default::default(),
                remaining: 2,
            };
            assert_eq!(resolver.resolve(text).unwrap(), "$/");
            assert_eq!(resolver.remaining, 0);
            resolver.remaining = 1;
            assert_eq!(
                resolver.resolve(text).unwrap_err().code,
                "execution_input_budget"
            );
        }
    }

    #[test]
    fn only_static_compose_values_are_known_before_selection() {
        for (text, expected) in [
            ("$UNSET", None),
            ("${BAD:?unknown}", None),
            ("${COMPOSE_PROJECT_NAME:-fallback}", None),
            (
                "${MISSING:+${COMPOSE_PROJECT_NAME:-ignored}}name",
                Some("name"),
            ),
            ("${PREFIX:-${INNER:-host}}.test", Some("host.test")),
            ("$$HOST", Some("$HOST")),
            ("/ready$/", Some("/ready$/")),
            ("/ready$$/", Some("/ready$/")),
            ("/ready$/$MISSING", None),
            ("trailing$", None),
            ("$(date)", None),
            ("${EMPTY:+${BROKEN!}}", None),
        ] {
            assert_eq!(preview_compose_text(text).as_deref(), expected);
        }
        assert!(preview_compose_text(&"x".repeat(65537)).is_none());
    }
}

#[cfg(test)]
mod argv_tests {
    use super::*;
    #[test]
    fn command_words_match_recorded_compose_reference() {
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/compose-argv.json")).unwrap();
        for case in cases {
            let text = case["input"].as_str().unwrap();
            if case["candidate_refuses"].as_bool() == Some(true) {
                assert!(tokenize(text).is_err(), "{text:?}");
            } else {
                assert_eq!(
                    serde_json::json!(tokenize(text).unwrap()),
                    case["compose"],
                    "{text:?}"
                );
            }
        }
        assert!(tokenize(&"a ".repeat(4097)).is_err());
        assert!(tokenize("echo a && b").is_err());
        assert!(tokenize("echo `date`").is_err());
        assert_eq!(tokenize("echo \\; \\|").unwrap(), ["echo", ";", "|"]);
    }
}
