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
