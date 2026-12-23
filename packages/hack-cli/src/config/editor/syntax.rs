use super::*;
use crate::inputs::Unique;

pub(super) fn issue(raw: &str) -> Option<Value> {
    let (line, duplicate) = match serde_json::from_str::<Unique>(raw) {
        Ok(_) if raw.trim_start().starts_with('{') => return None,
        Ok(_) => (1, false),
        Err(err) => (
            err.line().max(1),
            err.to_string().starts_with("duplicate field"),
        ),
    };
    let message = if duplicate {
        "Each JSON field must appear once."
    } else {
        "Expected a valid JSON object."
    };
    Some(json!({"layer":"1","path":[],"line":line,"code":"E_CONFIG_PARSE","message":message}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_duplicate_at_any_depth() {
        assert_eq!(
            issue("{\"a\":[{\"x\":1,\n\"\\u0078\":2}]}").unwrap()["line"],
            2
        );
        assert!(issue(r#"{"x":[null,true,1,-1,0.3,{"x":"x"}]}"#).is_none());
    }
}
