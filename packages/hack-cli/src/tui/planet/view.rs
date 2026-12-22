use super::clip;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style, Stylize},
    widgets::{Block, BorderType, Clear, Paragraph},
};

const INK: Color = Color::Rgb(189, 252, 240);
const BORDER: Color = Color::Rgb(82, 255, 217);
const PINK: Color = Color::Rgb(255, 106, 213);
const DARK: Color = Color::Rgb(10, 21, 17);
const VIDEO: Color = Color::Rgb(5, 10, 11);

fn border(f: &mut Frame, area: Rect, bg: Color) -> Rect {
    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::new().fg(BORDER).bold())
        .bg(bg);
    let inner = block.inner(area);
    f.render_widget(block, area);
    inner
}

fn text(f: &mut Frame, area: Rect, at: u16, value: &str, color: Color, center: bool) {
    if at >= area.height {
        return;
    }
    let line = Paragraph::new(value).fg(color);
    let line = if center { line.centered().bold() } else { line };
    f.render_widget(line, Rect::new(area.x, area.y + at, area.width, 1));
}

fn wave(tick: u32, period: f64, offset: f64) -> f64 {
    ((f64::from(tick) / period + offset).sin() + 1.0) * 0.5
}

fn bar(n: u16, value: f64) -> String {
    let count = (f64::from(n) * value).round() as usize;
    format!(
        "{}{}",
        "█".repeat(count),
        "░".repeat(usize::from(n) - count)
    )
}

// The display is a deterministic decoration. It never reads network,
// session or host information.
struct Noise(u32);
impl Noise {
    fn next(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        ((u64::from(self.0) * u64::from(n)) >> 32) as u32
    }
    fn line(&mut self, n: u16, alphabet: &[u8]) -> String {
        (0..n)
            .map(|_| alphabet[self.next(alphabet.len() as u32) as usize] as char)
            .collect()
    }
}

const HEX: &[u8] = b"0123456789ABCDEF";

fn panel(f: &mut Frame, mut area: Rect, tick: u32, seed: u32) {
    let mut rng = Noise(seed.wrapping_add(tick.wrapping_mul(97)));
    let mut section = |title: &str, lines: &[String], accent: Color| {
        let h = (lines.len() as u16 + 3).min(area.height);
        if h >= 3 {
            let inner = border(f, Rect { height: h, ..area }, Color::Rgb(6, 17, 13));
            text(f, inner, 0, title, accent, true);
            for (i, line) in lines.iter().enumerate() {
                text(f, inner, i as u16 + 1, line, INK, false);
            }
        }
        let step = (h + 1).min(area.height);
        area.y += step;
        area.height -= step;
    };
    let width = area.width.saturating_sub(14);
    section(
        "CONNECTION",
        &[
            "CONNECTED".into(),
            format!("IP: 172.16.55.{}", 100 + rng.next(30)),
            "NODE: LOCALHOST".into(),
            "UPLINK: ONLINE".into(),
            format!("PING: {}ms", 18 + rng.next(12)),
        ],
        PINK,
    );
    if tick % 18 < 6 {
        section(
            "ALERT",
            &[
                "LAUNCHING VIRUS".into(),
                "TARGET: MAINFRAME".into(),
                "STATUS: LIVE".into(),
            ],
            Color::Rgb(255, 123, 123),
        );
    }
    section(
        "UPLOAD",
        &[
            "UPLOADING VIRUS".into(),
            format!("CHUNK {}/99", 10 + rng.next(90)),
            format!("DATA {}", bar(width, wave(tick, 4.0, 0.0))),
            format!("VERIFY {}", bar(width, wave(tick, 6.0, 1.4))),
            "SENDING...".into(),
        ],
        PINK,
    );
    let trace = (0..5)
        .map(|_| format!("> {}", rng.line(width + 6, HEX)))
        .collect::<Vec<_>>();
    section("TRACE", &trace, PINK);
    for row in 0..area.height {
        text(
            f,
            area,
            row,
            &rng.line(area.width, b"01#*+/\\=-_:;.,"),
            Color::Rgb(55, 214, 164),
            false,
        );
    }
}

fn overlay(f: &mut Frame, area: Rect, tick: u32) {
    if tick % 28 >= 6 || area.height < 11 || area.width < 30 {
        return;
    }
    let w = 52.min(area.width - 4);
    let popup = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - 7) / 2,
        w,
        7,
    );
    f.render_widget(Clear, popup);
    let inner = border(f, popup, Color::Rgb(4, 11, 8));
    let title = [
        "ACCESS GRANTED",
        "UPLINK STABLE",
        "LAUNCHING VIRUS",
        "TRACE ACTIVE",
    ][(tick % 4) as usize];
    text(f, inner, 0, title, PINK, true);
    let live = title.contains("VIRUS");
    let lines = [
        format!("REMOTE NODE: 10.45.100.{}", 120 + tick % 80),
        format!(
            "SESSION KEY: {}",
            Noise(tick.wrapping_add(91)).line(12, HEX)
        ),
        format!(
            "UPLOAD: {}",
            bar(inner.width.saturating_sub(16).max(10), wave(tick, 5.0, 0.0))
        ),
        format!("STATUS: {}", if live { "LIVE" } else { "ONLINE" }),
    ];
    for (i, line) in lines.iter().enumerate() {
        text(
            f,
            inner,
            i as u16 + 1,
            line,
            if i == 2 && live {
                Color::Rgb(255, 212, 121)
            } else {
                INK
            },
            false,
        );
    }
}

pub(super) fn draw(f: &mut Frame, frame: &str, tick: u32, seed: u32) {
    let size = f.area();
    if size.width < 70 || size.height < 18 {
        text(f, size, 0, "HACK THE PLANET", INK, true);
        if size.height > 1 {
            text(f, size, size.height - 1, "CTRL+C TO EXIT", BORDER, true);
            clip::render(
                f.buffer_mut(),
                Rect::new(size.x, size.y + 1, size.width, size.height - 2),
                frame,
            );
        }
        return;
    }
    let inner = border(f, size, DARK);
    text(f, inner, 0, "HACK THE PLANET", INK, true);
    let pulse = ["|", "/", "-", "\\"][(tick % 4) as usize];
    let link = 40 + (wave(tick, 4.0, 0.0) * 60.0) as u32;
    text(
        f,
        inner,
        inner.height - 1,
        &format!(
            "CTRL+C TO EXIT  {pulse} LINK {link}%  TRACE {}",
            tick % 9999
        ),
        Color::Rgb(123, 215, 196),
        false,
    );
    let mut body = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 2);
    if inner.width >= 90 {
        let w = ((u32::from(inner.width) * 26 / 100) as u16).clamp(24, 34);
        body.width -= w + 2;
        panel(
            f,
            Rect::new(body.right() + 2, body.y, w, body.height),
            tick,
            seed,
        );
    }
    let w = ((u32::from(body.width) * 4 / 5) as u16).clamp(36, body.width - 4);
    let h = ((u32::from(body.height) * 38 / 100) as u16)
        .max(12)
        .min(body.height - 3);
    let video = border(
        f,
        Rect::new(body.x + (body.width - w) / 2, body.y + 1, w, h),
        VIDEO,
    );
    clip::render(f.buffer_mut(), video, frame);
    overlay(f, body, tick);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    #[test]
    fn transitions_at_both_layout_thresholds_keep_chrome_inside_the_viewport() {
        for (w, h) in [
            (1, 1),
            (16, 2),
            (44, 15),
            (69, 18),
            (70, 17),
            (70, 18),
            (91, 24),
            (92, 24),
            (180, 55),
        ] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            for tick in [0, 7, 19, 27] {
                term.draw(|f| draw(f, "one\ntwo\nthree", tick, 17)).unwrap();
                let buffer = term.backend().buffer();
                let rows = buffer
                    .content
                    .chunks(w.into())
                    .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
                    .collect::<Vec<_>>();
                assert_eq!(rows.len(), usize::from(h));
                if w >= 16 && h >= 2 {
                    let all = rows.join("\n");
                    assert!(all.contains("HACK THE PLANET"));
                    assert!(all.contains("CTRL+C TO EXIT"));
                    assert_eq!(all.contains("CONNECTION"), w >= 92 && h >= 18);
                    assert_eq!(
                        all.contains("ACCESS GRANTED"),
                        tick == 0 && w >= 70 && h >= 18
                    );
                }
            }
        }
    }
}
