//! Derive the alternative browser name from an already published managed
//! project origin. The name alone does not authorize a request.

use crate::provider::publication::normalize_hostname;

/// Preserve the instance prefix already selected by the compiler. Custom
/// origins and OAuth aliases do not define a project namespace here.
fn stem(dev: &str) -> Option<&str> {
    dev.strip_suffix(".hack.local")
        .or_else(|| dev.strip_suffix(".hack"))
}

pub fn alias(service: &str, dev: &str) -> Option<String> {
    let stem = stem(dev)?;
    if service.contains('.') || service.is_empty() {
        return None;
    }
    normalize_hostname(&format!("{service}.{stem}.localhost")).ok()
}

/// Only a declared project site or one of its subdomains can supply
/// the managed project name. Never infer a branch from a service key.
pub(crate) fn project_site<'a>(host: &'a str, project: Option<&str>) -> Option<&'a str> {
    let labels = stem(host)?;
    match project {
        Some(dev) if host == dev => Some(host),
        Some(dev) => host
            .split_once('.')
            .map(|(_, suffix)| suffix)
            .filter(|suffix| *suffix == dev && stem(dev).is_some_and(|s| !s.is_empty())),
        None if !labels.contains('.') => Some(host),
        None => None,
    }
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
