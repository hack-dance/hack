//! Engine stdout and stderr are independent byte streams. Assemble a line
//! before decoding UTF-8. Frames may split a code point or a line.
use crate::log_pipe::{entry, stamp_prefix};
use serde_json::{Value, json};
use std::io;

const LINE_LIMIT: usize = 64 * 1024;
// Each UTF-16 unit occupies at most three bytes of UTF-8. Keep enough
// for a split code point plus the optional initial UTF-8 BOM.
const MAX_RETAINED_BYTES: usize = LINE_LIMIT * 3 + 7;

#[derive(Default)]
pub(crate) struct Lines {
    retained: Vec<u8>,
    truncated: bool,
    started: bool,
    stamp: Option<String>,
}

pub(crate) struct Line {
    pub text: String,
    pub timestamp: Option<String>,
    pub truncated: bool,
    pub partial: bool,
}

impl Lines {
    pub fn append(
        &mut self,
        bytes: &[u8],
        timestamp: Option<&str>,
        mut emit: impl FnMut(Line) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.retained.is_empty() && !self.truncated {
            self.stamp = timestamp.map(str::to_owned);
        }
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let data = part.strip_suffix(b"\n").unwrap_or(part);
            let available = MAX_RETAINED_BYTES - self.retained.len();
            self.retained
                .extend_from_slice(&data[..data.len().min(available)]);
            self.truncated |= data.len() > available;
            if data.len() != part.len() {
                emit(self.take(false))?;
            }
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Option<Line> {
        (!self.retained.is_empty() || self.truncated).then(|| self.take(true))
    }

    fn take(&mut self, partial: bool) -> Line {
        let input = if self.started {
            &self.retained[..]
        } else {
            self.retained
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.retained)
        };
        self.started = true;
        let decoded = String::from_utf8_lossy(input);
        let mut text = String::with_capacity(decoded.len().min(LINE_LIMIT));
        let mut units = 0;
        for c in decoded.chars() {
            units += c.len_utf16();
            if units > LINE_LIMIT {
                self.truncated = true;
                break;
            }
            text.push(c);
        }
        if self.truncated {
            text.push_str(" [truncated]");
        }
        if partial {
            text.push_str(" [partial]");
        }
        self.retained.clear();
        Line {
            text,
            timestamp: self.stamp.take(),
            truncated: std::mem::take(&mut self.truncated),
            partial,
        }
    }
}

impl Line {
    pub fn entry(&self, service: &str, stream: &str) -> Value {
        let (stamp, payload) = stamp_prefix(&self.text);
        let mut entry = json!({"source":"native","raw":format!("{service} | {}",self.text),"stream":stream,"service":service});
        if let Some(ts) = self.timestamp.as_deref().or(stamp) {
            entry["timestamp"] = ts.into();
        }
        if self.truncated {
            entry["truncated"] = true.into();
        }
        if self.partial {
            entry["partial"] = true.into();
        }
        entry::payload(&mut entry, payload);
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_unicode_and_independent_tail_metadata() {
        let mut stdout = Lines::default();
        let mut stderr = Lines::default();
        let stamp = "2026-03-01T09:10:11.123456789Z";
        let mut seen = Vec::new();
        for byte in "\u{feff}ready ✓\n\n".as_bytes() {
            stdout
                .append(&[*byte], Some(stamp), |line| {
                    seen.push(line);
                    Ok(())
                })
                .unwrap();
        }
        stderr.append(&[0xf0], None, |_| panic!()).unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].text, "ready ✓");
        assert_eq!(seen[0].timestamp.as_deref(), Some(stamp));
        assert_eq!(seen[1].text, "");
        assert!(stdout.finish().is_none());
        assert_eq!(stderr.finish().unwrap().text, "� [partial]");
        assert!(stderr.finish().is_none());
    }

    #[test]
    fn retain_a_bounded_prefix_and_resume_on_the_next_line() {
        let mut stream = Lines::default();
        stream
            .append(&vec![b'x'; LINE_LIMIT - 1], None, |_| panic!())
            .unwrap();
        stream
            .append("🍏".repeat(LINE_LIMIT).as_bytes(), None, |_| panic!())
            .unwrap();
        assert_eq!(stream.retained.len(), MAX_RETAINED_BYTES);
        let mut got = vec![];
        stream
            .append(b"\nrest", None, |line| {
                got.push(line);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            got[0].text,
            format!("{} [truncated]", "x".repeat(LINE_LIMIT - 1))
        );
        let tail = stream.finish().unwrap();
        assert_eq!(tail.text, "rest [partial]");
        assert!(!tail.truncated);
        assert!(tail.partial);
    }

    #[test]
    fn structured_and_plain_lines_use_the_public_log_shape() {
        let mut lines = Lines::default();
        let mut output = vec![];
        lines.append(b"2026-02-03T04:05:06Z {\"level\":50,\"msg\":\"failed\",\"n\":1,\"ok\":false,\"ts\":1,\"nested\":{}}\nplain\n",None,
            |line| {output.push(line.entry("web-1","stderr"));Ok(())}).unwrap();
        assert_eq!(output[0]["timestamp"], "2026-02-03T04:05:06Z");
        assert_eq!(output[0]["message"], "failed");
        assert_eq!(output[0]["fields"], json!({"n":"1","ok":"false"}));
        assert_eq!(output[0]["level"], "error");
        assert_eq!(
            output[1],
            json!({"source":"native","service":"web-1","stream":"stderr","message":"plain","raw":"web-1 | plain"})
        );
    }
}
