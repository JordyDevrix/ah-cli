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
use crate::app::{self, Crumb, Global, View};
use crate::commands::{self, Pages};
use crate::ui::{self, BLUE, BOLD, BORDER, DIM, GREEN, RED, c};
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
        ui::set_width(None); // back to the terminal's width for plain output
        if !ACTIVE.swap(false, Ordering::Relaxed) {
            return;
        }
        let _ = execute!(std::io::stdout(), event::DisableMouseCapture, cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

pub fn size() -> (usize, usize) {
    terminal::size().map(|(w, h)| (w as usize, h as usize)).unwrap_or((100, 30))
}

/// Draw a frame: each line cleared to its end, nothing left over below.
pub fn draw(lines: &[String]) {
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

pub fn next_key() -> KeyEvent {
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

/// How a view was left.
pub enum Exit {
    /// Esc (or q below the top): back to where it was opened from.
    Back,
    /// Ctrl-C, `:q`, or q at a top-level view.
    Quit,
    /// Another view (a number key or a command).
    Go(View),
    /// `:refresh`.
    Refresh,
    /// A product chosen in the picker.
    Picked(Value),
}

/// Esc goes back; q goes back too, except at a top-level view of the app, where it quits.
pub fn leave_key(k: &KeyEvent) -> Option<Exit> {
    match k.code {
        KeyCode::Esc => Some(Exit::Back),
        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => Some(Exit::Quit),
        KeyCode::Char('q') if app::active() && app::at_root() => Some(Exit::Quit),
        KeyCode::Char('q') => Some(Exit::Back),
        _ => None,
    }
}

/// Leave the full-screen view for a while (to log in in the browser and the terminal), then come back.
pub fn suspended<T>(f: impl FnOnce() -> T) -> T {
    let mut out = std::io::stdout();
    let _ = execute!(out, cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
    ACTIVE.store(false, Ordering::Relaxed);
    let r = f();
    println!("\n{}", c("Press Enter to go back to ah.", DIM));
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    ACTIVE.store(true, Ordering::Relaxed);
    let _ = terminal::enable_raw_mode();
    let _ = execute!(out, terminal::EnterAlternateScreen, cursor::Hide);
    r
}

// ------------------------------------------------------------------------- layout

/// One line inside the app's frame, padded (or cut) to `inner` columns; a highlighted row keeps its
/// background up to the frame.
fn boxed(line: &str, inner: usize) -> String {
    let (core, hl) = cut(line, inner);
    let pad = " ".repeat(inner.saturating_sub(ui::width(&core)));
    let reset = if hl { "\x1b[0m" } else { "" };
    format!("{}{core}{pad}{reset}{}", c("│", BORDER), c("│", BORDER))
}

/// A line cut to `width` columns (losing its colours only when it's too long), and whether it's a
/// highlighted row, whose background reaches to the line's end: then the result leaves it open.
fn cut(line: &str, width: usize) -> (String, bool) {
    const HL_END: &str = "\x1b[K\x1b[0m";
    let hl = line.ends_with(HL_END);
    let core = if hl { &line[..line.len() - HL_END.len()] } else { line };
    let core = if ui::width(core) > width { ui::truncate(&ui::strip(core), width) } else { core.to_string() };
    (core, hl)
}

/// The width views lay out their content for: one column less than the screen (content is indented by a
/// space), and inside the frame when the app shows one.
fn prepare_width() {
    let framed = app::header_height() > 0;
    let w = size().0;
    ui::set_width(Some(if framed { w.saturating_sub(3) } else { w.saturating_sub(1) }).filter(|w| *w > 0));
}

/// Where `screen` puts the body: (first column, first row, columns, rows).
pub fn body_area() -> (usize, usize, usize, usize) {
    let (w, h) = size();
    let header = app::header_height();
    if header > 0 { (1, header + 1, w.saturating_sub(2), h.saturating_sub(header + 4)) } else { (0, 1, w.saturating_sub(1), h.saturating_sub(4)) }
}

/// Draw a view. In the app, with room for it: the header, a frame titled `title` · `right` around
/// `body`, then the status line, and the breadcrumbs with `keys`. Otherwise a title bar, `body`, status
/// and keys.
pub fn screen(title: &str, right: &str, body: Vec<String>, status: &str, keys: &[(&str, &str)]) {
    let (w, h) = size();
    let header = app::header_height();
    let mut lines = vec![];
    if header > 0 {
        lines.extend(app::header(w));
        let inner = w.saturating_sub(2);
        let label = if right.is_empty() { format!(" {title} ") } else { format!(" {title} {} {right} ", c("·", DIM)) };
        let fill = inner.saturating_sub(ui::width(&label) + 1);
        lines.push(format!("{}{label}{}", c("╭─", BORDER), c(format!("{}╮", "─".repeat(fill)), BORDER)));
        let rows = h.saturating_sub(header + 4);
        for i in 0..rows {
            lines.push(boxed(body.get(i).map(String::as_str).unwrap_or(""), inner));
        }
        lines.push(c(format!("╰{}╯", "─".repeat(inner)), BORDER));
        lines.push(format!(" {}", fit(status)));
        let crumbs = app::crumbs();
        let version = crate::update::label();
        let room = w.saturating_sub(ui::width(&crumbs) + ui::width(&version) + 6);
        lines.push(with_right(format!(" {crumbs}   {}", ui::keys(keys, room)), &version, w));
    } else {
        lines.push(ui::title_bar(title, right, w));
        for l in body.iter().take(h.saturating_sub(4)) {
            let (core, hl) = cut(l, w.saturating_sub(1));
            lines.push(if hl { format!("{core}\x1b[K\x1b[0m") } else { core });
        }
        lines.push(String::new());
        lines.push(format!(" {}", fit(status)));
        let version = crate::update::label();
        let room = w.saturating_sub(ui::width(&version) + 4);
        lines.push(with_right(format!(" {}", ui::keys(keys, room)), &version, w));
    }
    draw(&lines);
}

/// `left`, with `right` against the right edge of a `w`-column line (left out when there's no room).
fn with_right(left: String, right: &str, w: usize) -> String {
    let gap = w.saturating_sub(ui::width(&left) + ui::width(right) + 1);
    if gap == 0 { left } else { format!("{left}{}{right}", " ".repeat(gap)) }
}

/// A view with just a message (for errors); Esc goes back, the view keys work.
pub fn message(title: &str, text: &str) -> Exit {
    let mut msg = String::new();
    loop {
        prepare_width();
        let body = vec![String::new(), format!("  {text}")];
        screen(&c(title, BOLD), "", body.clone(), &msg, &[("Esc", "back")]);
        let k = next_key();
        let mut status = |s: &str| screen(&c(title, BOLD), "", body.clone(), s, &[]);
        match app::global_key(&k, &mut status) {
            Some(Global::Exit(Exit::Refresh)) | Some(Global::Done) => {}
            Some(Global::Exit(e)) => return e,
            Some(Global::Msg(m)) => msg = m,
            None if k.code == KeyCode::Null => {}
            None => return leave_key(&k).unwrap_or(Exit::Back),
        }
    }
}

/// Rows of a list that fit on screen, given how many lines the rest of the view takes.
pub fn rows_that_fit(other_lines: usize) -> u64 {
    let (_, h) = size();
    h.saturating_sub(other_lines + app::header_height()).max(3) as u64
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

/// When to search after a key press at `now`: after a pause in typing, but never sooner than
/// `SEARCH_GAP` after the previous search.
fn search_at(now: Instant, last_search: Option<Instant>) -> Instant {
    let soon = now + SEARCH_DELAY;
    last_search.map_or(soon, |t| soon.max(t + SEARCH_GAP))
}

pub enum Mode {
    /// Search results or an offer's products; `search` allows `/` for a new search.
    Products { search: Option<(SearchParams, Sort)> },
    /// Choose one product; Enter returns it.
    Pick,
    /// This week's offers (or only your own); Enter shows an offer's products, m switches all / your own.
    Offers { mine: bool },
    /// Allerhande recipes; Enter shows one.
    Recipes,
    /// A recipe's ingredients; Enter searches products for one, + adds the best match, p shows the steps.
    Ingredients { recipe: Value },
    /// Stores near a postal code; Enter shows one, c changes the postal code.
    Stores,
    /// The cart, editable.
    Cart { basket: Value },
    /// Product categories; Enter lists a category's products.
    Categories,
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
    /// When the last search was sent, to keep searches at least `SEARCH_GAP` apart.
    last_search: Option<Instant>,
    /// "prices from 14:05 (cached)" when the rows aren't fresh from AH.
    note: Option<String>,
    /// + and - presses not sent to AH yet.
    cart: PendingCart,
}

/// How long to wait after the last key press before searching.
const SEARCH_DELAY: Duration = Duration::from_millis(500);
/// The least time between two searches while typing, so slow typing doesn't search on every letter.
const SEARCH_GAP: Duration = Duration::from_millis(1000);
/// Shorter queries aren't searched (one letter matches everything).
const MIN_QUERY: usize = 2;

enum Step {
    Stay,
    Exit(Exit),
}

/// Back from a view opened inside another: stay; anything else (another view, quit) goes up.
fn nested(e: Exit) -> Step {
    match e {
        Exit::Back => Step::Stay,
        other => Step::Exit(other),
    }
}

impl List {
    pub fn new(title: impl Into<String>, pages: Pages, mode: Mode) -> Self {
        let query = match &mode {
            Mode::Products { search: Some((params, _)) } => Some(params.query.clone()),
            _ => None,
        };
        let bar = query.is_some();
        List { title: title.into(), pages, mode, page: 0, sel: 0, items: vec![], msg: String::new(), query, bar, due: None, last_search: None, note: None, cart: PendingCart::default() }
    }

    pub fn starting_at(mut self, page: u64) -> Self {
        self.page = page;
        self
    }

    fn help(&self) -> &'static [(&'static str, &'static str)] {
        match &self.mode {
            Mode::Products { search: Some(_) } if self.bar => &[
                ("↑↓", "select"),
                ("←→", "page"),
                ("+", "add to cart"),
                ("-", "one less"),
                ("Enter", "details"),
                ("Tab", "more keys"),
                ("Esc", "back"),
                ("Ctrl-R", "refresh"),
            ],
            Mode::Products { search: Some(_) } => &[
                ("↑↓", "select"),
                ("←→", "page"),
                ("+", "add"),
                ("-", "one less"),
                ("Enter", "details"),
                ("o", "open"),
                ("/", "search"),
                ("Esc", "back"),
                ("Ctrl-R", "refresh"),
            ],
            Mode::Products { search: None } => {
                &[("↑↓", "select"), ("←→", "page"), ("+", "add"), ("-", "one less"), ("Enter", "details"), ("o", "open"), ("Esc", "back"), ("Ctrl-R", "refresh")]
            }
            Mode::Pick => &[("↑↓", "select"), ("←→", "page"), ("Enter", "choose"), ("d", "details"), ("q", "skip")],
            Mode::Offers { mine: false } => {
                &[("↑↓", "select"), ("←→", "page"), ("Enter", "products"), ("a", "add first product"), ("m", "your own"), ("Esc", "back"), ("Ctrl-R", "refresh")]
            }
            Mode::Offers { mine: true } => &[("↑↓", "select"), ("Enter", "products"), ("a", "add first product"), ("m", "all offers"), ("Esc", "back")],
            Mode::Recipes => &[("↑↓", "select"), ("←→", "page"), ("Enter", "ingredients"), ("s", "search again"), ("Esc", "back")],
            Mode::Ingredients { .. } => {
                &[("↑↓", "select"), ("+", "add best match"), ("Enter", "find products"), ("p", "preparation"), ("Esc", "back")]
            }
            Mode::Stores => &[("↑↓", "select"), ("Enter", "details"), ("m", "map"), ("c", "change postal code"), ("Esc", "back")],
            Mode::Categories => &[("↑↓", "select"), ("←→", "page"), ("Enter", "products"), ("Esc", "back")],
            Mode::Cart { .. } => &[
                ("↑↓", "select"),
                ("+ -", "quantity"),
                ("d", "remove"),
                ("a", "add"),
                ("Enter", "details"),
                ("o", "open"),
                ("r", "refresh"),
                ("Esc", "back"),
            ],
        }
    }

    /// Search view with nothing worth searching for yet: an empty bar and no filter that lists products
    /// on its own, or a single letter.
    fn nothing_to_search(&self) -> bool {
        match &self.mode {
            Mode::Products { search: Some((p, _)) } => {
                let n = p.query.trim().chars().count();
                (n > 0 && n < MIN_QUERY) || (n == 0 && p.category.is_none() && !p.bonus)
            }
            _ => false,
        }
    }

    fn too_short(&self) -> bool {
        self.query.as_ref().is_some_and(|q| (1..MIN_QUERY).contains(&q.trim().chars().count()))
    }

    fn load(&mut self) -> bool {
        if self.nothing_to_search() {
            self.items.clear();
            self.pages.total = 0;
            self.pages.pages = 1;
            return true;
        }
        self.status(&c(if self.query.is_some() { "Searching…" } else { "Loading…" }, DIM));
        let _ = crate::cache::take_source();
        let loaded = self.pages.page(self.page);
        self.note = crate::cache::source_note(crate::cache::take_source());
        match loaded {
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
        prepare_width();
        let start = (self.page * self.pages.size) as usize + 1;
        let table = if self.items.is_empty() {
            String::new()
        } else {
            match &self.mode {
                Mode::Products { .. } | Mode::Pick => ui::product_table(&self.items, start, None, None),
                Mode::Offers { .. } => ui::segment_table(&self.items, start, None),
                Mode::Recipes => ui::recipe_table(&self.items, start, None),
                Mode::Ingredients { .. } => ui::ingredient_table(&self.items, start),
                Mode::Stores => ui::store_table(&self.items, start, None),
                Mode::Cart { basket } => ui::cart_table(basket, &self.items, start),
                Mode::Categories => ui::category_table(&self.items, start),
            }
        };
        let pos = format!("{} {}  ·  page {}/{}", self.pages.total, self.noun(), self.page + 1, self.pages.pages.max(1));
        let (title, second) = match &self.query {
            Some(q) => {
                let cursor = if !self.bar {
                    ""
                } else if ui::color_enabled() {
                    "\x1b[7m \x1b[0m"
                } else {
                    "_"
                };
                let text = if q.is_empty() && self.bar { c("type what you're looking for", DIM) } else { c(q, BOLD) };
                let text = if q.is_empty() && self.bar { format!("{cursor}{text}") } else { format!("{text}{cursor}") };
                let filters = if self.title.is_empty() { String::new() } else { c(format!("   {}", self.title), DIM) };
                (c("Search", BOLD), format!(" {} {text}{filters}", c("›", if self.bar { BLUE } else { DIM })))
            }
            None => (c(&self.title, BOLD), String::new()),
        };
        let right = match &self.note {
            Some(n) => format!("{}  ·  {}", c(n, ui::YELLOW_DIM), c(pos, DIM)),
            None => c(pos, DIM),
        };
        let mut body = vec![second];
        if self.items.is_empty() {
            let empty = match self.mode {
                Mode::Cart { .. } => "Your cart is empty. Press a to add something.",
                Mode::Offers { mine: true } => "No offers of your own this week.",
                Mode::Offers { .. } => "No offers found.",
                Mode::Recipes => "No recipes found. Press s to search again.",
                Mode::Ingredients { .. } => "This recipe lists no ingredients.",
                Mode::Stores => "No stores found. Press c for another postal code.",
                Mode::Categories => "No categories found.",
                _ if self.too_short() => "Keep typing…",
                _ if self.nothing_to_search() => "Type what you're looking for.",
                _ if self.due.is_some() => "",
                _ => "No products found.",
            };
            body.push(format!(" {}", c(empty, DIM)));
        }
        for (i, l) in table.lines().enumerate() {
            // tables: header, separator, then one line per row
            let row = i.checked_sub(2).filter(|r| *r < self.items.len());
            body.push(if row == Some(self.sel) { ui::highlight(l) } else { l.to_string() });
        }
        screen(&title, &right, body, &self.msg, self.help());
    }

    /// Fetch what's on screen again from AH, past the cache (Ctrl-R, F5; r in the cart).
    fn refresh(&mut self) {
        let was = crate::cache::set_fresh(true);
        self.pages.forget();
        if matches!(self.mode, Mode::Cart { .. }) {
            self.status(&c("Loading cart…", DIM));
            match api::basket_refresh() {
                Ok(b) => self.cart_reload(Some(b)),
                Err(e) => self.msg = c(format!("✗ {e}"), RED),
            }
        } else {
            self.load();
        }
        crate::cache::set_fresh(was);
    }

    fn noun(&self) -> &'static str {
        match self.mode {
            Mode::Offers { .. } => "offers",
            Mode::Recipes => "recipes",
            Mode::Ingredients { .. } => "ingredients",
            Mode::Stores => "stores",
            Mode::Cart { .. } => "products",
            Mode::Categories => "categories",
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

    /// Run the list until the user leaves it (in the picker: chooses a product). Cart changes still
    /// waiting are sent before it returns.
    pub fn run(&mut self) -> Exit {
        let exit = self.run_keys();
        self.send_cart();
        exit
    }

    fn run_keys(&mut self) -> Exit {
        self.load();
        loop {
            self.render();
            let search_wait = self.due.map(|t| t.saturating_duration_since(Instant::now()));
            let wait = [search_wait, self.cart.wait()].into_iter().flatten().min();
            let Some(k) = next_key_within(wait) else {
                // a pause: send the cart changes, and search when typing stopped
                if self.cart.is_due() {
                    self.send_cart();
                }
                if self.due.is_some_and(|t| t <= Instant::now()) {
                    self.search_now();
                }
                continue;
            };
            let batched = is_cart_key(&k) && !(matches!(self.mode, Mode::Cart { .. }) && k.code == KeyCode::Char('a'));
            if k.code != KeyCode::Null && !(batched && self.cart.any()) {
                self.msg.clear();
            }
            if self.cart.any() && !batched && !is_move_key(&k) {
                self.send_cart(); // before anything that may look at the cart or leave
            }
            if self.query.is_some() && self.search_key(&k) {
                continue;
            }
            let global = {
                let mut status = |s: &str| self.status(s);
                app::global_key(&k, &mut status)
            };
            match global {
                Some(Global::Exit(Exit::Refresh)) => {
                    self.refresh();
                    continue;
                }
                Some(Global::Exit(e)) => return e,
                Some(Global::Msg(m)) => {
                    self.msg = m;
                    continue;
                }
                Some(Global::Done) => continue,
                None => {}
            }
            if let Some(e) = leave_key(&k) {
                return e;
            }
            if self.navigate(&k) {
                continue;
            }
            if let Step::Exit(e) = self.action(&k) {
                return e;
            }
        }
    }

    /// Movement keys; true when handled.
    fn navigate(&mut self, k: &KeyEvent) -> bool {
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
            KeyCode::F(5) => self.refresh(),
            KeyCode::Char('r') if k.modifiers.contains(KeyModifiers::CONTROL) => self.refresh(),
            KeyCode::Home | KeyCode::Char('g') => self.go_page(0, 0),
            KeyCode::End | KeyCode::Char('G') => self.go_page(last_page, usize::MAX),
            KeyCode::Null => {} // resize: just redraw
            _ => return false,
        }
        true
    }

    fn action(&mut self, k: &KeyEvent) -> Step {
        // keys that work on an empty list too
        match (&self.mode, k.code) {
            (Mode::Offers { mine }, KeyCode::Char('m')) => {
                return Step::Exit(Exit::Go(View::Offers(app::OfferFilter { mine: !mine, ..Default::default() })));
            }
            (Mode::Recipes, KeyCode::Char('s' | '/')) => return Step::Exit(Exit::Go(View::Recipes(String::new()))),
            (Mode::Stores, KeyCode::Char('m')) => {
                let id = self.selected().and_then(|s| s["id"].as_u64());
                let _crumb = Crumb::push("map");
                return nested(crate::map::run(id, ""));
            }
            (Mode::Stores, KeyCode::Char('c')) => {
                self.change_postal_code();
                return Step::Stay;
            }
            _ => {}
        }
        let Some(item) = self.selected().cloned() else {
            // empty list: only adding to the cart makes sense
            if let (Mode::Cart { .. }, KeyCode::Char('a')) = (&self.mode, k.code) {
                self.cart_add_prompt();
            }
            return Step::Stay;
        };
        match (&self.mode, k.code) {
            (Mode::Pick, KeyCode::Enter) => return Step::Exit(Exit::Picked(item)),
            (Mode::Pick, KeyCode::Char('d')) => return nested(show_product(&item)),
            (Mode::Products { .. }, KeyCode::Enter) => return nested(show_product(&item)),
            (Mode::Products { .. }, KeyCode::Char('a' | '+' | '=')) => self.msg = self.cart.change(api::id(&item), api::title(&item), 1),
            (Mode::Products { .. }, KeyCode::Char('-' | '_')) => self.msg = self.cart.change(api::id(&item), api::title(&item), -1),
            (Mode::Products { .. } | Mode::Cart { .. }, KeyCode::Char('o')) => {
                let id = item["id"].as_u64();
                let _ = open::that_detached(api::web_url(id.unwrap_or(0)));
            }
            (Mode::Offers { .. }, KeyCode::Enter) => return self.open_offer(&item),
            (Mode::Recipes, KeyCode::Enter) => {
                let id = item["id"].as_u64().unwrap_or(0);
                self.status(&c("Loading recipe…", DIM));
                match api::recipe(id) {
                    Ok(r) => return nested(show_recipe(&r)),
                    Err(e) => self.msg = c(format!("✗ {e}"), RED),
                }
            }
            (Mode::Ingredients { .. }, KeyCode::Enter) => return self.ingredient_search(&item),
            (Mode::Ingredients { .. }, KeyCode::Char('+' | '=' | 'a')) => self.ingredient_add(&item),
            (Mode::Ingredients { recipe }, KeyCode::Char('p')) => {
                let steps: Vec<String> = recipe["preparation"]["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .enumerate()
                    .map(|(i, s)| format!("{}. {}", i + 1, ui::unescape(s)))
                    .collect();
                let title = recipe["title"].as_str().unwrap_or("Recipe").to_string();
                return nested(show_text("Preparation", &title, &steps));
            }
            (Mode::Stores, KeyCode::Enter) => {
                let lines: Vec<String> = ui::store_panel(&item).lines().map(str::to_string).collect();
                return nested(show_text(item["name"].as_str().unwrap_or("Store"), "", &lines));
            }
            (Mode::Categories, KeyCode::Enter) => return self.open_category(&item),
            (Mode::Offers { .. }, KeyCode::Char('a')) => {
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
            (Mode::Cart { .. }, KeyCode::Enter) => {
                let step = nested(show_product(&item["product"]));
                self.cart_reload(None); // the product page may have changed the quantity
                return step;
            }
            (Mode::Cart { .. }, KeyCode::Char('+' | '=')) => self.cart_bump(&item, 1),
            (Mode::Cart { .. }, KeyCode::Char('-' | '_')) => self.cart_bump(&item, -1),
            (Mode::Cart { .. }, KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace) => {
                let q = item["quantity"].as_i64().unwrap_or(0);
                self.cart_change(&item, -q);
            }
            (Mode::Cart { .. }, KeyCode::Char('a')) => self.cart_add_prompt(),
            (Mode::Cart { .. }, KeyCode::Char('r')) => self.refresh(),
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
        self.due = Some(search_at(Instant::now(), self.last_search));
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
        if !self.nothing_to_search() {
            self.last_search = Some(Instant::now());
        }
        self.load();
    }

    fn add(&mut self, p: &Value) {
        self.status(&c("Adding…", DIM));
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

    fn open_offer(&mut self, seg: &Value) -> Step {
        let ids: Vec<u64> = seg["productIds"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
        self.status(&c("Loading products…", DIM));
        match api::products(&ids) {
            Ok(prods) => {
                let title = seg["title"].as_str().unwrap_or("Offer").to_string();
                let _crumb = Crumb::push(title.clone());
                return nested(List::new(title, Pages::list(prods, list_rows()), Mode::Products { search: None }).run());
            }
            Err(e) => self.msg = c(format!("✗ {e}"), RED),
        }
        Step::Stay
    }

    /// A category's products, in a search view filtered on it.
    fn open_category(&mut self, cat: &Value) -> Step {
        let Some(id) = cat["id"].as_str().and_then(|i| i.parse::<u64>().ok()) else { return Step::Stay };
        let name = cat["name"].as_str().unwrap_or("Category").to_string();
        let _crumb = Crumb::push(name.clone());
        let params = SearchParams { category: Some(id), ..Default::default() };
        let pages = Pages::search(params.clone(), Sort::Relevance, list_rows());
        let mut list = List::new(name, pages, Mode::Products { search: Some((params, Sort::Relevance)) });
        list.bar = false;
        nested(list.run())
    }

    // --------------------------------------------------------------------- cart

    /// + or - on a cart row: the row shows the new quantity at once, AH gets it after a pause.
    fn cart_bump(&mut self, item: &Value, delta: i64) {
        let id = item["id"].as_u64().unwrap_or(0);
        let title = item["product"]["title"].as_str().unwrap_or("item").to_string();
        self.msg = self.cart.change(id, &title, delta);
        if let (Some(q), Some(row)) = (self.cart.wanted(id), self.items.get_mut(self.sel)) {
            row["quantity"] = q.into();
        }
    }

    /// Send the waiting + and - presses, and show the result.
    fn send_cart(&mut self) {
        if !self.cart.any() {
            return;
        }
        self.status(&c("Saving cart…", DIM));
        let Some((msg, basket)) = self.cart.flush() else { return };
        if let (Mode::Cart { .. }, Some(b)) = (&self.mode, basket) {
            self.cart_reload(Some(b));
        } else if matches!(self.mode, Mode::Cart { .. }) {
            self.cart_reload(None); // undo the quantities shown but not saved
        }
        self.msg = msg;
    }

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

    // --------------------------------------------------------------------- recipes and stores

    /// What to search for an ingredient: its name ("knoflook"), not the amount.
    fn ingredient_query(item: &Value) -> String {
        ui::unescape(item["name"]["singular"].as_str().or(item["text"].as_str()).unwrap_or(""))
    }

    /// Enter on an ingredient: the products for it, to choose from.
    fn ingredient_search(&mut self, item: &Value) -> Step {
        let q = Self::ingredient_query(item);
        let _crumb = Crumb::push(q.clone());
        let params = SearchParams { query: q, ..Default::default() };
        let pages = Pages::search(params.clone(), Sort::Relevance, list_rows());
        let mut list = List::new("", pages, Mode::Products { search: Some((params, Sort::Relevance)) });
        list.bar = false;
        nested(list.run())
    }

    /// + on an ingredient: the best match goes into the cart (batched like any +).
    fn ingredient_add(&mut self, item: &Value) {
        let q = Self::ingredient_query(item);
        self.status(&c(format!("Finding “{q}”…"), DIM));
        self.msg = match commands::best_match(&q, false, &[]) {
            Ok(Some((p, _))) => self.cart.change(api::id(&p), api::title(&p), 1),
            Ok(None) => c(format!("Nothing orderable found for “{q}”. Enter shows what there is."), RED),
            Err(e) => c(format!("✗ {e}"), RED),
        };
    }

    /// c in the stores list: another postal code.
    fn change_postal_code(&mut self) {
        let Some(pc) = self.input("Postal code: ") else { return };
        if !api::valid_postal_code(&pc) {
            self.msg = c(format!("“{pc}” isn't a Dutch postal code (like 3584AA)."), RED);
            return;
        }
        self.status(&c("Finding stores…", DIM));
        match api::stores(&pc, STORES_SHOWN) {
            Ok(stores) => {
                api::save_postal_code(&pc);
                self.title = format!("Stores near {}", pc.to_uppercase());
                self.pages = Pages::list(stores, self.pages.size);
                self.mode = Mode::Stores;
                self.page = 0;
                self.sel = 0;
                self.load();
            }
            Err(e) => self.msg = c(format!("✗ {e}"), RED),
        }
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

/// How many stores the stores view lists.
const STORES_SHOWN: u64 = 20;

/// A recipe: its ingredients as a list (Enter finds products, + adds the best match), p for the steps.
pub fn show_recipe(r: &Value) -> Exit {
    let title = ui::unescape(r["title"].as_str().unwrap_or("Recipe"));
    let _crumb = Crumb::push(ui::truncate(&title, 30));
    let facts = ui::recipe_facts(r);
    let label = if facts.is_empty() { title } else { format!("{title} · {facts}") };
    let items = r["ingredients"].as_array().cloned().unwrap_or_default();
    List::new(label, Pages::list(items, list_rows()), Mode::Ingredients { recipe: r.clone() }).run()
}

/// The stores near a postal code.
pub fn stores_view(postal_code: &str) -> Exit {
    prepare_width();
    screen(&c("Stores", BOLD), "", vec![String::new(), format!(" {}", c("Finding stores…", DIM))], "", &[]);
    match api::stores(postal_code, STORES_SHOWN) {
        Ok(stores) => {
            let title = format!("Stores near {}", postal_code.to_uppercase());
            List::new(title, Pages::list(stores, list_rows()), Mode::Stores).run()
        }
        Err(e) => message("Stores", &c(format!("✗ {e}"), RED)),
    }
}

/// Lines of text to read, scrolled with the arrow keys; Esc goes back.
pub fn show_text(title: &str, right: &str, lines: &[String]) -> Exit {
    let _crumb = Crumb::push(ui::truncate(title, 30));
    let mut top = 0usize;
    let mut msg = String::new();
    loop {
        prepare_width();
        let (w, h) = size();
        let inner = if app::header_height() > 0 { w.saturating_sub(3) } else { w.saturating_sub(1) };
        // wrap long plain lines to the width
        let mut wrapped: Vec<String> = vec![];
        for l in lines {
            if ui::width(l) <= inner {
                wrapped.push(format!(" {l}"));
                continue;
            }
            let mut cur = String::new();
            for word in ui::strip(l).split(' ') {
                if ui::width(&cur) + ui::width(word) + 1 > inner.saturating_sub(3) && !cur.is_empty() {
                    wrapped.push(format!(" {cur}"));
                    cur = "   ".into();
                }
                if !cur.trim().is_empty() {
                    cur.push(' ');
                }
                cur.push_str(word);
            }
            wrapped.push(format!(" {cur}"));
        }
        let room = h.saturating_sub(app::header_height() + 4).max(3);
        let last = wrapped.len().saturating_sub(room);
        top = top.min(last);
        let body: Vec<String> = wrapped.iter().skip(top).take(room).cloned().collect();
        let pos = if wrapped.len() > room { c(format!("{}–{} of {}", top + 1, (top + room).min(wrapped.len()), wrapped.len()), DIM) } else { String::new() };
        let right = if right.is_empty() { pos } else if pos.is_empty() { c(right, DIM) } else { format!("{}  ·  {pos}", c(right, DIM)) };
        let title = c(title, BOLD);
        screen(&title, &right, body.clone(), &msg, &[("↑↓", "scroll"), ("PgUp PgDn", "page"), ("Esc", "back")]);
        let k = next_key();
        let mut status = |s: &str| screen(&title, &right, body.clone(), s, &[]);
        match app::global_key(&k, &mut status) {
            Some(Global::Exit(Exit::Refresh)) | Some(Global::Done) => continue,
            Some(Global::Exit(e)) => return e,
            Some(Global::Msg(m)) => {
                msg = m;
                continue;
            }
            None => {}
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => top = top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => top = (top + 1).min(last),
            KeyCode::PageUp | KeyCode::Left => top = top.saturating_sub(room),
            KeyCode::PageDown | KeyCode::Right | KeyCode::Char(' ') => top = (top + room).min(last),
            KeyCode::Home | KeyCode::Char('g') => top = 0,
            KeyCode::End | KeyCode::Char('G') => top = last,
            KeyCode::Null => {}
            _ => {
                if let Some(e) = leave_key(&k) {
                    return e;
                }
            }
        }
    }
}

/// A question in its own screen (in the app: inside the frame). None when cancelled with Esc.
pub fn ask(title: &str, label: &str, initial: &str) -> Option<String> {
    let mut text = initial.to_string();
    loop {
        prepare_width();
        let cursor = if ui::color_enabled() { "\x1b[7m \x1b[0m" } else { "_" };
        let body = vec![String::new(), format!("  {}{text}{cursor}", c(label, BLUE))];
        screen(&c(title, BOLD), "", body, "", &[("Enter", "go"), ("Esc", "back")]);
        let k = next_key();
        match k.code {
            KeyCode::Enter => return Some(text.trim().to_string()),
            KeyCode::Esc => return None,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return None,
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(ch) => text.push(ch),
            _ => {}
        }
    }
}

/// Full product details. + / a adds one to the cart, - takes one out, o opens ah.nl, Esc goes back.
/// `p` may be a search result (fewer fields): then the full product is fetched first.
pub fn show_product(p: &Value) -> Exit {
    let id = api::id(p);
    let _crumb = Crumb::push(ui::truncate(api::title(p), 30));
    let _ = crate::cache::take_source();
    let full = if p.get("summary").is_some() || p.get("taxonomies").is_some() {
        p.clone() // already the full product
    } else {
        prepare_width();
        screen(&c("Product", BOLD), "", vec![String::new(), format!(" {}", c("Loading…", DIM))], "", &[]);
        api::product(id).unwrap_or_else(|| p.clone())
    };
    let orderable = api::orderable(&full);
    let mut msg = in_cart_note(id);
    let title = c(api::title(&full), BOLD);
    let right = match crate::cache::source_note(crate::cache::take_source()) {
        Some(n) => format!("{}  ·  {}", c(n.replace(" · Ctrl-R refreshes", ""), ui::YELLOW_DIM), c(format!("id {id}"), DIM)),
        None => c(format!("id {id}"), DIM),
    };
    let keys: &[(&str, &str)] = if orderable {
        &[("+", "add to cart"), ("-", "one less"), ("o", "open on ah.nl"), ("Esc", "back")]
    } else {
        &[("o", "open on ah.nl"), ("Esc", "back")]
    };
    let mut cart = PendingCart::default();
    let exit = loop {
        prepare_width();
        let mut body = vec![String::new()];
        body.extend(ui::product_panel(&full).lines().map(|l| format!(" {l}")));
        screen(&title, &right, body.clone(), &msg, keys);
        let Some(k) = next_key_within(cart.wait()) else {
            // a pause after + or -: send it
            screen(&title, &right, body.clone(), &c("Saving cart…", DIM), keys);
            if let Some((m, _)) = cart.flush() {
                msg = m;
            }
            continue;
        };
        if cart.any() && !is_cart_key(&k) && k.code != KeyCode::Null {
            screen(&title, &right, body.clone(), &c("Saving cart…", DIM), keys);
            if let Some((m, _)) = cart.flush() {
                msg = m;
            }
        }
        let mut status = |s: &str| screen(&title, &right, body.clone(), s, keys);
        match app::global_key(&k, &mut status) {
            Some(Global::Exit(Exit::Refresh)) | Some(Global::Done) => continue,
            Some(Global::Exit(e)) => break e,
            Some(Global::Msg(m)) => {
                msg = m;
                continue;
            }
            None => {}
        }
        match k.code {
            KeyCode::Null => {}
            KeyCode::Char('+' | 'a' | '=') if orderable => msg = cart.change(id, api::title(&full), 1),
            KeyCode::Char('-' | '_') if orderable => msg = cart.change(id, api::title(&full), -1),
            KeyCode::Char('o') => {
                let _ = open::that_detached(api::web_url(id));
            }
            _ => {
                if let Some(e) = leave_key(&k) {
                    break e;
                }
            }
        }
    };
    cart.flush(); // anything still waiting (normally sent already when the key that leaves was pressed)
    exit
}

/// The Bonuskaart barcode, as large as the screen allows, until Esc (or another view).
pub fn show_card(digits: &[u8], note: &str) -> Exit {
    let mut msg = String::new();
    loop {
        prepare_width();
        let (w, h) = size();
        let header = app::header_height();
        let inner = if header > 0 { w.saturating_sub(2) } else { w };
        // rows between the title and the status line
        let avail_h = if header > 0 { h.saturating_sub(header + 4) } else { h.saturating_sub(4) };
        let mut body = vec![];
        let bar_rows = avail_h.saturating_sub(6).clamp(3, 12);
        match crate::barcode::render(digits, inner.saturating_sub(2), bar_rows, ui::color_enabled()) {
            Some(code) => {
                let pad = " ".repeat(inner.saturating_sub(code.first().map(|r| ui::width(r)).unwrap_or(0)) / 2);
                let above = avail_h.saturating_sub(code.len() + 2) / 2;
                body.extend(std::iter::repeat_n(String::new(), above));
                body.extend(code.iter().map(|r| format!("{pad}{r}")));
                body.push(String::new());
                let tip = c("Hold the screen to the scanner · turn the brightness up if it won't read", DIM);
                body.push(format!("{}{tip}", " ".repeat(inner.saturating_sub(ui::width(&tip)) / 2)));
            }
            None => {
                body.push(String::new());
                body.push(format!(" {}", c("Make the terminal at least 65 columns wide to show the barcode.", RED)));
            }
        }
        if header == 0 {
            while body.len() + 4 < h {
                body.push(String::new());
            }
        }
        let title = c("Bonuskaart", BOLD);
        let right = c(note, DIM);
        screen(&title, &right, body.clone(), &msg, &[("Esc", "back")]);
        let k = next_key();
        let mut status = |s: &str| screen(&title, &right, body.clone(), s, &[]);
        match app::global_key(&k, &mut status) {
            Some(Global::Exit(Exit::Refresh)) | Some(Global::Done) => {}
            Some(Global::Exit(e)) => return e,
            Some(Global::Msg(m)) => msg = m,
            None if k.code == KeyCode::Null => {} // resized: draw again
            None => return leave_key(&k).unwrap_or(Exit::Back),
        }
    }
}

/// A status message cut to the screen width.
fn fit(msg: &str) -> String {
    let room = size().0.saturating_sub(3);
    if ui::width(msg) <= room { msg.to_string() } else { ui::truncate(&ui::strip(msg), room) }
}

/// "3 in your cart" for a product, or nothing.
fn in_cart_note(id: u64) -> String {
    let n = api::basket_for_display().ok().and_then(|b| {
        b["items"].as_array()?.iter().find(|i| i["id"].as_u64() == Some(id)).and_then(|i| i["quantity"].as_i64())
    });
    match n {
        Some(n) if n > 0 => c(format!("{n} in your cart"), GREEN),
        _ => String::new(),
    }
}

// ------------------------------------------------------------------------- batched cart changes

/// How long after the last + or - the changes go to AH.
const CART_DELAY: Duration = Duration::from_millis(600);

/// Cart changes from + and - that haven't been sent yet. Quick presses add up here, and once the keys stop
/// one request sets the final quantities (`basketItemsUpdate`; `basketItemsAdd` for products not in the cart
/// yet). Exact quantities, not "one more", so sending twice can't double anything.
#[derive(Default)]
pub struct PendingCart {
    /// Product id, quantity wanted, title.
    want: Vec<(u64, i64, String)>,
    due: Option<Instant>,
}

impl PendingCart {
    /// Something waits to be sent.
    pub fn any(&self) -> bool {
        !self.want.is_empty()
    }

    /// How long until the changes should be sent.
    pub fn wait(&self) -> Option<Duration> {
        self.due.map(|t| t.saturating_duration_since(Instant::now()))
    }

    pub fn is_due(&self) -> bool {
        self.due.is_some_and(|t| t <= Instant::now())
    }

    /// The quantity this product will have, if it has a change waiting.
    pub fn wanted(&self, id: u64) -> Option<i64> {
        self.want.iter().find(|w| w.0 == id).map(|w| w.1)
    }

    /// One more (`delta` 1) or one less (-1) of a product; returns the message to show. Asks AH only for
    /// the current quantity, and only when the cart wasn't seen in the last few seconds.
    pub fn change(&mut self, id: u64, title: &str, delta: i64) -> String {
        let base = match self.wanted(id) {
            Some(q) => q,
            None => match api::basket() {
                Ok(b) => quantity_in(&b, id),
                Err(e) => return c(format!("✗ {e}"), RED),
            },
        };
        if base == 0 && delta < 0 {
            return c(format!("{title} isn't in your cart."), DIM);
        }
        let q = (base + delta).max(0);
        match self.want.iter_mut().find(|w| w.0 == id) {
            Some(w) => w.1 = q,
            None => self.want.push((id, q, title.to_string())),
        }
        self.due = Some(Instant::now() + CART_DELAY);
        let what = if q == 0 { format!("Removing {title}") } else { format!("{q}× {title}") };
        format!("{} {what}  {}", c("…", DIM), c("saving", DIM))
    }

    /// Send what's waiting. None when nothing was; otherwise the message to show and the new cart.
    pub fn flush(&mut self) -> Option<(String, Option<Value>)> {
        self.due = None;
        if self.want.is_empty() {
            return None;
        }
        let want = std::mem::take(&mut self.want);
        let cart = match api::basket() {
            Ok(b) => b,
            Err(e) => return Some((c(format!("✗ Cart not updated: {e}"), RED), None)),
        };
        let (sets, adds): (Vec<_>, Vec<_>) = want.iter().partition(|w| quantity_in(&cart, w.0) > 0);
        let sets: Vec<(u64, i64)> = sets.iter().map(|w| (w.0, w.1)).collect();
        let adds: Vec<(u64, i64)> = adds.iter().filter(|w| w.1 > 0).map(|w| (w.0, w.1)).collect();
        let mut b = cart;
        for (items, add) in [(sets, false), (adds, true)] {
            if items.is_empty() {
                continue;
            }
            let sent = if add { api::basket_add(&items) } else { api::basket_set(&items) };
            match sent {
                Ok(nb) => b = nb,
                Err(e) => return Some((c(format!("✗ Cart not updated: {e}"), RED), None)),
            }
        }
        let total = ui::euro(b["summary"]["price"]["totalPrice"]["amount"].as_f64());
        let mut done = vec![];
        for (id, q, title) in &want {
            let got = quantity_in(&b, *id);
            if got != *q {
                let msg = format!("✗ {title}: {got} in your cart, not {q} (not available?)");
                return Some((c(msg, RED), Some(b)));
            }
            done.push(if *q == 0 { format!("Removed {title}") } else { format!("{q}× in cart: {title}") });
        }
        let msg = format!("{} {}  {}", c("✓", GREEN), done.join(", "), c(format!("(cart: {total})"), DIM));
        Some((msg, Some(b)))
    }
}

/// How many of a product a cart holds.
fn quantity_in(basket: &Value, id: u64) -> i64 {
    basket["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["id"].as_u64() == Some(id))
        .and_then(|i| i["quantity"].as_i64())
        .unwrap_or(0)
}

/// The keys that change the cart, which don't send pending changes first.
fn is_cart_key(k: &KeyEvent) -> bool {
    matches!(k.code, KeyCode::Char('+' | '=' | '-' | '_' | 'a'))
}

/// Keys that only move the selection or redraw: pending changes keep waiting for them.
fn is_move_key(k: &KeyEvent) -> bool {
    matches!(
        k.code,
        KeyCode::Up | KeyCode::Down | KeyCode::Null | KeyCode::Char('j' | 'k') | KeyCode::Left | KeyCode::Right | KeyCode::PageUp | KeyCode::PageDown
    )
}

/// Let the user choose a product from a list (for `cart add --pick`).
pub fn pick(title: &str, cands: Vec<Value>) -> Option<Value> {
    let Ok(_screen) = Screen::enter() else { return cands.into_iter().next() };
    match List::new(title, Pages::list(cands, list_rows()), Mode::Pick).run() {
        Exit::Picked(p) => Some(p),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_quantities_from_a_cart() {
        let b = serde_json::json!({"items": [{"id": 1608, "quantity": 3}, {"id": 420727, "quantity": 1}]});
        assert_eq!(quantity_in(&b, 1608), 3);
        assert_eq!(quantity_in(&b, 420727), 1);
        assert_eq!(quantity_in(&b, 1), 0, "not in the cart");
        assert_eq!(quantity_in(&serde_json::json!({}), 1608), 0, "empty cart");
    }

    #[test]
    fn nothing_waiting_sends_nothing() {
        let mut p = PendingCart::default();
        assert!(!p.any() && p.wait().is_none() && !p.is_due());
        assert!(p.flush().is_none(), "no request without changes");
    }

    #[test]
    fn cart_keys_batch_and_moves_wait() {
        let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
        assert!(is_cart_key(&key(KeyCode::Char('+'))) && is_cart_key(&key(KeyCode::Char('-'))));
        assert!(!is_cart_key(&key(KeyCode::Enter)));
        assert!(is_move_key(&key(KeyCode::Down)), "selecting another product keeps the batch open");
        assert!(!is_move_key(&key(KeyCode::Esc)), "leaving sends it");
    }

    #[test]
    fn framed_lines_fit_the_frame() {
        let long = "x".repeat(50);
        assert_eq!(ui::width(&boxed(&long, 20)), 22, "cut to the inside, plus two borders");
        assert_eq!(ui::width(&boxed("short", 20)), 22, "padded to the frame");
        let (_, hl) = cut(&ui::highlight(" row"), 20);
        assert_eq!(hl, ui::color_enabled(), "a highlighted row is recognised");
        let (core, _) = cut(&c("é".repeat(30), BOLD), 10);
        assert_eq!(ui::width(&core), 10);
    }

    #[test]
    fn slow_typing_searches_at_most_once_a_second() {
        let t0 = Instant::now();
        assert_eq!(search_at(t0, None), t0 + SEARCH_DELAY, "first search: just the typing pause");
        // a search went out at t0: the next one waits for both the typing pause and the gap
        let k = t0 + Duration::from_millis(600);
        assert_eq!(search_at(k, Some(t0)), k + SEARCH_DELAY, "the typing pause already ends after the gap");
        let k = t0 + Duration::from_millis(100);
        assert_eq!(search_at(k, Some(t0)), t0 + SEARCH_GAP, "too soon after the last search: wait for the gap");
        let k = t0 + Duration::from_secs(5);
        assert_eq!(search_at(k, Some(t0)), k + SEARCH_DELAY);
    }

    #[test]
    fn simulated_slow_typing_sends_few_searches() {
        // "hagelslag", one letter every 600 ms: slower than the typing pause, so without the gap every
        // letter would search. Count what the timer lets out.
        let t0 = Instant::now();
        let key = |i: u32| t0 + Duration::from_millis(600) * i;
        let mut last = None;
        let mut due: Option<Instant> = None;
        let mut sent = 0;
        for i in 0..9u32 {
            let typed = i as usize; // letters typed before this key
            if due.is_some_and(|d| d <= key(i)) && typed >= MIN_QUERY {
                sent += 1;
                last = due;
            }
            due = Some(search_at(key(i), last));
        }
        sent += 1; // the last search, once typing stops
        assert!(sent <= 5, "{sent} searches for 9 letters");
    }
}
