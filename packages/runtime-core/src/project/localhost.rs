//! Browser-only alternative for a managed project origin. The caller must
//! publish this name on the same route before offering it to a browser.

use crate::provider::publication::normalize_hostname;

/// Preserve the instance prefix already selected by the compiler. Custom
/// origins and OAuth aliases do not define a project namespace here.
pub fn alias(service: &str, dev: &str) -> Option<String> {
    let stem = dev
        .strip_suffix(".hack.local")
        .or_else(|| dev.strip_suffix(".hack"))?;
    if service.contains('.') || service.is_empty() {
        return None;
    }
    normalize_hostname(&format!("{service}.{stem}.localhost")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_keep_the_instance_and_never_guess_a_custom_suffix() {
        assert_eq!(
            alias("web", "shop.hack.local").as_deref(),
            Some("web.shop.localhost")
        );
        assert_eq!(
            alias("API", "work.shop.hack").as_deref(),
            Some("api.work.shop.localhost")
        );
        for host in [
            "shop.hack.gy",
            "shop.example",
            "shop.hack.local.evil",
            "localhost",
            ".hack",
        ] {
            assert_eq!(alias("web", host), None);
        }
        for key in ["", ".app", "my.app", "a_b", "-web", &"x".repeat(64)] {
            assert_eq!(alias(key, "shop.hack.local"), None);
        }
    }
}
