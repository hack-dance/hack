//! Decode one bounded Docker cp response in memory. Nothing is extracted.
const BLOCK: usize = 512;

fn field(data: &[u8]) -> Option<&str> {
    std::str::from_utf8(data.split(|&v| v == 0).next()?).ok()
}
fn octal(data: &[u8]) -> Option<usize> {
    let s = field(data)?.trim();
    s.bytes().all(|b| matches!(b, b'0'..=b'7')).then_some(())?;
    usize::from_str_radix(s, 8).ok()
}
fn decimal(s: &str) -> Option<usize> {
    s.bytes().all(|v| v.is_ascii_digit()).then_some(())?;
    s.parse().ok()
}

#[derive(Default)]
struct Pax<'a> {
    path: Option<&'a str>,
    size: Option<usize>,
}
impl<'a> Pax<'a> {
    fn consume(&mut self, mut raw: &'a [u8]) -> Option<()> {
        while !raw.is_empty() {
            let space = raw.iter().position(|&ch| ch == b' ')?;
            let n = decimal(std::str::from_utf8(&raw[..space]).ok()?)?;
            let part = std::str::from_utf8(raw.get(space + 1..n)?)
                .ok()?
                .strip_suffix('\n')?;
            let (key, value) = part.split_once('=')?;
            match key {
                "path" => self.path = Some(value),
                "size" => self.size = Some(decimal(value)?),
                "" => return None,
                _ => (),
            }
            raw = &raw[n..];
        }
        Some(())
    }
}

pub(crate) fn root(mut data: &[u8]) -> Option<&[u8]> {
    let mut pax = Pax::default();
    loop {
        let header = data.get(..BLOCK)?;
        let checksum = header
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    *c as usize
                }
            })
            .sum::<usize>();
        if octal(&header[148..156])? != checksum {
            return None;
        }
        let tag = header[156];
        let recorded = octal(&header[124..136])?;
        let length = if tag == b'x' {
            recorded
        } else {
            pax.size.unwrap_or(recorded)
        };
        let payload = &data[BLOCK..];
        let body = payload.get(..length)?;
        data = payload
            .get(length.div_ceil(BLOCK) * BLOCK..)
            .unwrap_or_default();
        if tag == b'x' {
            pax.consume(body)?;
            continue;
        }
        let name = pax.path.unwrap_or(field(&header[..100])?);
        return (matches!(tag, 0 | b'0')
            && name.trim_end_matches('/').rsplit('/').next() == Some("root.crt")
            && length <= 65536
            && data.iter().all(|c| *c == 0))
        .then_some(body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(name: &str, tag: u8, body: &[u8]) -> Vec<u8> {
        let mut data = vec![0; BLOCK + body.len().div_ceil(BLOCK) * BLOCK];
        data[..name.len()].copy_from_slice(name.as_bytes());
        data[156] = tag;
        data[124..136].copy_from_slice(format!("{:011o}\0", body.len()).as_bytes());
        data[148..156].fill(32);
        let checksum: usize = data[..BLOCK].iter().map(|v| *v as usize).sum();
        data[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
        data[BLOCK..BLOCK + body.len()].copy_from_slice(body);
        data
    }
    #[test]
    fn docker_copy_accepts_only_one_matching_regular_file() {
        let ok = entry("root.crt", b'0', b"cert");
        assert_eq!(root(&ok).unwrap(), b"cert");
        let mut attrs = entry("info", b'x', b"17 path=root.crt\n");
        attrs.extend(entry("ignored", 0, b"cert"));
        assert_eq!(root(&attrs).unwrap(), b"cert");
        let mut twice = ok.clone();
        twice.extend_from_slice(&ok);
        let mut bad = ok.clone();
        bad[31] = 255;
        for denied in [
            twice,
            bad,
            entry("root.crt", b'2', b"cert"),
            entry("root.crt", b'0', &vec![0; 65537]),
            entry("other", 0, b""),
            entry("info", b'x', b"0 impossible\n"),
            ok[..514].to_vec(),
        ] {
            assert!(root(&denied).is_none());
        }
    }
}
