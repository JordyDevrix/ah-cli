//! Terminal rendering: colours, tables, panels.

use std::io::IsTerminal;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::api;

// ------------------------------------------------------------------------- colours

pub const BLUE: &str = "1;38;2;0;160;226";
pub const BONUS: &str = "1;38;2;255;121;0";
pub const BADGE: &str = "1;97;48;2;255;121;0";
pub const BOLD: &str = "1";
pub const DIM: &str = "38;5;246";
pub const ITALIC: &str = "3";
pub const STRIKE: &str = "38;5;246;9";
pub const GREEN: &str = "1;32";
pub const YELLOW: &str = "1;33";
/// Notes that data isn't current.
pub const YELLOW_DIM: &str = "38;2;220;180;90";
pub const RED: &str = "1;31";
pub const UNDERLINE_BLUE: &str = "4;38;2;0;160;226";
/// Softer blue for frames and rules.
pub const BORDER: &str = "38;2;64;128;170";
/// The app name as a pill in title bars.
const PILL: &str = "1;38;2;255;255;255;48;2;0;140;205";
/// A key in the help line, drawn as a key cap.
const KEYCAP: &str = "1;38;2;225;235;245;48;2;48;66;84";
/// Background of title bars.
const BAR_BG: (u8, u8, u8) = (24, 34, 46);
/// Background of the selected row.
const SELECT_BG: (u8, u8, u8) = (34, 50, 66);

pub fn color_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
}

/// 24-bit colour only when the terminal says it supports it (COLORTERM); otherwise 256 colours.
/// macOS Terminal.app, for one, doesn't set COLORTERM and mangles 24-bit colour codes.
pub fn truecolor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(std::env::var("COLORTERM").as_deref(), Ok("truecolor" | "24bit"))
            || std::env::var("TERM_PROGRAM").is_ok_and(|t| matches!(t.as_str(), "iTerm.app" | "WezTerm" | "ghostty" | "vscode"))
    })
}

/// Nearest xterm-256 colour for an RGB value.
pub fn rgb_to_256(r: u8, g: u8, b: u8) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let idx = |v: u8| LEVELS.iter().enumerate().min_by_key(|(_, l)| (**l as i32 - v as i32).abs()).unwrap().0 as u8;
    let (ri, gi, bi) = (idx(r), idx(g), idx(b));
    let cube = 16 + 36 * ri + 6 * gi + bi;
    // greys are better served by the grey ramp
    if r.abs_diff(g) < 10 && g.abs_diff(b) < 10 {
        let avg = (r as u16 + g as u16 + b as u16) / 3;
        if avg > 8 && avg < 238 {
            return 232 + ((avg - 8) / 10) as u8;
        }
    }
    cube
}

/// Rewrite 38;2;r;g;b / 48;2;r;g;b into 38;5;n / 48;5;n.
fn downgrade(style: &str) -> String {
    let parts: Vec<&str> = style.split(';').collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        if (parts[i] == "38" || parts[i] == "48") && parts.get(i + 1) == Some(&"2") && i + 4 < parts.len() {
            let v: Vec<u8> = parts[i + 2..i + 5].iter().map(|p| p.parse().unwrap_or(0)).collect();
            out.push(format!("{};5;{}", parts[i], rgb_to_256(v[0], v[1], v[2])));
            i += 5;
        } else {
            out.push(parts[i].to_string());
            i += 1;
        }
    }
    out.join(";")
}

pub fn c(s: impl AsRef<str>, style: &str) -> String {
    let s = s.as_ref();
    if !color_enabled() || s.is_empty() {
        return s.to_string();
    }
    if truecolor() { format!("\x1b[{style}m{s}\x1b[0m") } else { format!("\x1b[{}m{s}\x1b[0m", downgrade(style)) }
}

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*m|\x1b\]8;[^\x1b]*\x1b\\").unwrap())
}

pub fn strip(s: &str) -> String {
    ansi_re().replace_all(s, "").into_owned()
}

pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(strip(s).as_str())
}

/// A width to lay out for instead of the terminal's (inside the app's frame); 0: none.
static WIDTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Lay tables and panels out for `width` columns (None: the terminal's width).
pub fn set_width(width: Option<usize>) {
    WIDTH.store(width.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
}

pub fn term_width() -> usize {
    let w = WIDTH.load(std::sync::atomic::Ordering::Relaxed);
    if w > 0 {
        return w;
    }
    if let Some(w) = std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()) {
        return w;
    }
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    100
}

/// Truncate a plain string to a display width, adding an ellipsis.
pub fn truncate(s: &str, max: usize) -> String {
    if UnicodeWidthStr::width(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

pub fn info(msg: &str) {
    println!("{} {msg}", c("›", DIM));
}
pub fn success(msg: &str) {
    println!("{} {msg}", c("✓", GREEN));
}
pub fn warn(msg: &str) {
    eprintln!("{} {msg}", c("!", YELLOW));
}
pub fn error(msg: &str) {
    eprintln!("{} {msg}", c("✗", RED));
}

pub fn link(url: &str, text: &str) -> String {
    if color_enabled() { format!("\x1b]8;;{url}\x1b\\{}\x1b]8;;\x1b\\", c(text, UNDERLINE_BLUE)) } else { text.to_string() }
}

// ------------------------------------------------------------------------- tables

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Right,
}

pub struct Col {
    pub head: &'static str,
    pub align: Align,
    /// The flexible column that shrinks (truncated) when the terminal is narrow.
    pub flex: bool,
}

pub fn col(head: &'static str, align: Align) -> Col {
    Col { head, align, flex: false }
}

pub fn flex(head: &'static str) -> Col {
    Col { head, align: Align::Left, flex: true }
}

/// Cells may contain ANSI styling; the flexible column must be given as plain text + style.
pub enum Cell {
    Styled(String),
    Plain(String, &'static str),
}

impl From<String> for Cell {
    fn from(s: String) -> Self {
        Cell::Styled(s)
    }
}
impl From<&str> for Cell {
    fn from(s: &str) -> Self {
        Cell::Styled(s.to_string())
    }
}

impl Cell {
    fn width(&self) -> usize {
        match self {
            Cell::Styled(s) => width(s),
            Cell::Plain(s, _) => UnicodeWidthStr::width(s.as_str()),
        }
    }
    fn render(&self, max: usize) -> String {
        match self {
            Cell::Styled(s) => s.clone(),
            Cell::Plain(s, style) => {
                let t = truncate(s, max);
                if style.is_empty() { t } else { c(t, style) }
            }
        }
    }
}

pub fn table(title: Option<&str>, cols: &[Col], rows: Vec<Vec<Cell>>, caption: Option<&str>) -> String {
    let gap = 3;
    let mut widths: Vec<usize> = cols.iter().map(|c| UnicodeWidthStr::width(c.head)).collect();
    for r in &rows {
        for (i, cell) in r.iter().enumerate() {
            widths[i] = widths[i].max(cell.width());
        }
    }
    let total: usize = widths.iter().sum::<usize>() + gap * (cols.len().saturating_sub(1)) + 1;
    let avail = term_width().saturating_sub(1);
    if total > avail {
        if let Some(fi) = cols.iter().position(|c| c.flex) {
            let over = total - avail;
            widths[fi] = widths[fi].saturating_sub(over).max(12);
        }
    }
    let pad = |s: String, w: usize, a: Align| {
        let n = w.saturating_sub(width(&s));
        match a {
            Align::Left => format!("{s}{}", " ".repeat(n)),
            Align::Right => format!("{}{s}", " ".repeat(n)),
        }
    };
    let sep = " ".repeat(gap);
    let mut out = String::new();
    if let Some(t) = title {
        out += &format!(" {}\n", c(t, BOLD));
    }
    let head: Vec<String> = cols.iter().zip(&widths).map(|(c_, w)| pad(c(c_.head, BLUE), *w, c_.align)).collect();
    out += &format!(" {}\n", head.join(&sep).trim_end());
    let line_w: usize = widths.iter().sum::<usize>() + gap * (cols.len().saturating_sub(1));
    out += &format!(" {}\n", c("─".repeat(line_w), DIM));
    for r in rows {
        let cells: Vec<String> =
            r.iter().zip(cols.iter().zip(&widths)).map(|(cell, (c_, w))| pad(cell.render(*w), *w, c_.align)).collect();
        out += &format!(" {}\n", cells.join(&sep).trim_end());
    }
    if let Some(cap) = caption {
        out += &format!(" {}\n", c(cap, DIM));
    }
    out
}

/// A rounded box around some lines.
pub fn panel(lines: &[String], title: Option<&str>) -> String {
    let max_inner = term_width().saturating_sub(6).max(20);
    let mut wrapped: Vec<String> = Vec::new();
    for l in lines {
        if width(l) <= max_inner {
            wrapped.push(l.clone());
        } else {
            // only plain lines get wrapped (long descriptions); styled ones are short by construction
            let mut cur = String::new();
            for word in strip(l).split(' ') {
                if UnicodeWidthStr::width(cur.as_str()) + UnicodeWidthStr::width(word) + 1 > max_inner && !cur.is_empty() {
                    wrapped.push(std::mem::take(&mut cur));
                }
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(word);
            }
            wrapped.push(cur);
        }
    }
    let inner = wrapped.iter().map(|l| width(l)).max().unwrap_or(0).max(title.map(|t| width(t) + 2).unwrap_or(0));
    let b = |s: &str| c(s, BORDER);
    let mut out = String::new();
    match title {
        Some(t) => {
            let t = format!(" {t} ");
            let rest = (inner + 2).saturating_sub(width(&t) + 1);
            out += &format!("{}{}{}\n", b("╭─"), c(&t, BOLD), b(&format!("{}╮", "─".repeat(rest))));
        }
        None => out += &format!("{}\n", b(&format!("╭{}╮", "─".repeat(inner + 4)))),
    }
    for l in &wrapped {
        out += &format!("{}  {}{}  {}\n", b("│"), l, " ".repeat(inner - width(l)), b("│"));
    }
    out += &format!("{}\n", b(&format!("╰{}╯", "─".repeat(inner + 4))));
    out
}

/// A background colour across the full line, kept through the line's own colour resets.
fn with_bg(line: &str, (r, g, b): (u8, u8, u8)) -> String {
    let bg = if truecolor() { format!("\x1b[48;2;{r};{g};{b}m") } else { format!("\x1b[48;5;{}m", rgb_to_256(r, g, b)) };
    format!("{bg}{}\x1b[K\x1b[0m", line.replace("\x1b[0m", &format!("\x1b[0m{bg}")))
}

/// A line drawn as the selected row: an accent bar in front and a background across the full width.
pub fn highlight(line: &str) -> String {
    let rest = line.strip_prefix(' ').unwrap_or(line);
    if !color_enabled() {
        return format!(">{rest}");
    }
    with_bg(&format!("{}{rest}", c("▌", BLUE)), SELECT_BG)
}

/// The bar at the top of full-screen views: the app's name, where you are, and on the right `right`.
pub fn title_bar(title: &str, right: &str, width: usize) -> String {
    let left = if color_enabled() { format!("{} {}", c(" ah-cli ", PILL), title) } else { format!("ah-cli › {title}") };
    let room = width.saturating_sub(self::width(&left) + 2);
    let right = if self::width(right) <= room { right.to_string() } else { String::new() };
    let gap = width.saturating_sub(self::width(&left) + self::width(&right) + 1);
    let line = format!("{left}{}{right} ", " ".repeat(gap));
    if color_enabled() { with_bg(&line, BAR_BG) } else { line }
}

/// Keys and what they do, as key caps, cut to fit `width`.
pub fn keys(list: &[(&str, &str)], width: usize) -> String {
    let mut out = String::new();
    for (k, what) in list {
        let item = if color_enabled() { format!("{} {}", c(format!(" {k} "), KEYCAP), c(what, DIM)) } else { format!("[{k}] {what}") };
        let sep = if out.is_empty() { "" } else { "  " };
        if self::width(&out) + sep.len() + self::width(&item) > width {
            break;
        }
        out += sep;
        out += &item;
    }
    out
}

// ------------------------------------------------------------------------- formatting

pub fn euro(amount: Option<f64>) -> String {
    let Some(a) = amount else { return "–".into() };
    let neg = a < 0.0;
    let cents = (a.abs() * 100.0).round() as u64;
    let (whole, frac) = (cents / 100, cents % 100);
    let mut digits = whole.to_string();
    let mut grouped = String::new();
    while digits.len() > 3 {
        let tail = digits.split_off(digits.len() - 3);
        grouped = format!(".{tail}{grouped}");
    }
    format!("{}€ {digits}{grouped},{frac:02}", if neg { "-" } else { "" })
}

const NUTRI: [(&str, &str); 5] = [
    ("A", "1;30;48;2;3;129;65"),
    ("B", "1;30;48;2;133;187;47"),
    ("C", "1;30;48;2;254;203;2"),
    ("D", "1;30;48;2;238;129;0"),
    ("E", "1;30;48;2;230;62;17"),
];

pub fn nutri_badge(p: &Value) -> String {
    match api::nutriscore(p) {
        None => String::new(),
        Some(s) => {
            let style = NUTRI.iter().find(|(k, _)| *k == s).map(|(_, v)| *v).unwrap_or("1;30;47");
            c(format!(" {s} "), style)
        }
    }
}

pub fn price_text(p: &Value) -> String {
    let (now, was) = (api::price_now(p), api::price_was(p));
    let reduced = matches!((now, was), (Some(n), Some(w)) if w > n);
    let mut s = c(euro(now), if api::is_deal(p) && reduced { BONUS } else { BOLD });
    if reduced {
        s += &format!(" {}", c(euro(was), STRIKE));
    }
    s
}

pub fn unit_text(p: &Value) -> String {
    let unit = p["priceV2"]["unitInfo"]["description"].as_str().unwrap_or("").to_lowercase();
    match api::unit_price(p) {
        Some(u) if !unit.is_empty() => c(format!("{}/{unit}", euro(Some(u))), DIM),
        _ => String::new(),
    }
}

pub fn deal_badge(p: &Value) -> String {
    match api::deal_text(p) {
        None => String::new(),
        Some(d) if api::is_deal(p) => c(format!(" {d} "), BADGE),
        Some(d) => c(d, &format!("{DIM};{ITALIC}")),
    }
}

pub fn product_table(items: &[Value], start: usize, title: Option<&str>, caption: Option<&str>) -> String {
    let cols = [
        col("#", Align::Right),
        flex("Product"),
        col("Size", Align::Left),
        col("Price", Align::Right),
        col("Per unit", Align::Right),
        col("Deal", Align::Left),
        col("NS", Align::Left),
    ];
    let rows = items
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let name = if api::orderable(p) {
                Cell::Plain(api::title(p).to_string(), "")
            } else {
                Cell::Plain(format!("{} (not orderable)", api::title(p)), DIM)
            };
            vec![
                c((start + i).to_string(), BLUE).into(),
                name,
                c(p["salesUnitSize"].as_str().unwrap_or(""), DIM).into(),
                price_text(p).into(),
                unit_text(p).into(),
                deal_badge(p).into(),
                nutri_badge(p).into(),
            ]
        })
        .collect();
    table(title, &cols, rows, caption)
}

pub fn product_panel(p: &Value) -> String {
    let id = api::id(p);
    let mut lines = vec![];
    let mut head = c(api::title(p), BOLD);
    if let Some(s) = p["salesUnitSize"].as_str() {
        head += &format!("  {}", c(s, DIM));
    }
    lines.push(head);
    lines.push(String::new());
    let row = |k: &str, v: String| format!("{}{v}", c(format!("{k:<13}"), DIM));
    lines.push(row("Price", format!("{}  {}", price_text(p), unit_text(p)).trim_end().to_string()));
    if api::deal_text(p).is_some() {
        lines.push(row("Deal", deal_badge(p)));
    }
    lines.push(row("Brand", p["brand"].as_str().unwrap_or("–").to_string()));
    if let Some(cat) = p["category"].as_str() {
        lines.push(row("Category", cat.to_string()));
    }
    if api::nutriscore(p).is_some() {
        lines.push(row("Nutri-Score", nutri_badge(p)));
    }
    let avail_label = p["availability"]["availabilityLabel"].as_str();
    lines.push(row(
        "Orderable",
        if api::orderable(p) {
            c("yes", GREEN)
        } else {
            c(format!("no{}", avail_label.map(|l| format!(" – {l}")).unwrap_or_default()), RED)
        },
    ));
    let labels: Vec<String> = p["icons"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|i| !i.starts_with("NUTRISCORE"))
                .map(|i| i.replace('_', " ").to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    if !labels.is_empty() {
        lines.push(row("Labels", labels.join(", ")));
    }
    lines.push(row("ID", id.to_string()));
    lines.push(row("Web", link(&api::web_url(id), &api::web_url(id))));
    if let Some(s) = p["summary"].as_str() {
        lines.push(String::new());
        lines.push(c(s, ITALIC));
    }
    for h in p["highlights"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        lines.push(format!("  • {h}"));
    }
    panel(&lines, None)
}

pub fn cart_view(b: &Value) -> String {
    let items = b["items"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return panel(&[c("Your cart is empty.", DIM)], None);
    }
    cart_table(b, &items, 1)
}

/// The cart table for some of its items (row numbers start at `start`), followed by the cart's totals.
pub fn cart_table(b: &Value, items: &[Value], start: usize) -> String {
    let cols = [
        col("#", Align::Right),
        col("Qty", Align::Right),
        flex("Product"),
        col("Size", Align::Left),
        col("Each", Align::Right),
        col("Total", Align::Right),
        col("Deal", Align::Left),
    ];
    let rows = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let p = &it["product"];
            let qty = it["quantity"].as_i64().unwrap_or(0);
            let title = if p.is_null() { format!("product {}", it["id"]) } else { api::title(p).to_string() };
            vec![
                c((start + i).to_string(), BLUE).into(),
                c(qty.to_string(), BOLD).into(),
                Cell::Plain(title, ""),
                c(p["salesUnitSize"].as_str().unwrap_or(""), DIM).into(),
                price_text(p).into(),
                c(euro(api::price_now(p).map(|n| n * qty as f64)), BOLD).into(),
                deal_badge(p).into(),
            ]
        })
        .collect();
    let mut out = table(None, &cols, rows, None);
    let s = &b["summary"];
    let amt = |k: &str| s["price"][k]["amount"].as_f64();
    let qty = s["quantity"].as_i64().unwrap_or_else(|| {
        b["items"].as_array().into_iter().flatten().map(|i| i["quantity"].as_i64().unwrap_or(0)).sum()
    });
    let mut totals: Vec<(String, String)> = vec![];
    if amt("discount").unwrap_or(0.0) > 0.0 {
        totals.push(("Before discount".into(), euro(amt("priceBeforeDiscount"))));
        totals.push(("Discount".into(), c(format!("- {}", euro(amt("discount"))), BONUS)));
    }
    totals.push((format!("Total ({qty} items)"), c(euro(amt("totalPrice")), BOLD)));
    let lw = totals.iter().map(|(l, _)| width(l)).max().unwrap_or(0);
    let vw = totals.iter().map(|(_, v)| width(v)).max().unwrap_or(0);
    for (l, v) in totals {
        out += &format!(
            " {}{}   {}{v}\n",
            " ".repeat(lw - width(&l)),
            c(&l, DIM),
            " ".repeat(vw - width(&v))
        );
    }
    out
}

// ------------------------------------------------------------------------- recipes

/// Text with HTML entities decoded: AH's recipe texts contain some ("&#188; tl" for "¼ tl").
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let decoded = tail.find(';').filter(|&end| end <= 10).and_then(|end| {
            let name = &tail[1..end];
            let ch = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = name.strip_prefix('#') {
                dec.parse().ok().and_then(char::from_u32)
            } else {
                match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "frac12" => Some('½'),
                    "frac14" => Some('¼'),
                    "frac34" => Some('¾'),
                    "deg" => Some('°'),
                    "eacute" => Some('é'),
                    "euml" => Some('ë'),
                    "iuml" => Some('ï'),
                    "ouml" => Some('ö'),
                    "uuml" => Some('ü'),
                    _ => None,
                }
            };
            ch.map(|c| (c, end + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &tail[len..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn text_of(v: &Value) -> String {
    unescape(v.as_str().unwrap_or(""))
}

fn rating(r: &Value) -> String {
    match (r["rating"]["average"].as_f64(), r["rating"]["count"].as_u64()) {
        (Some(a), Some(n)) if n > 0 => format!("★ {a:.1} ({n})"),
        _ => String::new(),
    }
}

/// Allerhande recipes, numbered from `start`.
pub fn recipe_table(items: &[Value], start: usize, caption: Option<&str>) -> String {
    let cols = [col("#", Align::Right), flex("Recipe"), col("Rating", Align::Left), col("ID", Align::Right)];
    let rows = items
        .iter()
        .enumerate()
        .map(|(i, r)| {
            vec![
                c((start + i).to_string(), DIM).into(),
                Cell::Plain(text_of(&r["title"]), ""),
                c(rating(r), YELLOW_DIM).into(),
                c(r["id"].to_string(), BLUE).into(),
            ]
        })
        .collect();
    table(None, &cols, rows, caption)
}

/// A recipe's ingredients, numbered from `start`, with the name ah searches for.
pub fn ingredient_table(items: &[Value], start: usize) -> String {
    let cols = [col("#", Align::Right), flex("Ingredient"), col("Searches for", Align::Left)];
    let rows = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            vec![
                c((start + i).to_string(), DIM).into(),
                Cell::Plain(text_of(&it["text"]), ""),
                c(text_of(&it["name"]["singular"]), DIM).into(),
            ]
        })
        .collect();
    table(None, &cols, rows, None)
}

/// "40 min · 4 servings".
pub fn recipe_facts(r: &Value) -> String {
    let mut facts = vec![];
    if let Some(t) = r["cookTime"].as_u64() {
        facts.push(format!("{t} min"));
    }
    if let Some(n) = r["servings"]["number"].as_u64() {
        facts.push(format!("{n} servings"));
    }
    facts.join(" · ")
}

/// A recipe's ingredients, one per line: "2 tenen knoflook".
pub fn ingredient_lines(r: &Value) -> Vec<String> {
    r["ingredients"].as_array().into_iter().flatten().filter_map(|i| i["text"].as_str().map(unescape)).collect()
}

/// A whole recipe: facts, description, ingredients and the steps.
pub fn recipe_panel(r: &Value) -> String {
    let mut lines = vec![c(text_of(&r["title"]), BOLD)];
    let facts = recipe_facts(r);
    if !facts.is_empty() {
        lines.push(c(facts, DIM));
    }
    if let Some(d) = r["description"].as_str().filter(|d| !d.is_empty()) {
        lines.push(String::new());
        lines.push(unescape(d));
    }
    lines.push(String::new());
    lines.push(c("Ingredients", BOLD));
    lines.extend(ingredient_lines(r).iter().map(|i| format!("  • {i}")));
    let steps: Vec<&str> = r["preparation"]["steps"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !steps.is_empty() {
        lines.push(String::new());
        lines.push(c("Preparation", BOLD));
        lines.extend(steps.iter().enumerate().map(|(i, s)| format!("{}. {}", i + 1, unescape(s))));
    }
    lines.push(String::new());
    lines.push(c(format!("Recipe {} · Allerhande, by Albert Heijn", r["id"]), DIM));
    panel(&lines, None)
}

// ------------------------------------------------------------------------- stores

/// "406 m", "1.3 km".
pub fn distance(meters: Option<u64>) -> String {
    match meters {
        Some(m) if m < 1000 => format!("{m} m"),
        Some(m) => format!("{:.1} km", m as f64 / 1000.0),
        None => String::new(),
    }
}

fn store_kind(s: &Value) -> String {
    match s["storeType"].as_str().unwrap_or("") {
        "REGULAR" => "supermarket".into(),
        "TOGO" => "AH to go".into(),
        "XL" => "AH XL".into(),
        other => other.replace('_', " ").to_lowercase(),
    }
}

fn store_address(s: &Value) -> String {
    let a = &s["address"];
    let street = format!("{} {}", a["street"].as_str().unwrap_or(""), a["houseNumber"].as_str().unwrap_or(""));
    format!("{}, {}", street.trim(), a["city"].as_str().unwrap_or(""))
}

/// The opening days AH gives (two weeks, in groups per week) as one list.
fn opening_days(s: &Value) -> Vec<Value> {
    s["openingDays"].as_array().into_iter().flatten().flat_map(|w| w.as_array().cloned().unwrap_or_default()).collect()
}

/// "08:00 – 22:00", or "closed".
fn hours(day: &Value) -> String {
    match (day["openingHour"]["openFrom"].as_str(), day["openingHour"]["openUntil"].as_str()) {
        (Some(f), Some(u)) => format!("{f} – {u}"),
        _ => "closed".into(),
    }
}

/// Today, as the opening days write it ("2026-12-22").
fn today() -> String {
    crate::cache::iso_date(crate::api::now())
}

/// Whether an opening day is past, today or ahead, by its date: AH's own PAST / CURRENT / FUTURE are as of
/// when the answer was made, which may be a cached answer from yesterday.
fn when(day: &Value, today: &str) -> &'static str {
    match day["date"].as_str() {
        Some(d) if d < today => "PAST",
        Some(d) if d == today => "CURRENT",
        Some(_) => "FUTURE",
        None => match day["type"].as_str() {
            Some("PAST") => "PAST",
            Some("CURRENT") => "CURRENT",
            _ => "FUTURE",
        },
    }
}

/// A store's opening day `today`, if AH gave it.
pub fn store_day(s: &Value, today: &str) -> Option<Value> {
    opening_days(s).into_iter().find(|d| when(d, today) == "CURRENT")
}

/// Is the store open at `clock` ("14:05") on `today`? Closing at or before opening means after midnight.
pub fn open_at(s: &Value, today: &str, clock: &str) -> bool {
    let Some(day) = store_day(s, today) else { return false };
    match (day["openingHour"]["openFrom"].as_str(), day["openingHour"]["openUntil"].as_str()) {
        (Some(from), Some(until)) if until > from => from <= clock && clock < until,
        (Some(from), Some(_)) => from <= clock,
        _ => false,
    }
}

/// Today's opening hours of a store.
pub fn store_today(s: &Value) -> String {
    store_today_on(s, &today())
}

fn store_today_on(s: &Value, today: &str) -> String {
    store_day(s, today).map(|d| hours(&d)).unwrap_or_default()
}

/// Stores, nearest first, numbered from `start`.
pub fn store_table(stores: &[Value], start: usize, caption: Option<&str>) -> String {
    let cols = [
        col("#", Align::Right),
        flex("Store"),
        col("Kind", Align::Left),
        flex("Address"),
        col("Distance", Align::Right),
        col("Today", Align::Left),
    ];
    let rows = stores
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let today = store_today(s);
            vec![
                c((start + i).to_string(), DIM).into(),
                Cell::Plain(s["name"].as_str().unwrap_or("").to_string(), BOLD),
                c(store_kind(s), DIM).into(),
                Cell::Plain(store_address(s), ""),
                c(distance(s["distance"].as_u64()), DIM).into(),
                c(&today, if today == "closed" { RED } else { GREEN }).into(),
            ]
        })
        .collect();
    table(None, &cols, rows, caption)
}

/// "di 22 dec" for "2026-12-22" and "dinsdag".
fn day_label(day: &Value) -> String {
    const MONTHS: [&str; 12] = ["jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec"];
    let name: String = day["dayName"].as_str().unwrap_or("").chars().take(2).collect();
    let date = day["date"].as_str().unwrap_or("");
    let mut parts = date.split('-').skip(1);
    let (m, d) = (parts.next().and_then(|m| m.parse::<usize>().ok()), parts.next().and_then(|d| d.parse::<u32>().ok()));
    match (m, d) {
        (Some(m @ 1..=12), Some(d)) => format!("{name} {d:>2} {}", MONTHS[m - 1]),
        _ => format!("{name} {date}"),
    }
}

/// One store: address, phone and the opening hours from today on.
pub fn store_panel(s: &Value) -> String {
    store_panel_on(s, &today())
}

fn store_panel_on(s: &Value, today: &str) -> String {
    let row = |k: &str, v: String| format!("{}{v}", c(format!("{k:<11}"), DIM));
    let mut lines = vec![format!("{}  {}", c(format!("AH {}", s["name"].as_str().unwrap_or("")), BOLD), c(store_kind(s), DIM))];
    lines.push(String::new());
    let a = &s["address"];
    lines.push(row("Address", format!("{}, {}", store_address(s), a["postalCode"].as_str().unwrap_or(""))));
    if let Some(p) = s["phone"].as_str() {
        lines.push(row("Phone", p.to_string()));
    }
    if let Some(m) = s["distance"].as_u64() {
        lines.push(row("Distance", distance(Some(m))));
    }
    lines.push(String::new());
    lines.push(c("Opening hours", BOLD));
    for day in opening_days(s).iter().filter(|d| when(d, today) != "PAST").take(8) {
        let h = hours(day);
        let line = format!("  {}   {h}", day_label(day));
        lines.push(match (when(day, today), h.as_str()) {
            ("CURRENT", _) => c(format!("{line}   today"), BOLD),
            (_, "closed") => c(line, RED),
            _ => line,
        });
    }
    lines.push(String::new());
    lines.push(c(format!("Store {}", s["id"]), DIM));
    panel(&lines, None)
}

/// Product categories, numbered from `start`.
pub fn category_table(cats: &[Value], start: usize) -> String {
    let cols = [col("#", Align::Right), flex("Category"), col("Products", Align::Right), col("ID", Align::Right)];
    let rows = cats
        .iter()
        .enumerate()
        .map(|(i, cat)| {
            vec![
                c((start + i).to_string(), DIM).into(),
                Cell::Plain(cat["name"].as_str().unwrap_or("").to_string(), ""),
                c(cat["count"].as_u64().map(|n| n.to_string()).unwrap_or_default(), DIM).into(),
                c(cat["id"].as_str().unwrap_or(""), BLUE).into(),
            ]
        })
        .collect();
    table(None, &cols, rows, None)
}

pub fn segment_table(segs: &[Value], start: usize, caption: Option<&str>) -> String {
    let cols = [
        col("#", Align::Right),
        flex("Offer"),
        col("Deal", Align::Left),
        col("Price", Align::Right),
        col("Category", Align::Left),
        col("Items", Align::Right),
    ];
    let rows = segs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let deal: Vec<&str> = s["discountLabels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l["defaultDescription"].as_str())
                .collect();
            let (now, was) = (s["price"]["now"]["amount"].as_f64(), s["price"]["was"]["amount"].as_f64());
            let mut price = now.map(|n| c(euro(Some(n)), BONUS)).unwrap_or_default();
            if let (Some(n), Some(w)) = (now, was) {
                if w > n {
                    price += &format!(" {}", c(euro(Some(w)), STRIKE));
                }
            }
            let mut title = s["title"].as_str().unwrap_or("?").to_string();
            if s["storeOnly"] == Value::Bool(true) {
                title += " (store only)";
            }
            let deal = deal.join(", ");
            vec![
                c((start + i).to_string(), BLUE).into(),
                Cell::Plain(title, ""),
                if deal.is_empty() { String::new().into() } else { c(format!(" {} ", truncate(&deal, 28)), BADGE).into() },
                price.into(),
                c(truncate(s["category"].as_str().unwrap_or(""), 22), DIM).into(),
                c(s["productCount"].as_u64().map(|n| n.to_string()).unwrap_or_default(), DIM).into(),
            ]
        })
        .collect();
    table(None, &cols, rows, caption)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Value {
        serde_json::json!({
            "id": 1322, "name": "Utrecht Burg Reigerstraat", "storeType": "REGULAR", "distance": 1315, "phone": "030",
            "address": {"street": "Burg Reigerstraat", "houseNumber": "57", "postalCode": "3581KM", "city": "Utrecht"},
            "openingDays": [[
                {"date": "2026-12-21", "dayName": "maandag", "type": "PAST", "openingHour": {"openFrom": "08:00", "openUntil": "22:00"}},
                {"date": "2026-12-22", "dayName": "dinsdag", "type": "CURRENT", "openingHour": {"openFrom": "08:00", "openUntil": "21:00"}}
            ], [
                {"date": "2026-12-25", "dayName": "vrijdag", "type": "FUTURE", "openingHour": null}
            ]]
        })
    }

    #[test]
    fn stores_show_today_and_the_days_ahead() {
        let s = store();
        assert_eq!(store_today_on(&s, "2026-12-22"), "08:00 – 21:00");
        assert_eq!(store_today_on(&s, "2026-12-21"), "08:00 – 22:00", "today goes by the date, not AH's CURRENT");
        assert_eq!(store_today_on(&s, "2026-12-25"), "closed");
        assert!(open_at(&s, "2026-12-22", "08:00") && open_at(&s, "2026-12-22", "20:59"));
        assert!(!open_at(&s, "2026-12-22", "07:59") && !open_at(&s, "2026-12-22", "21:00"));
        assert!(!open_at(&s, "2026-12-25", "12:00"), "closed on the holiday");
        assert!(!open_at(&s, "2027-01-04", "12:00"), "no hours known: not shown as open");
        let late = serde_json::json!({"openingDays": [[{"date": "2026-12-22", "openingHour": {"openFrom": "07:00", "openUntil": "00:00"}}]]});
        assert!(open_at(&late, "2026-12-22", "23:30"), "open until midnight");
        let panel = strip(&store_panel_on(&s, "2026-12-22"));
        assert!(panel.contains("di 22 dec   08:00 – 21:00   today"));
        assert!(panel.contains("vr 25 dec   closed"), "holidays show as closed");
        assert!(!panel.contains("ma 21 dec"), "past days are left out");
        assert!(strip(&store_table(&[s], 1, None)).contains("Burg Reigerstraat 57, Utrecht"));
        assert_eq!(distance(Some(406)), "406 m");
        assert_eq!(distance(Some(1315)), "1.3 km");
    }

    #[test]
    fn recipes_show_ingredients_and_steps() {
        let r = serde_json::json!({
            "id": 1202418, "title": "Gehaktbal", "cookTime": 40, "servings": {"number": 4},
            "ingredients": [{"text": "2 tenen knoflook"}, {"text": "500 g gehakt"}],
            "preparation": {"steps": ["Verwarm de oven voor op 175 °C.", "Kneed het gehakt."]}
        });
        let p = strip(&recipe_panel(&r));
        assert!(p.contains("40 min · 4 servings"));
        assert!(p.contains("• 2 tenen knoflook") && p.contains("2. Kneed het gehakt."));
        assert_eq!(ingredient_lines(&r), vec!["2 tenen knoflook", "500 g gehakt"]);
        assert_eq!(unescape("&#188; tl nootmuskaat"), "¼ tl nootmuskaat");
        assert_eq!(unescape("&#xBD; ui &amp; 175 &deg;C"), "½ ui & 175 °C");
        assert_eq!(unescape("AT&T & co &unknown; &"), "AT&T & co &unknown; &", "anything else stays");
        let t = strip(&recipe_table(&[serde_json::json!({"id": 1, "title": "Lasagne", "rating": {"average": 4.25, "count": 12}})], 1, None));
        assert!(t.contains("Lasagne") && t.contains("★ 4.2 (12)"));
    }

    #[test]
    fn formats_euros() {
        assert_eq!(euro(Some(2.39)), "€ 2,39");
        assert_eq!(euro(Some(1234.5)), "€ 1.234,50");
        assert_eq!(euro(Some(0.0)), "€ 0,00");
        assert_eq!(euro(None), "–");
    }

    #[test]
    fn downgrades_colours() {
        assert_eq!(downgrade("1;38;2;255;121;0"), "1;38;5;208");
        assert_eq!(downgrade("1;97;48;2;255;121;0"), "1;97;48;5;208");
        assert_eq!(downgrade("38;5;246"), "38;5;246");
        assert_eq!(rgb_to_256(0, 160, 226), 38);
    }

    #[test]
    fn truncates() {
        assert_eq!(truncate("hagelslag", 20), "hagelslag");
        assert_eq!(truncate("hagelslag puur", 8), "hagelsl…");
    }

    #[test]
    fn truncates_by_display_width() {
        assert_eq!(truncate("", 3), "");
        assert_eq!(truncate("日本語テキスト", 5), "日本…");
        assert!(UnicodeWidthStr::width(truncate("日本語テキスト", 5).as_str()) <= 5);
    }

    #[test]
    fn strips_escapes_for_width() {
        let s = "\x1b[1;31mred\x1b[0m and \x1b]8;;https://ah.nl\x1b\\link\x1b]8;;\x1b\\";
        assert_eq!(strip(s), "red and link");
        assert_eq!(width(s), 12);
        assert_eq!(width("€ 2,39"), 6);
    }

    #[test]
    fn maps_greys_to_the_grey_ramp() {
        assert_eq!(rgb_to_256(128, 128, 128), 244);
        assert_eq!(rgb_to_256(0, 0, 0), 16);
        assert_eq!(rgb_to_256(255, 255, 255), 231);
        assert_eq!(rgb_to_256(255, 0, 0), 196);
    }

    #[test]
    fn plain_output_when_not_a_terminal() {
        // tests run with stdout captured, so colour is off
        assert_eq!(c("text", BLUE), "text");
        assert_eq!(highlight(" row"), ">row");
    }

    #[test]
    fn bars_and_keys_fit_the_width() {
        let bar = strip(&title_bar("Search", "120 results  ·  page 1/6", 60));
        assert_eq!(UnicodeWidthStr::width(bar.as_str()), 60);
        assert!(bar.starts_with("ah-cli › Search") && bar.trim_end().ends_with("page 1/6"));
        // the right side goes first when there's no room
        assert!(!strip(&title_bar("A long title here", "page 1/6", 24)).contains("page"));
        let k = keys(&[("↑↓", "select"), ("Enter", "details"), ("q", "quit")], 30);
        assert_eq!(k, "[↑↓] select  [Enter] details");
        assert!(keys(&[("q", "quit")], 3).is_empty());
    }

    #[test]
    fn formats_large_and_negative_euros() {
        assert_eq!(euro(Some(1_000_000.0)), "€ 1.000.000,00");
        assert_eq!(euro(Some(0.999)), "€ 1,00");
        assert_eq!(euro(Some(-3.5)), "-€ 3,50");
    }
}
