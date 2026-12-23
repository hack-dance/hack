//! Limit local classification to plain operands and unambiguous refusals.
//! Option clusters, subcommand options, module dispatch and Unicode folding
//! require the full evaluator. Never turn an undecided argv into a recipe.
use super::{Defer, RULES, Read, Value};

fn listed(values: &Value, token: &str) -> bool {
    values
        .as_array()
        .is_some_and(|all| all.iter().any(|v| v == token))
}

fn basename(arg: &str) -> &str {
    arg.rsplit('/').next().unwrap_or_default()
}

fn program(arg: &str) -> Read<String> {
    if !basename(arg).is_ascii() {
        return Err(Defer);
    }
    let raw = basename(arg).to_ascii_lowercase();
    let name = raw.strip_suffix(".exe").unwrap_or(&raw);
    let name = name
        .strip_suffix("-dbg")
        .or_else(|| name.strip_suffix("-intel64"))
        .unwrap_or(name);
    // A version suffix may turn an otherwise unknown token into a known
    // evaluator. Strip the initial digit and any following digits or dots.
    let mut end = name.len();
    for _ in 0..2 {
        if matches!(
            name.as_bytes().get(end.wrapping_sub(1)),
            Some(b'd' | b'm' | b't')
        ) {
            end -= 1
        }
    }
    let suffix = &name[..end];
    let start = suffix
        .trim_end_matches(|c: char| c == '.' || c.is_ascii_digit())
        .len();
    let Some(first) = suffix[start..].find(|c: char| c.is_ascii_digit()) else {
        return Ok(name.to_owned());
    };
    let stem = &name[..start + first];
    let stem = stem.strip_suffix('-').unwrap_or(stem);
    Ok(if stem.is_empty() { name } else { stem }.to_owned())
}

fn plain(arg: &str) -> bool {
    !arg.is_empty()
        && !arg.starts_with('-')
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"./_-".contains(&b))
}

fn evaluates(name: &str, rest: &[&str]) -> Read<bool> {
    let programs = &RULES["programs"];
    if listed(&programs["always"], name) {
        return Ok(true);
    }
    if name.starts_with("git-") {
        return Err(Defer);
    }
    let spec = &programs["evaluators"][name];
    if spec.is_null() {
        return Ok(false);
    }
    if spec["evaluatesOperands"] == true {
        return Ok(!rest.is_empty());
    }
    // Both sides can be mixed case (for example cmd /C and PHP -B).
    // Leave clusters and attached values to the full option parser.
    if spec["flags"].as_array().is_some_and(|flags| {
        flags
            .iter()
            .filter_map(Value::as_str)
            .any(|flag| rest.iter().any(|arg| flag.eq_ignore_ascii_case(arg)))
    }) {
        return Ok(true);
    }
    if rest.iter().any(|arg| !plain(arg)) || name == "git" {
        return Err(Defer);
    }
    if rest
        .iter()
        .any(|arg| listed(&spec["words"], &arg.to_ascii_lowercase()))
        || spec["codeOperandsAfter"]
            .as_u64()
            .is_some_and(|n| rest.len() as u64 > n)
    {
        return Ok(true);
    }
    Ok(match rest.first() {
        None => spec["needsOperand"] == true,
        Some(arg) => listed(&spec["subcommands"], &arg.to_ascii_lowercase()),
    })
}

pub(super) fn inline(raw: &Value) -> Read<bool> {
    let Some(argv) = raw
        .as_array()
        .and_then(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
    else {
        return Ok(false);
    };
    if argv.first().is_some_and(|arg| !basename(arg).is_ascii())
        || argv.iter().any(|arg| {
            listed(&RULES["programs"]["shell"], arg) || arg.contains("$(") || arg.contains('`')
        })
    {
        return Ok(true);
    }
    if argv.len() > 64 {
        return Err(Defer);
    }
    let mut unsure = false;
    for (index, arg) in argv.iter().enumerate() {
        match program(arg).and_then(|name| evaluates(&name, &argv[index + 1..])) {
            Ok(true) => return Ok(true),
            Ok(false) => (),
            Err(_) => unsure = true,
        }
    }
    if unsure { Err(Defer) } else { Ok(false) }
}
