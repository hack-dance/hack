//! Resolve editing locations in the original YAML. Alias expansion is useful
//! for the display model but would lose comments and shared node identities.
use super::*;
use saphyr_parser::{Event, Parser, Span};

pub(super) struct Node {
    pub line: usize,
    pub shared: bool,
    pub start: usize,
    pub end: usize,
    pub key: usize,
    pub flow: bool,
    pub children: IndexMap<String, Self>,
}
impl Node {
    pub fn get(&self, name: &str) -> Option<&Self> {
        self.children.get(name)
    }
    pub fn protected(&self) -> bool {
        self.shared || self.children.values().any(|n| n.shared)
    }
    pub fn parse(text: &str) -> Option<Self> {
        let offsets: Vec<_> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        let mut used = BTreeSet::new();
        if text.contains('*') {
            for item in Parser::new_from_str(text) {
                if let Event::Alias(id) = item.ok()?.0 {
                    used.insert(id);
                }
            }
        }
        let mut events = Parser::new_from_str(text)
            .map_while(Result::ok)
            .filter(|(e, _)| !matches!(e, Event::StreamStart | Event::DocumentStart(_)));
        let first = events.next()?;
        let node = Self::read(text, &offsets, &used, &mut events, first, 0)?;
        matches!(events.next()?.0, Event::DocumentEnd).then_some(node)
    }

    fn read<'a>(
        text: &str,
        offsets: &[usize],
        used: &BTreeSet<usize>,
        events: &mut impl Iterator<Item = (Event<'a>, Span)>,
        first: (Event<'a>, Span),
        depth: usize,
    ) -> Option<Self> {
        if depth > 96 {
            return None;
        }
        let (event, span) = first;
        let start = *offsets.get(span.start.index())?;
        let end = *offsets.get(span.end.index())?;
        let mut node = Self {
            line: span.start.line(),
            start,
            end,
            key: start,
            shared: false,
            flow: false,
            children: IndexMap::new(),
        };
        let mapping = matches!(event, Event::MappingStart(..));
        match event {
            Event::Alias(_) => node.shared = true,
            Event::Scalar(_, style, id, _) => {
                node.shared = used.contains(&id);
                node.end = privacy::scalar_end(text, start, end, style)?;
            }
            Event::MappingStart(id, _) | Event::SequenceStart(id, _) => {
                node.shared = used.contains(&id);
                node.flow = text.as_bytes().get(start) == Some(if mapping { &b'{' } else { &b'[' });
                loop {
                    let (token, mark) = events.next()?;
                    if matches!(token, Event::MappingEnd | Event::SequenceEnd) {
                        node.end = if node.flow {
                            *offsets.get(mark.end.index())?
                        } else {
                            node.children.last().map_or(start, |(_, n)| n.end)
                        };
                        break;
                    }
                    let key_start = *offsets.get(mark.start.index())?;
                    let (key, first) = if mapping {
                        let Event::Scalar(key, ..) = token else {
                            return None;
                        };
                        (key.into_owned(), events.next()?)
                    } else {
                        (node.children.len().to_string(), (token, mark))
                    };
                    let mut child = Self::read(text, offsets, used, events, first, depth + 1)?;
                    child.key = key_start;
                    if node.children.insert(key, child).is_some() {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        Some(node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_positions_keep_quotes_unicode_and_comments() {
        let doc = "# café\nservices:\n  web:\n    image: 'shop' # current\n    ports: [80, 81]\n    labels:\n      - caddy=shop.hack # host\n      - caddy.reverse_proxy={{upstreams 80}}\n  db: {}\n";
        let root = Node::parse(doc).unwrap();
        let nodes = root.get("services").unwrap();
        let web = nodes.get("web").unwrap();
        let value = |n: &Node| &doc[n.start..n.end];
        assert_eq!(value(web.get("image").unwrap()), "'shop'");
        assert_eq!(value(web.get("ports").unwrap()), "[80, 81]");
        let labels = web.get("labels").unwrap();
        assert_eq!(value(labels.get("0").unwrap()), "caddy=shop.hack");
        assert_eq!(value(nodes.get("db").unwrap()), "{}");
        assert!(value(web).ends_with("{{upstreams 80}}"));
    }
}
