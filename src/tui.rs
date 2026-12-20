//! Full-screen, keyboard-driven lists: search results, offers, the cart and the product picker.
//!
//! ↑/↓ select (and move across pages), ←/→ page, Enter details, plus per-list actions.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};
use serde_json::Value;

use crate::api::{self, SearchParams};
use crate::commands::{self, Pages};
use crate::ui::{self, BLUE, BOLD, DIM, GREEN, RED, c};
use crate::Sort;

// ------------------------------------------------------------------------- terminal

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Is the full-screen view up? (Spinners and messages must not print then.)
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Raw mode + alternate screen for as long as this lives (restored on drop, also when panicking).
pub struct Screen;

impl Screen {
    pub fn enter() -> std::io::Result<Screen> {
        if active() {
            return Ok(Screen); // nested (e.g. the picker inside another view): reuse the screen
        }
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::Relaxed);
        execute!(std::io::stdout(), terminal::EnterAlternateScreen, cursor::Hide)?;
        Ok(Screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if !ACTIVE.swap(false, Ordering::Relaxed) {
            return;
        }
        let _ = execute!(std::io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn size() -> (usize, usize) {
    terminal::size().map(|(w, h)| (w as usize, h as usize)).unwrap_or((100, 30))
}

/// Draw a frame: each line cleared to its end, nothing left over below.
fn draw(lines: &[String]) {
    let (_, h) = size();
    let mut out = String::from("\x1b[H");
    for (i, l) in lines.iter().take(h).enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(l);
        out.push_str("\x1b[K");
    }
    out.push_str("\x1b[J");
    let mut so = std::io::stdout();
    let _ = so.write_all(out.as_bytes());
    let _ = so.flush();
}

fn next_key() -> KeyEvent {
    next_key_within(None).unwrap_or(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))
}

/// The next key press, or None when `timeout` passes first.
fn next_key_within(timeout: Option<Duration>) -> Option<KeyEvent> {
    let deadline = timeout.map(|d| Instant::now() + d);
    loop {
        if let Some(dl) = deadline {
            if !event::poll(dl.saturating_duration_since(Instant::now())).unwrap_or(false) {
                return None;
            }
        }
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => return Some(k),
            Ok(Event::Resize(..)) => return Some(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
            Ok(_) => continue,
            Err(_) => return Some(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        }
    }
}

fn is_quit(k: &KeyEvent) -> bool {
    matches!(k.code, KeyCode::Esc | KeyCode::Char('q'))
        || (k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c'))
}

/// Rows of a list that fit on screen, given how many lines the rest of the view takes.
pub fn rows_that_fit(other_lines: usize) -> u64 {
    let (_, h) = size();
    h.saturating_sub(other_lines).max(3) as u64
}

/// Lines around the rows: title, blank, table header (2), blank, status, help.
const CHROME: usize = 7;
/// The cart adds up to 3 lines of totals.
const CART_TOTALS: usize = 3;

pub fn list_rows() -> u64 {
    rows_that_fit(CHROME)
}

pub fn cart_rows() -> u64 {
    rows_that_fit(CHROME + CART_TOTALS)
}

// ------------------------------------------------------------------------- lists

pub enum Mode {
    /// Search results or an offer's products; `search` allows `/` for a new search.
    Products { search: Option<(SearchParams, Sort)> },
    /// Choose one product; Enter returns it.
    Pick,
    /// This week's offers; Enter shows an offer's products.
    Offers,
    /// The cart, editable.
    Cart { basket: Value },
}

pub struct List {
    pub title: String,
    pub pages: Pages,
    pub mode: Mode,
    page: u64,
    sel: usize,
    items: Vec<Value>,
    msg: String,
    /// Search view: the text in the search bar, whether it has the keyboard, and when to search.
    query: Option<String>,
    bar: bool,
    due: Option<Instant>,
}

/// How long to wait after the last key press before searching.
const SEARCH_DELAY: Duration = Duration::from_millis(300);

enum Step {
    Stay,
    Picked(Value),
}

impl List {
    pub fn new(title: impl Into<String>, pages: Pages, mode: Mode) -> Self {
        let query = match &mode {
            Mode::Products { search: Some((params, _)) } => Some(params.query.clone()),
            _ => None,
        };
        let bar = query.is_some();
        List { title: title.into(), pages, mode, page: 0, sel: 0, items: vec![], msg: String::new(), query, bar, due: None }
    }

    pub fn starting_at(mut self, page: u64) -> Self {
        self.page = page;
        self
    }

    fn help(&self) -> &'static str {
        match &self.mode {
            Mode::Products { search: Some(_) } if self.bar => {
                "type to search · ↑↓ select · ←→ page · + add to cart · - one less · Enter details · Tab more keys · Esc quit"
            }
            Mode::Products { search: Some(_) } => {
                "↑↓ select · ←→ page · + / a add to cart · - one less · Enter details · o open · Tab or / search · q quit"
            }
            Mode::Products { search: None } => "↑↓ select · ←→ page · + / a add to cart · - one less · Enter details · o open · q back",
            Mode::Pick => "↑↓ select · ←→ page · Enter choose · d details · q skip",
            Mode::Offers => "↑↓ select · ←→ page · Enter show products · a add first product · q quit",
            Mode::Cart { .. } => "↑↓ select · ←→ page · + / - quantity · d remove · a add · Enter details · o open · r refresh · q quit",
        }
    }

    /// Search view with an empty bar and no filter that lists products on its own.
    fn nothing_to_search(&self) -> bool {
        match &self.mode {
            Mode::Products { search: Some((p, _)) } => p.query.trim().is_empty() && p.category.is_none() && !p.bonus,
            _ => false,
        }
    }

    fn load(&mut self) -> bool {
        if self.nothing_to_search() {
            self.items.clear();
            self.pages.total = 0;
            self.pages.pages = 1;
            return true;
        }
        self.status(&c(if self.query.is_some() { "Searching…" } else { "Loading…" }, DIM));
        match self.pages.page(self.page) {
            Ok(items) => {
                self.items = items;
                if self.items.is_empty() && self.page > 0 {
                    self.page = self.pages.pages.saturating_sub(1);
                    return self.load();
                }
                self.sel = self.sel.min(self.items.len().saturating_sub(1));
                true
            }
            Err(e) => {
                self.items.clear();
                self.msg = c(format!("✗ {e}"), RED);
                false
            }
        }
    }

    /// Redraw with a temporary status (e.g. while a request runs).
    fn status(&mut self, text: &str) {
        let saved = std::mem::replace(&mut self.msg, text.to_string());
        self.render();
        self.msg = saved;
    }

    fn render(&self) {
        let start = (self.page * self.pages.size) as usize + 1;
        let table = if self.items.is_empty() {
            String::new()
        } else {
            match &self.mode {
                Mode::Products { .. } | Mode::Pick => ui::product_table(&self.items, start, None, None),
                Mode::Offers => ui::segment_table(&self.items, start, None),
                Mode::Cart { basket } => ui::cart_table(basket, &self.items, start),
            }
        };
        let top = match &self.query {
            Some(q) => {
                let cursor = if !self.bar {
                    ""
                } else if ui::color_enabled() {
                    "\x1b[7m \x1b[0m"
                } else {
                    "_"
                };
                let filters = if self.title.is_empty() { String::new() } else { c(format!("   {}", self.title), DIM) };
                format!(" {} {}{cursor}{filters}", c("Search ›", if self.bar { BLUE } else { DIM }), c(q, BOLD))
            }
            None => format!(" {}", c(&self.title, BOLD)),
        };
        let mut lines = vec![top, String::new()];
        if self.items.is_empty() {
            let empty = match self.mode {
                Mode::Cart { .. } => "Your cart is empty. Press a to add something.",
                Mode::Offers => "No offers found.",
                _ if self.nothing_to_search() => "Type what you're looking for.",
                _ if self.due.is_some() => "",
                _ => "No products found.",
            };
            lines.push(format!(" {}", c(empty, DIM)));
        }
        for (i, l) in table.lines().enumerate() {
            // tables: header, separator, then one line per row
            let row = i.checked_sub(2).filter(|r| *r < self.items.len());
            lines.push(if row == Some(self.sel) { ui::highlight(l) } else { l.to_string() });
        }
        lines.push(String::new());
        let pos = format!("page {}/{} · {} {}", self.page + 1, self.pages.pages.max(1), self.pages.total, self.noun());
        let room = size().0.saturating_sub(ui::width(&pos) + 5);
        let msg = if ui::width(&self.msg) <= room { self.msg.clone() } else { ui::truncate(&ui::strip(&self.msg), room) };
        lines.push(format!(" {}{}", c(pos, DIM), if msg.is_empty() { String::new() } else { format!("   {msg}") }));
        lines.push(format!(" {}", c(self.help(), DIM)));
        draw(&lines);
    }

    fn noun(&self) -> &'static str {
        match self.mode {
            Mode::Offers => "offers",
            Mode::Cart { .. } => "products",
            _ => "results",
        }
    }

    fn selected(&self) -> Option<&Value> {
        self.items.get(self.sel)
    }

    fn go_page(&mut self, page: u64, sel: usize) {
        if page < self.pages.pages {
            self.page = page;
            self.sel = sel;
            self.load();
        }
    }

    /// Run the list until the user leaves it; for `Mode::Pick` returns the chosen product.
    pub fn run(&mut self) -> Option<Value> {
        self.load();
        loop {
            self.render();
            let wait = self.due.map(|t| t.saturating_duration_since(Instant::now()));
            let Some(k) = next_key_within(wait) else {
                self.search_now(); // stopped typing
                continue;
            };
            if k.code != KeyCode::Null {
                self.msg.clear();
            }
            if self.query.is_some() && self.search_key(&k) {
                continue;
            }
            match self.navigate(&k) {
                Some(true) => continue,
                Some(false) => {}
                None => return None,
            }
            match self.action(&k) {
                Step::Stay => {}
                Step::Picked(v) => return Some(v),
            }
        }
    }

    /// Movement keys. Some(true) when handled, Some(false) when not a movement key, None to quit.
    fn navigate(&mut self, k: &KeyEvent) -> Option<bool> {
        if is_quit(k) {
            return None;
        }
        let last_page = self.pages.pages.saturating_sub(1);
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.sel > 0 {
                    self.sel -= 1;
                } else if self.page > 0 {
                    self.go_page(self.page - 1, usize::MAX);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.sel + 1 < self.items.len() {
                    self.sel += 1;
                } else if self.page < last_page {
                    self.go_page(self.page + 1, 0);
                }
            }
            KeyCode::Left | KeyCode::PageUp | KeyCode::Char('h') => {
                if self.page > 0 {
                    self.go_page(self.page - 1, self.sel);
                }
            }
            KeyCode::Right | KeyCode::PageDown | KeyCode::Char('l') => {
                if self.page < last_page {
                    self.go_page(self.page + 1, self.sel);
                }
            }
            KeyCode::Home | KeyCode::Char('g') => self.go_page(0, 0),
            KeyCode::End | KeyCode::Char('G') => self.go_page(last_page, usize::MAX),
            KeyCode::Null => {} // resize: just redraw
            _ => return Some(false),
        }
        Some(true)
    }

    fn action(&mut self, k: &KeyEvent) -> Step {
        let Some(item) = self.selected().cloned() else {
            // empty list: only adding to the cart makes sense
            if let (Mode::Cart { .. }, KeyCode::Char('a')) = (&self.mode, k.code) {
                self.cart_add_prompt();
            }
            return Step::Stay;
        };
        match (&self.mode, k.code) {
            (Mode::Pick, KeyCode::Enter) => return Step::Picked(item),
            (Mode::Pick, KeyCode::Char('d')) => show_product(&item),
            (Mode::Products { .. }, KeyCode::Enter) => show_product(&item),
            (Mode::Products { .. }, KeyCode::Char('a' | '+' | '=')) => self.add(&item),
            (Mode::Products { .. }, KeyCode::Char('-' | '_')) => {
                self.status(&c("Updating…", DIM));
                self.msg = cart_change(&item, -1);
            }
            (Mode::Products { .. } | Mode::Cart { .. }, KeyCode::Char('o')) => {
                let id = item["id"].as_u64();
                let _ = open::that_detached(api::web_url(id.unwrap_or(0)));
            }
            (Mode::Offers, KeyCode::Enter) => self.open_offer(&item),
            (Mode::Offers, KeyCode::Char('a')) => {
                let ids: Vec<u64> = item["productIds"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
                self.status(&c("Loading products…", DIM));
                match api::products(&ids) {
                    Ok(prods) => match prods.iter().find(|p| api::orderable(p)) {
                        Some(p) => self.add(&p.clone()),
                        None => self.msg = c("No orderable products in this offer.", RED),
                    },
                    Err(e) => self.msg = c(format!("✗ {e}"), RED),
                }
            }
            (Mode::Cart { .. }, KeyCode::Enter) => show_product(&item["product"]),
            (Mode::Cart { .. }, KeyCode::Char('+' | '=')) => self.cart_change(&item, 1),
            (Mode::Cart { .. }, KeyCode::Char('-' | '_')) => self.cart_change(&item, -1),
            (Mode::Cart { .. }, KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace) => {
                let q = item["quantity"].as_i64().unwrap_or(0);
                self.cart_change(&item, -q);
            }
            (Mode::Cart { .. }, KeyCode::Char('a')) => self.cart_add_prompt(),
            (Mode::Cart { .. }, KeyCode::Char('r')) => self.cart_reload(None),
            _ => {}
        }
        Step::Stay
    }

    /// Keys for the search bar. True when handled.
    fn search_key(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if !self.bar {
            // list keys: Tab or / go back to the bar
            if matches!(k.code, KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('/')) && !ctrl {
                self.bar = true;
                return true;
            }
            return false;
        }
        let Some(q) = self.query.as_mut() else { return false };
        match k.code {
            KeyCode::Char('c') if ctrl => return false, // quit
            KeyCode::Char('+' | '-') => return false,   // add to / take from the cart
            KeyCode::Char('u') if ctrl => q.clear(),
            KeyCode::Char('w') if ctrl => {
                let keep = q.trim_end().rfind(' ').map(|i| i + 1).unwrap_or(0);
                q.truncate(keep);
            }
            KeyCode::Char(ch) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => q.push(ch),
            KeyCode::Backspace => {
                if q.pop().is_none() {
                    return true;
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.bar = false;
                self.search_now();
                return true;
            }
            KeyCode::Esc => return false, // quit
            KeyCode::Enter if self.due.is_some() => {
                self.search_now(); // Enter while a search is pending: search, don't open a product
                return true;
            }
            _ => return false,
        }
        self.due = Some(Instant::now() + SEARCH_DELAY);
        true
    }

    /// Run the search for the text in the bar (if it changed).
    fn search_now(&mut self) {
        self.due = None;
        let (Some(q), Mode::Products { search: Some((params, sort)) }) = (&self.query, &self.mode) else { return };
        let q = q.trim().to_string();
        if q == params.query {
            return;
        }
        let (params, sort) = (SearchParams { query: q, ..params.clone() }, *sort);
        self.pages = Pages::search(params.clone(), sort, self.pages.size);
        self.mode = Mode::Products { search: Some((params, sort)) };
        self.page = 0;
        self.sel = 0;
        self.load();
    }

    fn add(&mut self, p: &Value) {
        self.status(&c("Adding…", DIM));
        if matches!(self.mode, Mode::Products { .. }) {
            self.msg = cart_change(p, 1);
            return;
        }
        self.msg = match commands::add_lines(&[(p.clone(), 1)]) {
            Ok((_, mut lines)) => {
                if matches!(self.mode, Mode::Cart { .. }) {
                    lines.pop(); // the cart's totals are on screen already
                }
                lines.join("  ")
            }
            Err(e) => c(format!("✗ {e}"), RED),
        };
    }

    fn open_offer(&mut self, seg: &Value) {
        let ids: Vec<u64> = seg["productIds"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
        self.status(&c("Loading products…", DIM));
        match api::products(&ids) {
            Ok(prods) => {
                let title = seg["title"].as_str().unwrap_or("Offer").to_string();
                List::new(title, Pages::list(prods, list_rows()), Mode::Products { search: None }).run();
            }
            Err(e) => self.msg = c(format!("✗ {e}"), RED),
        }
    }

    // --------------------------------------------------------------------- cart

    fn cart_change(&mut self, item: &Value, delta: i64) {
        let id = item["id"].as_u64().unwrap_or(0);
        let q = (item["quantity"].as_i64().unwrap_or(0) + delta).max(0);
        self.status(&c("Updating…", DIM));
        match api::basket_set(&[(id, q)]) {
            Ok(b) => {
                let title = item["product"]["title"].as_str().unwrap_or("item");
                let note = if q == 0 { format!("Removed {title}") } else { format!("{q}× {title}") };
                self.cart_reload(Some(b));
                self.msg = format!("{} {note}", c("✓", GREEN));
            }
            Err(e) => self.msg = c(format!("✗ {e}"), RED),
        }
    }

    fn cart_add_prompt(&mut self) {
        let Some(text) = self.input("Add to cart (text or id): ") else { return };
        if text.is_empty() {
            return;
        }
        self.status(&c(format!("Finding “{text}”…"), DIM));
        match commands::best_match(&text, false, &[]) {
            Ok(Some((p, _))) => {
                self.add(&p);
                let msg = std::mem::take(&mut self.msg);
                self.cart_reload(None);
                self.msg = msg;
            }
            Ok(None) => self.msg = c(format!("Nothing orderable found for “{text}”."), RED),
            Err(e) => self.msg = c(format!("✗ {e}"), RED),
        }
    }

    /// Show the given basket (after a change) or fetch it again.
    fn cart_reload(&mut self, basket: Option<Value>) {
        let basket = match basket {
            Some(b) => b,
            None => {
                self.status(&c("Loading cart…", DIM));
                match api::basket() {
                    Ok(b) => b,
                    Err(e) => {
                        self.msg = c(format!("✗ {e}"), RED);
                        return;
                    }
                }
            }
        };
        let items = basket["items"].as_array().cloned().unwrap_or_default();
        self.pages = Pages::list(items, self.pages.size);
        self.mode = Mode::Cart { basket };
        self.load();
    }

    // --------------------------------------------------------------------- input

    /// A one-line text field in the status line. None when cancelled with Esc.
    fn input(&mut self, label: &str) -> Option<String> {
        let mut text = String::new();
        let _ = execute!(std::io::stdout(), cursor::Show);
        let result = loop {
            self.status(&format!("{}{}", c(label, BLUE), text));
            let k = next_key();
            match k.code {
                KeyCode::Enter => break Some(text.trim().to_string()),
                KeyCode::Esc => break None,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break None,
                KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(ch) => text.push(ch),
                _ => {}
            }
        };
        let _ = execute!(std::io::stdout(), cursor::Hide);
        result
    }
}

/// Full product details; any key goes back.
/// Full product details. + / a adds one to the cart, - takes one out, o opens ah.nl, other keys go back.
pub fn show_product(p: &Value) {
    let id = api::id(p);
    draw(&[String::new(), format!(" {}", c("Loading…", DIM))]);
    let full = api::product(id).unwrap_or_else(|| p.clone());
    let panel: Vec<String> = ui::product_panel(&full).lines().map(|l| format!(" {l}")).collect();
    let orderable = api::orderable(&full);
    let mut msg = in_cart_note(id);
    loop {
        let mut lines = vec![String::new()];
        lines.extend(panel.iter().cloned());
        lines.push(String::new());
        lines.push(format!(" {}", fit(&msg)));
        let keys = if orderable { "+ / a add to cart · - one less · o open on ah.nl · any other key: back" } else { "o open on ah.nl · any other key: back" };
        lines.push(format!(" {}", c(keys, DIM)));
        draw(&lines);
        let k = next_key();
        match k.code {
            KeyCode::Null => {}
            KeyCode::Char('+' | 'a' | '=') if orderable => {
                draw_status(&lines, &c("Adding…", DIM));
                msg = cart_change(&full, 1);
            }
            KeyCode::Char('-' | '_') if orderable => {
                draw_status(&lines, &c("Updating…", DIM));
                msg = cart_change(&full, -1);
            }
            KeyCode::Char('o') => {
                let _ = open::that_detached(api::web_url(id));
            }
            _ => return,
        }
    }
}

fn draw_status(lines: &[String], text: &str) {
    let mut l = lines.to_vec();
    let n = l.len();
    if n >= 2 {
        l[n - 2] = format!(" {text}");
    }
    draw(&l);
}

/// A status message cut to the screen width.
fn fit(msg: &str) -> String {
    let room = size().0.saturating_sub(3);
    if ui::width(msg) <= room { msg.to_string() } else { ui::truncate(&ui::strip(msg), room) }
}

/// "3 in your cart" for a product, or nothing.
fn in_cart_note(id: u64) -> String {
    let n = api::basket().ok().and_then(|b| {
        b["items"].as_array()?.iter().find(|i| i["id"].as_u64() == Some(id)).and_then(|i| i["quantity"].as_i64())
    });
    match n {
        Some(n) if n > 0 => c(format!("{n} in your cart"), GREEN),
        _ => String::new(),
    }
}

/// Add (`delta` > 0) or take out (`delta` < 0) some of a product; returns the message to show.
pub fn cart_change(p: &Value, delta: i64) -> String {
    let id = api::id(p);
    let title = api::title(p).to_string();
    if delta > 0 {
        return match api::basket_add(&[(id, delta)]) {
            Ok(b) => {
                let n = b["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|i| i["id"].as_u64() == Some(id))
                    .and_then(|i| i["quantity"].as_i64());
                match n {
                    Some(n) => {
                        let total = ui::euro(b["summary"]["price"]["totalPrice"]["amount"].as_f64());
                        format!("{} {n}× in cart: {title}  {}", c("✓", GREEN), c(format!("(cart: {total})"), DIM))
                    }
                    None => c(format!("✗ {title} was not added (not available?)"), RED),
                }
            }
            Err(e) => c(format!("✗ {e}"), RED),
        };
    }
    let current = match api::basket() {
        Ok(b) => b["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["id"].as_u64() == Some(id))
            .and_then(|i| i["quantity"].as_i64())
            .unwrap_or(0),
        Err(e) => return c(format!("✗ {e}"), RED),
    };
    if current == 0 {
        return c(format!("{title} isn't in your cart."), DIM);
    }
    let q = (current + delta).max(0);
    match api::basket_set(&[(id, q)]) {
        Ok(b) => {
            let total = ui::euro(b["summary"]["price"]["totalPrice"]["amount"].as_f64());
            let what = if q == 0 { format!("Removed from cart: {title}") } else { format!("{q}× in cart: {title}") };
            format!("{} {what}  {}", c("✓", GREEN), c(format!("(cart: {total})"), DIM))
        }
        Err(e) => c(format!("✗ {e}"), RED),
    }
}

/// Let the user choose a product from a list (for `cart add --pick`).
pub fn pick(title: &str, cands: Vec<Value>) -> Option<Value> {
    let Ok(_screen) = Screen::enter() else { return cands.into_iter().next() };
    List::new(title, Pages::list(cands, list_rows()), Mode::Pick).run()
}
