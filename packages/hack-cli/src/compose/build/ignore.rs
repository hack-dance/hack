//! Docker patterns start at the context root. A matching directory also
//! excludes its descendants. A negation can reach *inside* a private
//! directory without matching the directory itself.
use crate::settings;
use globset::{GlobBuilder, GlobMatcher};
use std::path::Path;

fn glob(pattern: &str) -> Option<GlobMatcher> {
    // Braces have no special meaning in Docker ignore files.
    GlobBuilder::new(&pattern.replace('{', r"\{").replace('}', r"\}"))
        .literal_separator(true)
        .build()
        .ok()
        .map(|glob| glob.compile_matcher())
}

struct Rule {
    exclude: bool,
    matcher: GlobMatcher,
    parts: Vec<GlobMatcher>,
}
impl Rule {
    fn parse(line: &str) -> Option<Self> {
        if line.starts_with('#') {
            return None;
        }
        let line = line.trim();
        let exception = line.strip_prefix('!');
        let name = exception.unwrap_or(line).trim();
        let absolute = settings::absolute(&Path::new("/").join(name))?;
        let pat = absolute.strip_prefix("/").ok()?.to_str()?;
        if pat.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        if exception.is_some() {
            for part in pat.split('/').take_while(|p| !p.contains("**")) {
                parts.push(glob(part)?);
            }
        }
        Some(Self {
            exclude: exception.is_none(),
            matcher: glob(pat)?,
            parts,
        })
    }
    fn reaches(&self, member: &str) -> bool {
        !self.exclude
            && self
                .parts
                .iter()
                .zip(member.split('/'))
                .all(|(matcher, name)| matcher.is_match(name))
    }
}

pub(super) struct Ignore(Vec<Rule>);

impl Ignore {
    pub fn parse(text: &str) -> Self {
        Self(text.lines().filter_map(Rule::parse).collect())
    }

    pub fn excludes(&self, member: &str) -> bool {
        self.0
            .iter()
            .rev()
            .find(|rule| {
                Path::new(member)
                    .ancestors()
                    .take_while(|p| !p.as_os_str().is_empty())
                    .any(|p| rule.matcher.is_match(p))
            })
            .is_some_and(|rule| rule.exclude)
    }

    pub fn exception(&self, member: &str) -> bool {
        self.0.iter().any(|rule| rule.reaches(member))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_from_the_root_and_follows_exceptions_into_directories() {
        let rules = Ignore::parse("/.hack/\n!.hack/.env.example\n!.hack/.int*/x\n!");
        assert!(rules.excludes(".hack/.env"));
        assert!(!rules.excludes(".hack/.env.example"));
        assert!(!rules.excludes("src/.hack/.env"));
        assert!(rules.exception(".hack/.internal"));
        assert!(!rules.exception(".hack/.branch"));
        assert!(Ignore::parse("**\n!**/a").exception("repo/.hack/.internal"));
    }

    #[test]
    fn private_names_follow_the_project_policy() {
        let names = super::super::private_names(&crate::private_files::load());
        for name in [
            ".env",
            ".env.state.json",
            ".internal",
            "hack.env.prod.local.yaml",
            ".hack-staging",
            "tickets",
        ] {
            assert!(names.excludes(name), "{name}");
        }
        for name in [
            ".env.sample",
            ".env.dist",
            ".env.example",
            ".env.template",
            "hack.env.default.yaml",
            ".Env",
            "src",
        ] {
            assert!(!names.excludes(name), "{name}");
        }
    }
}
