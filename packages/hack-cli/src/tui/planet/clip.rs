//! The two generated clips contain single- and double-width glyphs and ANSI
//! foreground, background, inverse and reset attributes. Interpret those
//! into Ratatui cells instead of passing a frame through to the terminal.
use flate2::read::GzDecoder;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use std::io::{self, Read};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) const CUT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cut.gz"));
pub(super) const MASH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/mash.gz"));

#[derive(serde::Deserialize)]
pub(super) struct Clip {
    pub frames: Vec<String>,
}

impl Clip {
    pub fn decode(data: &[u8]) -> io::Result<Self> {
        let mut doc = Vec::new();
        GzDecoder::new(data)
            .take(16 * 1024 * 1024)
            .read_to_end(&mut doc)?;
        let clip: Self = serde_json::from_slice(&doc)?;
        if clip.frames.is_empty() {
            return Err(io::Error::other("Empty planet animation."));
        }
        Ok(clip)
    }
}

fn runs(line: &str, mut emit: impl FnMut(&str, Style)) {
    let mut style = Style::default();
    let mut segments = line.split("\x1b[");
    emit(segments.next().unwrap_or_default(), style);
    for segment in segments {
        let Some((codes, text)) = segment.split_once('m') else {
            continue;
        };
        for code in codes.split(';').filter_map(|s| s.parse::<u8>().ok()) {
            style = match code {
                0 => Style::default(),
                7 => style.add_modifier(Modifier::REVERSED),
                30..=37 => style.fg(Color::Indexed(code - 30)),
                40..=47 => style.bg(Color::Indexed(code - 40)),
                _ => style,
            }
        }
        emit(text, style)
    }
}

pub(super) fn render(buf: &mut Buffer, area: Rect, frame: &str) {
    let lines: Vec<_> = frame.lines().collect();
    let height = lines.len();
    let width = lines
        .iter()
        .map(|line| {
            let mut n = 0;
            runs(line, |text, _| n += text.width());
            n
        })
        .max()
        .unwrap_or_default();
    let top = height.saturating_sub(usize::from(area.height)) / 2;
    let left = width.saturating_sub(usize::from(area.width)) / 2;
    let pad_x = usize::from(area.width).saturating_sub(width) / 2;
    let pad_y = usize::from(area.height).saturating_sub(height) / 2;
    for (y, line) in lines
        .iter()
        .skip(top)
        .take(usize::from(area.height))
        .enumerate()
    {
        let mut x = pad_x;
        runs(line, |text, style| {
            for ch in text.chars() {
                if x >= left + usize::from(area.width) {
                    break;
                }
                let cells = ch.width().unwrap_or(0);
                if cells > 0 && x >= left && x + cells <= left + usize::from(area.width) {
                    let point = (area.x + (x - left) as u16, area.y + (pad_y + y) as u16);
                    buf[point].set_char(ch).set_style(style);
                }
                x += cells;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_frames_fit_the_terminal_alphabet() {
        for (data, count) in [(CUT, 200), (MASH, 300)] {
            let clip = Clip::decode(data).unwrap();
            assert_eq!(clip.frames.len(), count);
            for line in clip.frames.iter().flat_map(|s| s.lines()) {
                runs(line, |text, _| {
                    assert!(text.chars().all(|c| matches!(c.width(), Some(1 | 2))))
                });
            }
        }
    }
    #[test]
    fn clipping_never_emits_half_a_wide_glyph() {
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        render(&mut buf, area, "漢字語");
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(1, 0)].symbol(), "字");
        assert_eq!(buf[(3, 0)].symbol(), " ");
    }

    #[test]
    fn a_center_crop_keeps_style_from_before_the_left_edge() {
        let area = Rect::new(3, 1, 2, 1);
        let mut buf = Buffer::empty(area);
        render(&mut buf, area, "1234\n\x1b[7;31;45mabc\x1b[0md\n5678\n");
        assert_eq!(buf[(3, 1)].symbol(), "b");
        assert_eq!(buf[(4, 1)].symbol(), "c");
        assert_eq!(buf[(4, 1)].fg, Color::Indexed(1));
        assert_eq!(buf[(4, 1)].bg, Color::Indexed(5));
        assert!(buf[(4, 1)].modifier.contains(Modifier::REVERSED));
    }
}
