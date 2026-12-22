//! The welcome banner of the interactive shell, and its animated version: the cart rolls in with its
//! wheels turning, groceries drop into the basket, the text types itself and a glint runs over the
//! cart. Any key skips it; AH_NO_SPLASH=1 turns it off.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::{cursor, execute, terminal};

use crate::ui::{self, BLUE, BOLD, DIM, c};

/// Original art (deliberately not AH's logo).
const BANNER: &str = include_str!("../ascii-banner.txt");

const FRAME: Duration = Duration::from_millis(30);
/// Frames of each phase; see `Scene::at`.
const ROLL: usize = 16;
const DROP_START: usize = 12;
const TEXT_START: usize = 16;
const GLINT_START: usize = 30;
const GLINT_FRAMES: usize = 14;
const LAST_FRAME: usize = GLINT_START + GLINT_FRAMES;

// ------------------------------------------------------------------------- canvas

fn rgb(r: u8, g: u8, b: u8) -> String {
    format!("38;2;{r};{g};{b}")
}

/// A grid of characters, each with its own SGR style.
struct Canvas {
    w: usize,
    cells: Vec<Vec<(char, String)>>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Canvas { w, cells: vec![vec![(' ', String::new()); w]; h] }
    }

    fn put(&mut self, x: isize, y: isize, ch: char, style: &str) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.cells.len() {
            return;
        }
        self.cells[y as usize][x as usize] = (ch, style.to_string());
    }

    /// Text from x, at most `limit` characters of it.
    fn text(&mut self, x: isize, y: isize, s: &str, style: &str, limit: usize) -> usize {
        let mut n = 0;
        for (i, ch) in s.chars().enumerate().take(limit) {
            self.put(x + i as isize, y, ch, style);
            n += 1;
        }
        n
    }

    fn lines(&self) -> Vec<String> {
        self.cells
            .iter()
            .map(|row| {
                let mut out = String::new();
                let mut run = String::new();
                let mut style = "";
                for (ch, s) in row {
                    let s = if *ch == ' ' { "" } else { s.as_str() }; // don't colour blanks
                    if s != style && !run.is_empty() {
                        out += &c(std::mem::take(&mut run), style);
                    }
                    style = s;
                    run.push(*ch);
                }
                out += &c(run, style);
                out.trim_end().to_string()
            })
            .collect()
    }
}

// ------------------------------------------------------------------------- the art

/// The cart's rows, blank rows and common indentation trimmed, padded to one width.
fn cart_rows() -> Vec<String> {
    let rows: Vec<&str> = BANNER.lines().map(str::trim_end).collect();
    let first = rows.iter().position(|r| !r.is_empty()).unwrap_or(0);
    let last = rows.iter().rposition(|r| !r.is_empty()).map_or(0, |i| i + 1);
    let rows = &rows[first..last.max(first)];
    let indent = rows.iter().filter(|r| !r.is_empty()).map(|r| r.len() - r.trim_start().len()).min().unwrap_or(0);
    let width = rows.iter().map(|r| r.len().saturating_sub(indent)).max().unwrap_or(0);
    rows.iter().map(|r| format!("{:<width$}", r.get(indent..).unwrap_or(""))).collect()
}

/// Groceries peeking out of the basket: (column, glyphs from the top down, colour).
const GROCERIES: [(isize, &str, (u8, u8, u8)); 6] = [
    (10, "●", (226, 61, 47)),    // apple
    (14, "▼", (255, 140, 26)),   // carrot
    (18, "■", (250, 204, 40)),   // cheese
    (22, "▮▮", (235, 238, 242)), // milk
    (26, "●", (118, 190, 64)),   // lime
    (30, "◆", (160, 92, 190)),   // grapes
];
/// The row the groceries rest on (just above the basket's rim).
const REST_ROW: isize = 1;

const BLUE_RGB: (u8, u8, u8) = (0, 160, 226);

fn cart_style(ch: char, glint: Option<f32>, x: isize) -> String {
    let base = match ch {
        '+' => BLUE_RGB,
        ':' | ';' => (110, 195, 240),
        '.' | '\'' => (190, 230, 250),
        _ => return String::new(),
    };
    let (r, g, b) = match glint {
        Some(gx) => {
            let d = (x as f32 - gx).abs();
            let k = (1.0 - d / 4.0).clamp(0.0, 1.0);
            let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * k) as u8;
            (mix(base.0, 255), mix(base.1, 255), mix(base.2, 255))
        }
        None => base,
    };
    let bold = if ch == '+' { "1;" } else { "" };
    format!("{bold}{}", rgb(r, g, b))
}

/// The welcome text: lines of (text, style) segments.
fn text_lines() -> Vec<Vec<(String, &'static str)>> {
    let cmd = |name: &str, what: &str| vec![(format!("{name:<22}"), BOLD), (format!("  {what}"), "")];
    vec![
        vec![("ah-cli".into(), BLUE), (" · groceries in your terminal".into(), BOLD)],
        vec![("Unofficial solo project: not made,".into(), DIM)],
        vec![("maintained or sponsored by Albert Heijn".into(), DIM)],
        vec![],
        cmd("1 – 6", "search, offers, cart, categories, card, account"),
        cmd("↑↓  ←→  Enter", "select, page, open"),
        cmd("+  -", "add to or take from your cart"),
        cmd("/", "search"),
        cmd(":", "a command: :search kaas, :add 2x melk"),
        cmd("?", "all keys"),
        vec![],
        vec![("Or from your shell: ah search \"bananen brood\"".into(), DIM)],
        vec![("Esc goes back · q or Ctrl-C quits".into(), DIM)],
    ]
}

fn text_width(lines: &[Vec<(String, &'static str)>]) -> usize {
    lines.iter().map(|l| l.iter().map(|(s, _)| s.chars().count()).sum::<usize>()).max().unwrap_or(0)
}

// ------------------------------------------------------------------------- scenes

/// Where everything is in one frame.
struct Scene {
    cart_x: isize,
    wheels_turned: bool,
    /// Each grocery's bottom row; None while not dropped yet.
    groceries: Vec<Option<f32>>,
    /// Characters of the text shown, per line.
    text: Vec<usize>,
    glint: Option<f32>,
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

impl Scene {
    fn done() -> Self {
        Scene {
            cart_x: 0,
            wheels_turned: false,
            groceries: vec![Some(REST_ROW as f32); GROCERIES.len()],
            text: vec![usize::MAX; text_lines().len()],
            glint: None,
        }
    }

    /// Frame `f` of the animation (`f >= LAST_FRAME` is the final picture).
    fn at(f: usize, cart_w: usize) -> Self {
        if f >= LAST_FRAME {
            return Scene::done();
        }
        let roll = f as f32 / ROLL as f32;
        let start = -(cart_w as isize) - 4;
        let cart_x = if f >= ROLL { 0 } else { start + ((-start) as f32 * ease_out(roll)).round() as isize };
        let groceries = (0..GROCERIES.len())
            .map(|i| {
                let t = f as f32 - (DROP_START + i * 2) as f32;
                (t >= 0.0).then(|| (-3.0 + 0.35 * t * t).min(REST_ROW as f32))
            })
            .collect();
        let text = text_lines()
            .iter()
            .enumerate()
            .map(|(j, _)| (f.saturating_sub(TEXT_START + j)) * 7)
            .map(|n| if f < TEXT_START { 0 } else { n })
            .collect();
        let glint = (f >= GLINT_START).then(|| -4.0 + (f - GLINT_START) as f32 * (cart_w as f32 + 8.0) / GLINT_FRAMES as f32);
        Scene {
            cart_x,
            wheels_turned: f < ROLL && (f / 2) % 2 == 1,
            groceries,
            text,
            glint,
        }
    }

    /// Draw it; the text goes right of the cart when `side_by_side`, else below it.
    fn draw(&self, side_by_side: bool) -> Vec<String> {
        let cart = cart_rows();
        let cart_w = cart.first().map(|r| r.chars().count()).unwrap_or(0);
        let text = text_lines();
        let text_w = text_width(&text);
        let margin = 2isize;
        let (w, h, text_x, text_y) = if side_by_side {
            (margin as usize + cart_w + 2 + text_w, cart.len().max(text.len()), margin + cart_w as isize + 2, 0)
        } else {
            (margin as usize + cart_w.max(text_w), cart.len() + 1 + text.len(), margin, cart.len() as isize + 1)
        };
        let mut cv = Canvas::new(w, h);
        let ox = margin + self.cart_x;

        // the cart
        let wheel_rows = cart.len().saturating_sub(2);
        for (y, row) in cart.iter().enumerate() {
            for (x, ch) in row.chars().enumerate() {
                let ch = match ch {
                    '.' if self.wheels_turned && y >= wheel_rows => '\'',
                    ch => ch,
                };
                if ch != ' ' {
                    let x = ox + x as isize;
                    cv.put(x, y as isize, ch, &cart_style(ch, self.glint.map(|g| g + margin as f32), x));
                }
            }
        }
        // groceries
        for ((col, glyphs, (r, g, b)), bottom) in GROCERIES.iter().zip(&self.groceries) {
            let Some(bottom) = bottom else { continue };
            let n = glyphs.chars().count() as isize;
            for (i, ch) in glyphs.chars().enumerate() {
                let y = bottom.round() as isize - (n - 1 - i as isize);
                cv.put(ox + col, y, ch, &rgb(*r, *g, *b));
            }
        }
        // text, typed
        let top = if side_by_side { (h.saturating_sub(text.len()) / 2) as isize } else { 0 };
        for (j, (line, shown)) in text.iter().zip(&self.text).enumerate() {
            let mut x = text_x;
            let mut left = *shown;
            for (s, style) in line {
                let n = cv.text(x, text_y + top + j as isize, s, style, left);
                x += n as isize;
                left -= n;
            }
            // a cursor block while typing
            let full: usize = line.iter().map(|(s, _)| s.chars().count()).sum();
            if *shown > 0 && *shown < full {
                cv.put(x, text_y + top + j as isize, '▌', BLUE);
            }
        }
        cv.lines()
    }
}

fn fits_side_by_side() -> bool {
    let cart_w = cart_rows().first().map(|r| r.chars().count()).unwrap_or(0);
    2 + cart_w + 2 + text_width(&text_lines()) <= ui::term_width()
}

/// The static banner (the animation's last frame).
pub fn welcome() -> String {
    let mut out = String::from("\n");
    for l in Scene::done().draw(fits_side_by_side()) {
        out += &l;
        out.push('\n');
    }
    out.push('\n');
    out
}

// ------------------------------------------------------------------------- playing

/// Animate only on a real, coloured terminal with room for it, unless AH_NO_SPLASH is set.
fn animate() -> bool {
    let tall = terminal::size().map(|(_, h)| h as usize > cart_rows().len() + 4).unwrap_or(false);
    ui::color_enabled()
        && std::io::stdin().is_terminal()
        && std::env::var_os("AH_NO_SPLASH").is_none()
        && fits_side_by_side()
        && tall
}

/// Raw mode and a hidden cursor while the animation runs.
struct Raw;

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), cursor::Show);
        let _ = terminal::disable_raw_mode();
    }
}

/// Play the animation (or just print the banner); ends with the banner on screen.
pub fn play() {
    if !animate() || terminal::enable_raw_mode().is_err() {
        print!("{}", welcome());
        return;
    }
    let _raw = Raw;
    let mut out = std::io::stdout();
    let _ = execute!(out, cursor::Hide);
    let cart_w = cart_rows().first().map(|r| r.chars().count()).unwrap_or(0);
    let h = Scene::done().draw(true).len();
    // make room, then draw every frame over the same lines
    let _ = write!(out, "\r\n{}\x1b[{}A", "\r\n".repeat(h), h);
    let started = Instant::now();
    let mut f = 0;
    loop {
        let frame = Scene::at(f, cart_w).draw(true);
        let mut s = String::from("\r");
        for (i, l) in frame.iter().enumerate() {
            if i > 0 {
                s += "\r\n";
            }
            s += l;
            s += "\x1b[K";
        }
        if f < LAST_FRAME {
            s += &format!("\x1b[{}A\r", h - 1);
        }
        let _ = out.write_all(s.as_bytes());
        let _ = out.flush();
        if f >= LAST_FRAME {
            break;
        }
        // wait for the next frame; a key skips to the end (and is swallowed)
        let next = started + FRAME * (f as u32 + 1);
        if event::poll(next.saturating_duration_since(Instant::now())).unwrap_or(false)
            && let Ok(Event::Key(k)) = event::read()
            && k.kind == KeyEventKind::Press
        {
            f = LAST_FRAME;
            continue;
        }
        f = ((started.elapsed().as_millis() / FRAME.as_millis()) as usize).max(f + 1).min(LAST_FRAME);
    }
    let _ = write!(out, "\r\n\r\n");
    let _ = out.flush();
}

/// Play the animation centred on the full screen (the app's alternate screen, already in raw mode), then
/// hold the last frame for a moment. Any key skips it.
pub fn play_fullscreen() {
    if !animate() {
        return;
    }
    let cart_w = cart_rows().first().map(|r| r.chars().count()).unwrap_or(0);
    let done = Scene::done().draw(true);
    let (w, h) = terminal::size().map(|(w, h)| (w as usize, h as usize)).unwrap_or((80, 24));
    let top = h.saturating_sub(done.len()) / 2;
    let left = " ".repeat(w.saturating_sub(done.iter().map(|l| ui::width(l)).max().unwrap_or(0)) / 2);
    let show = |f: usize| {
        let mut lines = vec![String::new(); top];
        lines.extend(Scene::at(f, cart_w).draw(true).into_iter().map(|l| format!("{left}{l}")));
        crate::tui::draw(&lines);
    };
    let key_within = |d: std::time::Duration| {
        event::poll(d).unwrap_or(false) && matches!(event::read(), Ok(Event::Key(k)) if k.kind == KeyEventKind::Press)
    };
    let started = Instant::now();
    let mut f = 0;
    while f < LAST_FRAME {
        show(f);
        let next = started + FRAME * (f as u32 + 1);
        if key_within(next.saturating_duration_since(Instant::now())) {
            return;
        }
        f = ((started.elapsed().as_millis() / FRAME.as_millis()) as usize).max(f + 1).min(LAST_FRAME);
    }
    show(LAST_FRAME);
    key_within(std::time::Duration::from_millis(900));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: Vec<String>) -> Vec<String> {
        lines.iter().map(|l| ui::strip(l)).collect()
    }

    #[test]
    fn cart_is_trimmed_and_rectangular() {
        let rows = cart_rows();
        assert!(rows.len() >= 5);
        assert!(rows.iter().all(|r| r.chars().count() == rows[0].chars().count()));
        assert!(rows.iter().any(|r| !r.starts_with(' ')), "common indent removed");
    }

    #[test]
    fn welcome_says_it_is_unofficial() {
        let w = ui::strip(&welcome());
        assert!(w.contains("Unofficial solo project"));
        assert!(w.contains("sponsored by Albert Heijn"));
        assert!(w.contains("ah-cli"));
        assert!(w.contains("Ctrl-C quits"), "no text lines dropped");
    }

    #[test]
    fn both_layouts_show_everything() {
        for side in [true, false] {
            let all = plain(Scene::done().draw(side)).join("\n");
            assert!(all.contains("all keys"));
            assert!(all.contains("▮") && all.contains("◆"), "groceries in the basket");
            assert!(all.contains("++++"));
        }
    }

    #[test]
    fn animation_starts_empty_and_ends_on_the_banner() {
        let cart_w = cart_rows()[0].chars().count();
        let first = plain(Scene::at(0, cart_w).draw(true));
        assert!(first.iter().all(|l| !l.contains("ah-cli")), "no text yet");
        assert!(first.iter().all(|l| !l.contains('+')), "cart still off screen");
        assert_eq!(Scene::at(LAST_FRAME, cart_w).draw(true), Scene::done().draw(true));
        // every frame has the same height, so frames overwrite each other cleanly
        let h = Scene::done().draw(true).len();
        assert!((0..=LAST_FRAME).all(|f| Scene::at(f, cart_w).draw(true).len() == h));
    }

    #[test]
    fn groceries_land_on_the_rim() {
        let cart_w = cart_rows()[0].chars().count();
        let s = Scene::at(LAST_FRAME - 1, cart_w);
        assert!(s.groceries.iter().all(|g| *g == Some(REST_ROW as f32)));
    }
}
