//! Colours and symbols. The colours are the terminal's own 16, so its theme
//! holds. A selected row and the borders need a shade next to its background,
//! which only the terminal knows: it is asked once, and until it answers (one
//! under mosh never does) they are reverse video and faint text.

use std::cmp::Ordering;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::Span;

/// xterm's OSC 11 query
/// (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>).
pub const ASK_BACKGROUND: &[u8] = b"\x1b]11;?\x1b\\";

pub const ACCENT: Color = Color::Blue;
pub const NEEDS: Color = Color::Yellow;
pub const GOOD: Color = Color::Green;
pub const BAD: Color = Color::Red;
pub const DIM: Style = Style::new().add_modifier(Modifier::DIM);
pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub const ASKS: &str = "?";
pub const DONE: &str = "✓";
pub const WRONG: &str = "!";
pub const WAITS: &str = "·";
pub const IDLE: &str = "○";
pub const NEXT: &str = "▸";
/// A quarter or less is left.
pub const LOW: &str = "▾";
pub const FULL: &str = "●";
pub const PAUSED: &str = "‖";
/// Full send is on.
pub const SENT: &str = "»";
/// Before the selected row.
pub const BAR: &str = "▌";

/// A PR that merged without the owner, and one they stepped in on.
pub const SQUARES: [&str; 2] = ["■", "□"];

/// `text`, of digits, `%` and `-`, three lines high.
pub fn large(text: &str) -> [String; 3] {
    let glyph = |c: char| match c {
        '0' => ["█▀█", "█ █", "▀▀▀"],
        '1' => ["▀█ ", " █ ", "▀▀▀"],
        '2' => ["▀▀█", "█▀▀", "▀▀▀"],
        '3' => ["▀▀█", " ▀█", "▀▀▀"],
        '4' => ["█ █", "▀▀█", "  ▀"],
        '5' => ["█▀▀", "▀▀█", "▀▀▀"],
        '6' => ["█▀▀", "█▀█", "▀▀▀"],
        '7' => ["▀▀█", "  █", "  ▀"],
        '8' => ["█▀█", "█▀█", "▀▀▀"],
        '9' => ["█▀█", "▀▀█", "▀▀▀"],
        '%' => ["▀ █", "▄▀ ", "▀ ▀"],
        _ => ["   ", "▀▀▀", "   "],
    };
    [0, 1, 2].map(|line| {
        let glyphs: Vec<_> = text.chars().map(|c| glyph(c)[line]).collect();
        glyphs.join(" ")
    })
}

/// A lane's five steps: those before `at` are done, `at` is under way.
pub fn dots(at: usize) -> [Span<'static>; 5] {
    [0, 1, 2, 3, 4].map(|step| match step.cmp(&at) {
        Ordering::Less => FULL.fg(GOOD),
        Ordering::Equal => "◐".fg(ACCENT),
        Ordering::Greater => "○".into(),
    })
}

pub fn spinner(frame: usize) -> &'static str {
    SPINNER[frame % SPINNER.len()]
}

#[derive(Default)]
pub struct Theme {
    background: Option<(u8, u8, u8)>,
    /// The answer, as crossterm reads it: `Alt+]`, then its text.
    answer: Option<String>,
}

impl Theme {
    pub fn takes(&mut self, key: &KeyEvent) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        let Some(answer) = &mut self.answer else {
            if alt && c == ']' && self.background.is_none() {
                self.answer = Some(String::new());
                return true;
            }
            return false;
        };
        let ends = (alt && c == '\\') || (key.modifiers == KeyModifiers::CONTROL && c == 'g');
        if ends {
            self.background = rgb(answer);
            self.answer = None;
            return true;
        }
        answer.push(c);
        let belongs = "11;rgb:".starts_with(answer.as_str()) || answer.starts_with("11;rgb:");
        if !belongs || answer.len() > 32 {
            self.answer = None;
        }
        belongs
    }

    fn shade(&self, percent: u16) -> Option<Color> {
        let (r, g, b) = self.background?;
        let light = u16::from(r) + u16::from(g) + u16::from(b) > 3 * 128;
        let to = if light { 0 } else { 255 };
        let mix = |c: u8| ((u16::from(c) * (100 - percent) + to * percent) / 100) as u8;
        let (r, g, b) = (mix(r), mix(g), mix(b));
        let full = std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit");
        Some(if full {
            Color::Rgb(r, g, b)
        } else {
            // The 256 colours' grey ramp: 24 steps from 8, 10 apart.
            let grey = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
            Color::Indexed(232 + (grey.saturating_sub(3) / 10).min(23) as u8)
        })
    }

    pub fn border(&self) -> Style {
        self.shade(22).map_or(DIM, |c| Style::new().fg(c))
    }

    /// Text beside what counts. Plain until the background is known: faint text is hard to read.
    pub fn grey(&self) -> Style {
        let shade = self.shade(60).map(|c| Style::new().fg(c));
        shade.unwrap_or_default()
    }

    pub fn selected(&self) -> Style {
        let shade = self.shade(12).map(|c| Style::new().bg(c));
        shade.unwrap_or(Style::reset().add_modifier(Modifier::REVERSED))
    }

    pub fn hover(&self) -> Style {
        let shade = self.shade(6).map(|c| Style::new().bg(c));
        shade.unwrap_or(Style::new().add_modifier(Modifier::UNDERLINED))
    }
}

/// `11;rgb:2828/2828/2828`, each channel one to four hex digits.
fn rgb(answer: &str) -> Option<(u8, u8, u8)> {
    let mut channels = answer.strip_prefix("11;rgb:")?.split('/').map(|c| {
        let max = 16_u32.checked_pow(c.len() as u32).filter(|m| *m > 1)? - 1;
        let n = u32::from_str_radix(c, 16).ok()?;
        Some((n * 255 / max) as u8)
    });
    Some((channels.next()??, channels.next()??, channels.next()??))
}
