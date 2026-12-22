//! The welcome screen. The name decrypts itself out of hex noise, left to right, in a cyan-to-violet
//! gradient; a scanline runs over it; then a short boot log types out what ah knows at start (version,
//! login, cached answers, bonus week) and a bar fills. About 1.2 s. Any key skips it; AH_NO_SPLASH=1 turns
//! it off. Nothing here asks AH anything: the log only reads local state.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};

use crate::ui;

const FRAME: Duration = Duration::from_millis(30);
/// Every letter has locked by this frame.
const DECRYPT_END: usize = 18;
/// The scanline runs over the logo from this frame, one row per frame.
const SCAN_START: usize = 18;
const SUBTITLE_START: usize = 12;
/// The boot log: one line every `BOOT_STEP` frames from `BOOT_START`.
const BOOT_START: usize = 20;
const BOOT_STEP: usize = 3;
const BAR_START: usize = 20;
const BAR_END: usize = 36;
const NOTICE_START: usize = 34;
const LAST_FRAME: usize = 40;
/// How long the finished screen stays before the app opens (any key cuts it short).
const HOLD: Duration = Duration::from_millis(700);
const BAR_WIDTH: usize = 32;

/// "AH-CLI" in a block font with a box-drawing shadow. Original lettering of the project's name.
const GLYPHS: [[&str; 6]; 6] = [
    [" █████╗ ", "██╔══██╗", "███████║", "██╔══██║", "██║  ██║", "╚═╝  ╚═╝"],
    ["██╗  ██╗", "██║  ██║", "███████║", "██╔══██║", "██║  ██║", "╚═╝  ╚═╝"],
    ["       ", "       ", "██████╗", "╚═════╝", "       ", "       "],
    [" ██████╗", "██╔════╝", "██║     ", "██║     ", "╚██████╗", " ╚═════╝"],
    ["██╗     ", "██║     ", "██║     ", "██║     ", "███████╗", "╚══════╝"],
    ["██╗", "██║", "██║", "██║", "██║", "╚═╝"],
];
const LOGO_ROWS: usize = 6;
const NOISE: &[u8] = b"0123456789abcdef#$%&*+=<>/\\|";

// ------------------------------------------------------------------------- what the log says

/// The facts in the boot log, read once from local state.
pub struct Info {
    version: String,
    session: String,
    cache: usize,
    week: String,
}

impl Info {
    fn now() -> Info {
        let start = crate::cache::week_start(crate::api::now());
        let date = crate::cache::date;
        Info {
            version: env!("CARGO_PKG_VERSION").to_string(),
            session: if crate::api::is_logged_in() { "logged in".into() } else { "anonymous (6 in the app to log in)".into() },
            cache: crate::cache::disk_entries(),
            week: format!("{} – {}", date(start), date(start + 6.0 * 86400.0)),
        }
    }

    fn lines(&self) -> [(&'static str, String); 4] {
        [
            ("version", format!("ah-cli {} · AGPL-3.0-or-later", self.version)),
            ("session", self.session.clone()),
            ("cache", format!("{} answers on disk", self.cache)),
            ("bonus", format!("week of {}", self.week)),
        ]
    }
}

// ------------------------------------------------------------------------- drawing

/// One line of cells, each a character and its SGR style ("" for none).
type Line = Vec<(char, String)>;

fn fg(r: u8, g: u8, b: u8) -> String {
    if ui::truecolor() { format!("38;2;{r};{g};{b}") } else { format!("38;5;{}", ui::rgb_to_256(r, g, b)) }
}

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0)).round() as u8
}

/// Cyan on the left to violet on the right; `dark` for the shadow.
fn gradient(t: f32, dark: bool) -> String {
    let (r, g, b) = (lerp(0, 168, t), lerp(229, 85, t), lerp(255, 247, t));
    if dark { fg(r / 3 + 10, g / 3 + 10, b / 3 + 20) } else { fg(r, g, b) }
}

const GREEN: (u8, u8, u8) = (80, 250, 160);
const AMBER: (u8, u8, u8) = (255, 196, 70);
const GREY: (u8, u8, u8) = (110, 120, 135);
const LIGHT: (u8, u8, u8) = (200, 210, 225);

fn ink((r, g, b): (u8, u8, u8)) -> String {
    fg(r, g, b)
}

fn text(line: &mut Line, s: &str, style: &str) {
    line.extend(s.chars().map(|ch| (ch, style.to_string())));
}

/// A small integer hash, so the noise is random-looking but the same on every run (and testable).
fn hash(a: usize, b: usize, c: usize) -> usize {
    let mut h = (a as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (b as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ c as u64;
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (h ^ (h >> 32)) as usize
}

/// The logo as rows of characters.
fn logo() -> Vec<Vec<char>> {
    (0..LOGO_ROWS)
        .map(|r| GLYPHS.iter().map(|g| g[r]).collect::<Vec<_>>().join(" ").chars().collect())
        .collect()
}

/// When the cell at column `x` of `width` becomes noise, and when it locks into its letter.
fn timing(x: usize, row: usize, width: usize) -> (usize, usize) {
    let lock = 1 + x * (DECRYPT_END - 6) / width.max(1) + hash(x, row, 7) % 5;
    (lock.saturating_sub(3 + hash(x, row, 11) % 4), lock.min(DECRYPT_END))
}

fn logo_line(row: usize, chars: &[char], f: usize) -> Line {
    let width = chars.len();
    let scan = f.checked_sub(SCAN_START) == Some(row);
    chars
        .iter()
        .enumerate()
        .map(|(x, &ch)| {
            if ch == ' ' {
                return (' ', String::new());
            }
            let (appear, lock) = timing(x, row, width);
            let t = x as f32 / width.max(1) as f32;
            if f < appear {
                (' ', String::new())
            } else if f < lock {
                let n = NOISE[hash(x, row, f) % NOISE.len()] as char;
                let fresh = f + 1 >= lock; // about to lock: brighter
                (n, ink(if fresh { LIGHT } else { (40, 150, 110) }))
            } else if scan {
                (ch, if ch == '█' { fg(240, 255, 255) } else { gradient(t, false) })
            } else {
                (ch, gradient(t, ch != '█'))
            }
        })
        .collect()
}

/// The first `n` characters of `s`.
fn typed(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// One frame of the welcome screen; every frame has the same number of lines. `compact` leaves out the big
/// logo (for narrow terminals).
fn frame(f: usize, info: &Info, compact: bool) -> Vec<String> {
    let mut lines: Vec<Line> = vec![];
    if compact {
        let mut l = Line::new();
        text(&mut l, "▓▒░ ", &gradient(0.0, false));
        text(&mut l, "ah-cli", &format!("1;{}", gradient(0.5, false)));
        lines.push(l);
    } else {
        for (row, chars) in logo().iter().enumerate() {
            lines.push(logo_line(row, chars, f));
        }
    }
    lines.push(Line::new());

    // subtitle, typed with a cursor
    let subtitle = "groceries in your terminal";
    let mut l = Line::new();
    if f >= SUBTITLE_START {
        let n = (f - SUBTITLE_START) * 3;
        text(&mut l, "▸ ", &gradient(0.0, false));
        text(&mut l, &typed(subtitle, n), &format!("1;{}", ink(LIGHT)));
        if n < subtitle.chars().count() {
            text(&mut l, "▌", &gradient(0.3, false));
        }
    }
    lines.push(l);
    lines.push(Line::new());

    // boot log: "[ .. ]" while a line types, then "[ ok ]"
    for (i, (label, value)) in info.lines().iter().enumerate() {
        let mut l = Line::new();
        let start = BOOT_START + i * BOOT_STEP;
        if f >= start {
            let full = format!("{label:<9}{value}");
            let n = (f - start) * 14;
            let done = n >= full.chars().count();
            text(&mut l, "[ ", &ink(GREY));
            if done {
                text(&mut l, "ok", &format!("1;{}", ink(GREEN)));
            } else {
                text(&mut l, "..", &ink(AMBER));
            }
            text(&mut l, " ] ", &ink(GREY));
            let shown = typed(&full, n);
            let lab = typed(&shown, 9);
            let val: String = shown.chars().skip(9).collect();
            text(&mut l, &lab, &ink(GREY));
            text(&mut l, &val, &ink(LIGHT));
        }
        lines.push(l);
    }
    lines.push(Line::new());

    // progress bar
    let mut l = Line::new();
    if f >= BAR_START {
        let p = ((f - BAR_START) as f32 / (BAR_END - BAR_START) as f32).min(1.0);
        let filled = (p * BAR_WIDTH as f32).round() as usize;
        for i in 0..BAR_WIDTH {
            let t = i as f32 / BAR_WIDTH as f32;
            let style = if i < filled { gradient(t, false) } else { ink((45, 52, 64)) };
            text(&mut l, "━", &style);
        }
        if p >= 1.0 {
            text(&mut l, " ready", &format!("1;{}", ink(GREEN)));
        } else {
            text(&mut l, &format!(" {:>3}%", (p * 100.0) as u32), &ink(GREY));
        }
    }
    lines.push(l);
    lines.push(Line::new());

    // the notice
    for s in ["Unofficial solo project: not made,", "maintained or sponsored by Albert Heijn"] {
        let mut l = Line::new();
        if f >= NOTICE_START {
            text(&mut l, s, &ink(GREY));
        }
        lines.push(l);
    }
    lines.iter().map(render).collect()
}

/// A line of cells as text with colour codes (none without colour).
fn render(line: &Line) -> String {
    let colour = ui::color_enabled();
    let mut out = String::new();
    let mut cur = "";
    for (ch, style) in line {
        if colour && style != cur {
            out += "\x1b[0m";
            if !style.is_empty() {
                out += &format!("\x1b[{style}m");
            }
            cur = style;
        }
        out.push(*ch);
    }
    if colour && !cur.is_empty() {
        out += "\x1b[0m";
    }
    out.trim_end().to_string()
}

fn logo_width() -> usize {
    logo().first().map(Vec::len).unwrap_or(0)
}

/// Columns the screen needs: the logo, or the longest log line.
fn needed_width(info: &Info) -> usize {
    let log = info.lines().iter().map(|(_, v)| 7 + 9 + v.chars().count()).max().unwrap_or(0);
    logo_width().max(log).max(BAR_WIDTH + 7)
}

/// The finished welcome screen, for when there's no animation.
pub fn welcome() -> String {
    let info = Info::now();
    let compact = needed_width(&info) + 2 > ui::term_width();
    let mut out = String::from("\n");
    for l in frame(LAST_FRAME, &info, compact) {
        out += &format!(" {l}\n");
    }
    out.push('\n');
    out
}

// ------------------------------------------------------------------------- playing

/// Animate only on a real, coloured terminal with room for it, unless AH_NO_SPLASH is set.
fn animate(info: &Info) -> bool {
    let (w, h) = terminal::size().map(|(w, h)| (w as usize, h as usize)).unwrap_or((0, 0));
    ui::color_enabled()
        && std::io::stdin().is_terminal()
        && std::env::var_os("AH_NO_SPLASH").is_none()
        && w >= needed_width(info) + 2
        && h > frame(0, info, false).len() + 2
}

/// How the animation ended.
#[derive(PartialEq)]
enum End {
    Played,
    /// A key skipped the rest.
    Skipped,
    /// Ctrl-C or q: don't open the app.
    Quit,
}

/// Wait up to `d` for a key press (it's swallowed).
fn key_within(d: Duration) -> Option<End> {
    if !event::poll(d).unwrap_or(false) {
        return None;
    }
    match event::read() {
        Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
            let quit = k.code == KeyCode::Char('q')
                || (k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL));
            Some(if quit { End::Quit } else { End::Skipped })
        }
        _ => None,
    }
}

/// Step through the frames, calling `show` for each.
fn run_frames(mut show: impl FnMut(usize)) -> End {
    let started = Instant::now();
    let mut f = 0;
    loop {
        show(f);
        if f >= LAST_FRAME {
            return End::Played;
        }
        let next = started + FRAME * (f as u32 + 1);
        if let Some(end) = key_within(next.saturating_duration_since(Instant::now())) {
            return end;
        }
        f = ((started.elapsed().as_millis() / FRAME.as_millis()) as usize).max(f + 1).min(LAST_FRAME);
    }
}

/// Raw mode and a hidden cursor while the animation runs (`ah splash`).
struct Raw;

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), cursor::Show);
        let _ = terminal::disable_raw_mode();
    }
}

/// Play the animation in place, in the normal screen (`ah splash`), or print the finished screen.
pub fn play() {
    let info = Info::now();
    if !animate(&info) || terminal::enable_raw_mode().is_err() {
        print!("{}", welcome());
        return;
    }
    let _raw = Raw;
    let mut out = std::io::stdout();
    let _ = execute!(out, cursor::Hide);
    let h = frame(0, &info, false).len();
    // make room, then draw every frame over the same lines
    let _ = write!(out, "\r\n{}\x1b[{}A", "\r\n".repeat(h), h);
    let draw = |f: usize| {
        let mut s = String::new();
        for (i, l) in frame(f, &info, false).iter().enumerate() {
            s += if i == 0 { "\r " } else { "\r\n " };
            s += l;
            s += "\x1b[K";
        }
        s += &format!("\x1b[{}A\r", h - 1);
        let mut out = std::io::stdout();
        let _ = out.write_all(s.as_bytes());
        let _ = out.flush();
    };
    if run_frames(draw) != End::Played {
        draw(LAST_FRAME);
    }
    let _ = write!(out, "\x1b[{}B\r\n\r\n", h - 1);
    let _ = out.flush();
}

/// Play the animation centred on the full screen (the app's alternate screen, already in raw mode), then
/// hold the finished screen for a moment. Any key skips it; false when it was Ctrl-C or q (quit instead).
pub fn play_fullscreen() -> bool {
    let info = Info::now();
    if !animate(&info) {
        return true;
    }
    let (w, h) = terminal::size().map(|(w, h)| (w as usize, h as usize)).unwrap_or((80, 24));
    let height = frame(0, &info, false).len();
    let top = h.saturating_sub(height) / 2;
    let left = " ".repeat(w.saturating_sub(needed_width(&info)) / 2);
    let show = |f: usize| {
        let mut lines = vec![String::new(); top];
        lines.extend(frame(f, &info, false).into_iter().map(|l| format!("{left}{l}")));
        crate::tui::draw(&lines);
    };
    match run_frames(show) {
        End::Played => key_within(HOLD) != Some(End::Quit),
        End::Skipped => true,
        End::Quit => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        Info { version: "9.9.9".into(), session: "anonymous".into(), cache: 42, week: "21 dec – 27 dec".into() }
    }

    fn plain(f: usize, compact: bool) -> Vec<String> {
        frame(f, &info(), compact).iter().map(|l| ui::strip(l)).collect()
    }

    #[test]
    fn glyphs_are_rectangular() {
        for g in GLYPHS {
            let w = g[0].chars().count();
            assert!(g.iter().all(|r| r.chars().count() == w), "every row of a letter has the same width");
        }
        assert!(logo().iter().all(|r| r.len() == logo_width()));
    }

    #[test]
    fn the_finished_screen_shows_everything() {
        let done = plain(LAST_FRAME, false);
        let all = done.join("\n");
        for want in ["groceries in your terminal", "[ ok ] version", "ah-cli 9.9.9", "42 answers on disk", "21 dec – 27 dec", "ready"] {
            assert!(all.contains(want), "missing {want:?}");
        }
        assert!(all.contains("Unofficial solo project") && all.contains("sponsored by Albert Heijn"));
        for (row, chars) in logo().iter().enumerate() {
            let want: String = chars.iter().collect();
            assert_eq!(done[row], want.trim_end(), "logo row {row}");
        }
    }

    #[test]
    fn the_logo_decrypts_out_of_noise() {
        let first = plain(0, false);
        assert!(!first[..LOGO_ROWS].iter().any(|r| r.contains('█')), "no letters yet in the first frame");
        let locked = plain(DECRYPT_END, false);
        let done = plain(LAST_FRAME, false);
        assert_eq!(locked[..LOGO_ROWS], done[..LOGO_ROWS], "every letter has locked by DECRYPT_END");
        let middle = plain(DECRYPT_END / 2, false).join("");
        assert!(middle.chars().any(|c| c.is_ascii() && NOISE.contains(&(c as u8))), "noise while decrypting");
    }

    #[test]
    fn frames_keep_their_height_and_repeat() {
        let h = plain(0, false).len();
        assert!((0..=LAST_FRAME).all(|f| plain(f, false).len() == h), "the animation redraws in place");
        assert_eq!(plain(7, false), plain(7, false), "the same on every run");
        assert_eq!(plain(LAST_FRAME, true).len(), h - LOGO_ROWS + 1);
    }

    #[test]
    fn the_log_types_before_it_says_ok() {
        let typing = plain(BOOT_START, false).join("\n");
        assert!(typing.contains("[ .. ]") && !typing.contains("[ ok ]"));
        assert_eq!(plain(LAST_FRAME, false).iter().filter(|l| l.starts_with("[ ok ]")).count(), 4);
    }

    #[test]
    fn compact_screen_keeps_the_notice() {
        let all = plain(LAST_FRAME, true).join("\n");
        assert!(all.contains("ah-cli") && all.contains("sponsored by Albert Heijn") && !all.contains('█'));
    }
}
