//! The Config section list: which top-level keys each section owns, the line
//! each section starts on in Source, and the section under the cursor.

use super::{
    json::{self, Lines, Node},
    validate::DocKind,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Section {
    #[default]
    Overview,
    Services,
    Lifecycle,
    Settings,
    Requirements,
    NotCommitted,
}

impl Section {
    pub const EDITABLE: [Self; 5] = [
        Self::Overview,
        Self::Services,
        Self::Lifecycle,
        Self::Settings,
        Self::Requirements,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Services => "Services and routes",
            Self::Lifecycle => "Lifecycle",
            Self::Settings => "Settings",
            Self::Requirements => "Requirements",
            Self::NotCommitted => "Not committed",
        }
    }

    /// The section a top-level key belongs to. Env keys belong to the Env
    /// tab and `schema_version` to no section, so both return `None`.
    pub fn of_key(key: &str, kind: DocKind) -> Option<Self> {
        match (key, kind) {
            ("schema_version" | "environment" | "env", _) => None,
            (
                "services" | "jobs" | "routes" | "storage" | "profiles" | "networks" | "configs"
                | "secrets" | "host_bindings" | "source",
                DocKind::Native,
            ) => Some(Self::Services),
            ("host", DocKind::Native) | ("lifecycle" | "startup", DocKind::Legacy) => {
                Some(Self::Lifecycle)
            }
            ("tools" | "requires", _) => Some(Self::Requirements),
            _ => Some(Self::Settings),
        }
    }
}

/// Where each section starts in the draft (1-based line of its first key).
pub fn start_lines(text: &str, root: &Node) -> Vec<(Section, usize)> {
    let kind = DocKind::detect(root);
    let index = Lines::new(text);
    let mut lines: Vec<(Section, usize)> = Vec::new();
    for member in root.members() {
        let Some(section) = Section::of_key(&member.key, kind) else {
            continue;
        };
        let line = index.line(member.key_span.start);
        match lines.iter_mut().find(|(known, _)| *known == section) {
            Some((_, first)) => *first = (*first).min(line),
            None => lines.push((section, line)),
        }
    }
    lines
}

/// The section whose top-level key holds `offset`, for highlighting the
/// section list while the cursor moves in Source.
pub fn at_offset(root: &Node, offset: usize) -> Option<Section> {
    let kind = DocKind::detect(root);
    root.members()
        .iter()
        .find(|member| member.span().contains(&offset))
        .and_then(|member| Section::of_key(&member.key, kind))
}

/// The top-level keys of the draft that belong to `section`, in file order.
pub fn keys(root: &Node, section: Section) -> Vec<&json::Member> {
    let kind = DocKind::detect(root);
    root.members()
        .iter()
        .filter(|member| Section::of_key(&member.key, kind) == Some(section))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_lines_scale_with_the_file() {
        // Each key's line comes from an index, not a rescan of the file.
        let keys: Vec<String> = (0..60_000).map(|i| format!("\"k{i}\": {i}")).collect();
        let text = format!("{{\"name\": \"x\",\n{}}}", keys.join(",\n"));
        let root = json::parse(&text).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(start_lines(&text, &root), [(Section::Settings, 1)]);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn sections_follow_the_format() {
        let native = "{\n  \"schema_version\": 1,\n  \"name\": \"acme-web\",\n  \"services\": {},\n  \"routes\": {},\n  \"host\": {},\n  \"environment\": {}\n}";
        let root = json::parse(native).unwrap();
        assert_eq!(
            start_lines(native, &root),
            vec![
                (Section::Settings, 3),
                (Section::Services, 4),
                (Section::Lifecycle, 6)
            ]
        );
        let offset = native.find("\"host\"").unwrap() + 2;
        assert_eq!(at_offset(&root, offset), Some(Section::Lifecycle));
        assert_eq!(
            at_offset(&root, native.find("\"environment\"").unwrap()),
            None
        );

        let legacy = "{\"name\": \"acme-web\", \"lifecycle\": {}, \"startup\": [], \"tools\": {}, \"services\": {}}";
        let root = json::parse(legacy).unwrap();
        let lifecycle: Vec<&str> = keys(&root, Section::Lifecycle)
            .iter()
            .map(|m| m.key.as_str())
            .collect();
        assert_eq!(lifecycle, vec!["lifecycle", "startup"]);
        assert_eq!(keys(&root, Section::Requirements).len(), 1);
        // A legacy file has no services of its own; an unknown key is a setting.
        assert_eq!(
            Section::of_key("services", DocKind::Legacy),
            Some(Section::Settings)
        );
    }
}
