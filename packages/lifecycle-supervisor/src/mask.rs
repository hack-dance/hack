//! Streaming multi-pattern redaction. Retain only a possible match prefix
//! across reads. Overlapping matches are merged before masking, so a long
//! repeated value never makes us rewrite its whole length for each byte.
use std::collections::VecDeque;
use zeroize::Zeroize;

#[derive(Default)]
struct Node {
    child: u32,
    sibling: u32,
    fail: u32,
    depth: u32,
    matched: u32,
    byte: u8,
}

pub struct Matcher {
    first: [u32; 256],
    nodes: Vec<Node>,
}
impl Drop for Matcher {
    fn drop(&mut self) {
        for node in &mut self.nodes {
            node.byte.zeroize()
        }
        self.first.zeroize()
    }
}
impl Matcher {
    pub fn new(values: &[String]) -> Self {
        Self::build(values, 6)
    }
    pub fn for_hooks(values: &[String]) -> Self {
        Self::build(values, 1)
    }
    fn build(values: &[String], min: usize) -> Self {
        let mut m = Self {
            first: [0; 256],
            nodes: vec![Node::default()],
        };
        for secret in values.iter().filter(|s| s.len() >= min) {
            let mut at = 0;
            for b in secret.bytes() {
                let next = m.edge(at, b);
                if next != 0 {
                    at = next;
                    continue;
                }
                let node = Node {
                    byte: b,
                    sibling: m.nodes[at].child,
                    depth: m.nodes[at].depth + 1,
                    ..Default::default()
                };
                let index = m.nodes.len() as u32;
                if at == 0 {
                    m.first[b as usize] = index
                }
                m.nodes[at].child = index;
                m.nodes.push(node);
                at = index as usize;
            }
            m.nodes[at].matched = m.nodes[at].depth;
        }
        let mut queue = VecDeque::from([0]);
        while let Some(at) = queue.pop_front() {
            let mut c = m.nodes[at].child as usize;
            while c != 0 {
                let fail = if at == 0 {
                    0
                } else {
                    m.step(m.nodes[at].fail as usize, m.nodes[c].byte)
                };
                m.nodes[c].fail = fail as u32;
                m.nodes[c].matched = m.nodes[c].matched.max(m.nodes[fail].matched);
                queue.push_back(c);
                c = m.nodes[c].sibling as usize;
            }
        }
        m
    }
    fn edge(&self, at: usize, b: u8) -> usize {
        if at == 0 {
            return self.first[b as usize] as usize;
        }
        let mut next = self.nodes[at].child as usize;
        while next != 0 && self.nodes[next].byte != b {
            next = self.nodes[next].sibling as usize
        }
        next
    }
    fn step(&self, mut at: usize, b: u8) -> usize {
        loop {
            let next = self.edge(at, b);
            if next != 0 || at == 0 {
                return next;
            }
            at = self.nodes[at].fail as usize;
        }
    }
}

#[derive(Default)]
pub struct Buffer {
    state: usize,
    pending: Vec<u8>,
}
impl Drop for Buffer {
    fn drop(&mut self) {
        self.pending.zeroize()
    }
}
impl Buffer {
    pub fn push(&mut self, m: &Matcher, bytes: &[u8]) {
        let begin = self.pending.len();
        self.pending.extend_from_slice(bytes);
        if m.nodes.len() == 1 {
            return;
        }
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        for (i, b) in bytes.iter().enumerate() {
            self.state = m.step(self.state, *b);
            let len = m.nodes[self.state].matched as usize;
            if len == 0 {
                continue;
            }
            let end = begin + i + 1;
            let mut start = end - len;
            while ranges.last().is_some_and(|r| r.end >= start) {
                if let Some(prev) = ranges.pop() {
                    start = start.min(prev.start)
                }
            }
            ranges.push(start..end)
        }
        for range in ranges {
            self.pending[range].fill(b'*')
        }
    }
    pub fn ready(&self, m: &Matcher, finished: bool) -> &[u8] {
        if finished {
            return &self.pending;
        }
        let mut state = self.state;
        while state != 0 && m.nodes[state].child == 0 {
            state = m.nodes[state].fail as usize
        }
        let len = self.pending.len() - m.nodes[state].depth as usize;
        &self.pending[..utf8_boundary(&self.pending[..len])]
    }
    pub fn consume(&mut self, n: usize) {
        self.pending.drain(..n);
    }
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

// Invalid data is still counted and will be withheld on projection. Only
// move a boundary if the last code point can be continued in the next range.
pub fn utf8_boundary(data: &[u8]) -> usize {
    let mut i = data.len();
    while i > 0 && data.len() - i < 3 && data[i - 1] & 0xc0 == 0x80 {
        i -= 1
    }
    if i == 0 {
        return 0;
    }
    let width = match data[i - 1] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    };
    if i - 1 + width > data.len() {
        i - 1
    } else {
        data.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_split_preserves_overlapping_matches_and_multibyte_text() {
        let m = Matcher::new(&[
            "abcdef".into(),
            "efghij".into(),
            "defghi".into(),
            "abcdefghi".into(),
            "short".into(),
        ]);
        let input = "🙂abcdefghij-short abcde".as_bytes();
        for split in 1..=input.len() {
            let mut buf = Buffer::default();
            let mut out = Vec::new();
            for chunk in input.chunks(split) {
                buf.push(&m, chunk);
                let data = buf.ready(&m, false);
                assert!(std::str::from_utf8(data).is_ok());
                out.extend_from_slice(data);
                buf.consume(data.len());
            }
            out.extend_from_slice(buf.ready(&m, true));
            assert_eq!(out, "🙂**********-short abcde".as_bytes());
        }
    }
    #[test]
    fn repeated_prefixes_survive_a_complete_match_followed_by_another() {
        let m = Matcher::new(&["a".repeat(16384)]);
        let mut buf = Buffer::default();
        let mut n = 0;
        for _ in 0..32 {
            buf.push(&m, &[b'a'; 8192]);
            let data = buf.ready(&m, false);
            assert!(data.iter().all(|b| *b == b'*'));
            n += data.len();
            buf.consume(data.len());
            assert!(buf.len() < 16384)
        }
        let data = buf.ready(&m, true);
        assert!(data.iter().all(|b| *b == b'*'));
        assert_eq!(n + data.len(), 32 * 8192)
    }
}
