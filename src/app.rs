//! The full-screen app, in the spirit of k9s: a header with your account, cart and the bonus week, views
//! you switch between with one key (1–9), `:` for commands, `/` to search, `?` for help, Esc to go back.
//!
//! `ah` opens it at the home view; `ah search …`, `ah bonus`, `ah cart`, `ah product …` and `ah card` open
//! it at that view. Without a terminal those commands print plain text instead.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use crate::api::{self, SearchParams};
use crate::commands::{self, Pages};
use crate::tui::{self, Exit, List, Mode};
use crate::ui::{self, BLUE, BOLD, DIM, GREEN, RED, c};
use crate::{CmdResult, Sort, complete, fail};

// ------------------------------------------------------------------------- views

/// Where to start a search view.
#[derive(Clone)]
pub struct SearchStart {
    pub params: SearchParams,
    pub sort: Sort,
    /// Filters shown next to the search bar ("bonus · vegan").
    pub filters: String,
    pub page: u64,
}

/// Which offers to show.
#[derive(Clone, Default)]
pub struct OfferFilter {
    pub all: bool,
    /// Only your own: personal offers and the products you buy that are on offer.
    pub mine: bool,
    pub category: Option<String>,
    pub text: String,
}

#[derive(Clone)]
pub enum View {
    Home,
    Search(Option<SearchStart>),
    Offers(OfferFilter),
    Cart,
    Categories(String),
    /// The card's digits and a note, when already known.
    Card(Option<(Vec<u8>, String)>),
    Account,
    Product(u64),
    /// Products you bought before.
    Bought,
    /// Recipes matching a text (empty: ask for one).
    Recipes(String),
    Recipe(u64),
    /// Stores near a postal code (None: the remembered one, or ask; empty: ask).
    Stores(Option<String>),
    /// The store map, centred on a store, or at the first place a search finds ("utrecht", "3584AA").
    Map(Option<u64>, String),
}

impl View {
    fn name(&self) -> &'static str {
        match self {
            View::Home => "home",
            View::Search(_) => "search",
            View::Offers(_) => "offers",
            View::Cart => "cart",
            View::Categories(_) => "categories",
            View::Card(_) => "bonuskaart",
            View::Account => "account",
            View::Product(_) => "product",
            View::Bought => "bought",
            View::Recipes(_) => "recipes",
            View::Recipe(_) => "recipe",
            View::Stores(_) => "stores",
            View::Map(..) => "map",
        }
    }
}

/// The views on the number keys, with what they're for.
const MENU: [(char, &str, &str); 10] = [
    ('1', "Search", "Find products and add them to your cart"),
    ('2', "Offers", "This week's bonus offers; m for your own"),
    ('3', "Cart", "Your cart: change quantities, check out on ah.nl"),
    ('4', "Categories", "Browse products by category"),
    ('5', "Bonuskaart", "Your card as a barcode, to scan at the till"),
    ('6', "Account", "Log in or out"),
    ('7', "Bought", "Products you bought before, to buy again"),
    ('8', "Recipes", "Allerhande recipes, and their ingredients"),
    ('9', "Stores", "Stores near you, with opening hours"),
    // a letter, not a number: the number keys are all taken, and m works on the home screen only
    ('m', "Map", "Every store on a map; zoom with + -, / to find a place"),
];

fn menu_view(key: char) -> Option<View> {
    Some(match key {
        '0' => View::Home,
        '1' => View::Search(None),
        '2' => View::Offers(OfferFilter::default()),
        '3' => View::Cart,
        '4' => View::Categories(String::new()),
        '5' => View::Card(None),
        '6' => View::Account,
        '7' => View::Bought,
        '8' => View::Recipes(String::new()),
        '9' => View::Stores(None),
        'm' => View::Map(None, String::new()),
        _ => return None,
    })
}

// ------------------------------------------------------------------------- state

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Is the app running (as opposed to a lone full-screen view such as `cart add --pick`)?
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// The account's name, fetched once when the app starts (logged in only).
static ACCOUNT: Mutex<Option<String>> = Mutex::new(None);
/// The cart summary from when the app started, until a cart is seen.
static CART: Mutex<Option<Value>> = Mutex::new(None);

/// The header's account name and cart are being fetched.
static INFO_LOADING: AtomicBool = AtomicBool::new(false);

/// Whether the header is still waiting for the account name and cart (views redraw meanwhile).
pub fn info_loading() -> bool {
    INFO_LOADING.load(Ordering::Relaxed)
}

/// Fetch the account name and the cart for the header, in the background: the app is usable meanwhile.
fn refresh_info() {
    INFO_LOADING.store(true, Ordering::Relaxed);
    std::thread::spawn(|| {
        let name = if api::is_logged_in() {
            api::member().map(|m| {
                let n = api::member_name(&m);
                if n.is_empty() { m["id"].to_string() } else { n }
            })
        } else {
            None
        };
        *ACCOUNT.lock().unwrap_or_else(|e| e.into_inner()) = name;
        *CART.lock().unwrap_or_else(|e| e.into_inner()) = api::basket_summary(4.0).ok();
        INFO_LOADING.store(false, Ordering::Relaxed);
    });
}

// ------------------------------------------------------------------------- breadcrumbs

static CRUMBS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A breadcrumb for as long as this lives.
pub struct Crumb;

impl Crumb {
    pub fn push(name: impl Into<String>) -> Crumb {
        CRUMBS.lock().unwrap().push(name.into());
        Crumb
    }
}

impl Drop for Crumb {
    fn drop(&mut self) {
        CRUMBS.lock().unwrap().pop();
    }
}

/// At a top-level view (where q quits rather than goes back)?
pub fn at_root() -> bool {
    CRUMBS.lock().unwrap().len() <= 1
}

// ------------------------------------------------------------------------- layout

/// The rows a list will show once the app runs (for `ah search --page`, before it starts).
pub fn list_rows_at_start() -> u64 {
    let was = ACTIVE.swap(true, Ordering::Relaxed);
    let rows = tui::list_rows();
    ACTIVE.store(was, Ordering::Relaxed);
    rows
}

/// Lines the header takes (0 when the terminal is too small for it).
pub fn header_height() -> usize {
    let (w, h) = tui::size();
    if active() && w >= 84 && h >= 22 { 4 } else { 0 }
}

const LOGO: [&str; 4] = ["++.        ", " ++++++++++", "  ++:+:+:++", "   .+    .+"];

fn bonus_week() -> String {
    let start = crate::cache::week_start(api::now());
    format!("{} – {}", crate::cache::date(start), crate::cache::date(start + 6.0 * 86400.0))
}

/// The header: account, cart and bonus week on the left, the view keys, the logo on the right.
pub fn header(width: usize) -> Vec<String> {
    let cart = api::remembered_summary().or_else(|| CART.lock().unwrap().clone());
    let cart = match cart {
        Some(s) => format!("{} · {}", items(s["quantity"].as_i64().unwrap_or(0)), ui::euro(s["price"]["totalPrice"]["amount"].as_f64())),
        None => "–".into(),
    };
    let account = match &*ACCOUNT.lock().unwrap() {
        Some(n) => format!("{} {}", c("●", GREEN), c(n, BOLD)),
        None if api::is_logged_in() => format!("{} {}", c("●", GREEN), c("logged in", BOLD)),
        None => format!("{} {}", c("○", DIM), c("anonymous · 6 to log in", DIM)),
    };
    let info = [
        ("Account", account),
        ("Cart", c(cart, BOLD)),
        ("Bonus", bonus_week()),
        ("ah-cli", c(format!("{} · unofficial", env!("CARGO_PKG_VERSION")), DIM)),
    ];
    let key = |k: &str, what: &str| {
        let pad = " ".repeat(20usize.saturating_sub(k.chars().count() + 3 + what.chars().count()));
        format!("{} {}{pad}", c(format!("<{k}>"), BLUE), c(what, DIM))
    };
    let cols = [
        [key("1", "Search"), key("2", "Offers"), key("3", "Cart"), key("4", "Categories")],
        [key("5", "Bonuskaart"), key("6", "Account"), key("7", "Bought"), key("8", "Recipes")],
        [key("9", "Stores"), key("0", "Home"), key(":", "command"), key("?", "help")],
    ];
    (0..4)
        .map(|i| {
            let (label, value) = &info[i];
            let left = format!(" {} {value}", c(format!("{label:<8}"), "38;2;220;180;90"));
            let mut line = format!("{left}{}", " ".repeat(36usize.saturating_sub(ui::width(&left))));
            for col in &cols {
                line += &col[i];
                line += "  ";
            }
            let logo = c(LOGO[i], BLUE);
            let room = width.saturating_sub(ui::width(&line) + 2);
            if room >= ui::width(LOGO[i]) {
                line += &" ".repeat(room - ui::width(LOGO[i]));
                line += &logo;
            }
            line
        })
        .collect()
}

/// "1 item", "3 items".
fn items(n: i64) -> String {
    if n == 1 { "1 item".into() } else { format!("{n} items") }
}

/// Breadcrumbs as pills: <home> <offers> <Kerstkaas>.
pub fn crumbs() -> String {
    let crumbs = CRUMBS.lock().unwrap();
    let n = crumbs.len();
    crumbs
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let style = if i + 1 == n { "1;38;2;20;24;28;48;2;220;180;90" } else { "38;2;20;24;28;48;2;120;140;160" };
            if ui::color_enabled() { c(format!(" {} ", ui::truncate(name, 24)), style) } else { format!("<{name}>") }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------------------------- global keys

/// What a key that works in every view did.
pub enum Global {
    Exit(Exit),
    /// A message for the status line.
    Msg(String),
    /// Handled; just redraw.
    Done,
}

/// Number keys, `:`, `?` and Ctrl-C, in every view of the app. `status` redraws the view with a status line
/// (for the command prompt).
pub fn global_key(k: &KeyEvent, status: &mut dyn FnMut(&str)) -> Option<Global> {
    if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
        return Some(Global::Exit(Exit::Quit));
    }
    if !active() || k.modifiers.contains(KeyModifiers::CONTROL) || k.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    match k.code {
        KeyCode::Char(ch @ '0'..='9') => Some(Global::Exit(Exit::Go(menu_view(ch)?))),
        KeyCode::Char(':') => Some(command(status)),
        KeyCode::Char('?') => {
            help();
            Some(Global::Done)
        }
        _ => None,
    }
}

// ------------------------------------------------------------------------- commands

/// Words the command line knows, for Tab.
const COMMANDS: [&str; 20] = [
    "search", "offers", "mine", "bonus", "cart", "categories", "card", "account", "login", "logout", "product", "add",
    "bought", "recipes", "stores", "map", "home", "help", "refresh", "quit",
];

/// The commands the first word of a command line can still become.
fn command_matches(text: &str) -> Vec<&'static str> {
    if text.contains(' ') {
        return vec![];
    }
    COMMANDS.iter().copied().filter(|c| c.starts_with(text)).collect()
}

/// Complete the first word of a command line: the whole command when only one fits, else as far as all
/// that fit agree.
fn complete_command(text: &str) -> String {
    match command_matches(text).as_slice() {
        [] => text.to_string(),
        [one] => format!("{one} "),
        many => {
            let first = many[0];
            let common = (text.len()..=first.len())
                .rev()
                .find(|&n| many.iter().all(|m| m.get(..n) == first.get(..n)))
                .unwrap_or(text.len());
            first[..common].to_string()
        }
    }
}

/// What a command line asks for.
fn parse_command(line: &str) -> Result<Global, String> {
    let line = line.trim().trim_start_matches(':');
    let (word, rest) = line.split_once(' ').map(|(w, r)| (w, r.trim())).unwrap_or((line, ""));
    let go = |v: View| Ok(Global::Exit(Exit::Go(v)));
    match word {
        "" => Ok(Global::Done),
        "s" | "search" | "/" => go(View::Search((!rest.is_empty()).then(|| SearchStart {
            params: SearchParams { query: rest.to_string(), ..Default::default() },
            sort: Sort::Relevance,
            filters: String::new(),
            page: 0,
        }))),
        "b" | "bonus" | "offers" => go(View::Offers(OfferFilter { text: rest.to_string(), ..Default::default() })),
        "mine" => go(View::Offers(OfferFilter { mine: true, ..Default::default() })),
        "bought" | "history" | "eerder" => go(View::Bought),
        "r" | "recipe" | "recipes" => match rest.parse::<u64>() {
            Ok(id) => go(View::Recipe(id)),
            Err(_) => go(View::Recipes(rest.to_string())),
        },
        "map" | "kaart" => go(View::Map(None, rest.to_string())),
        "store" | "stores" if rest.is_empty() => go(View::Stores(None)),
        "store" | "stores" if api::valid_postal_code(rest) => go(View::Stores(Some(rest.to_string()))),
        "store" | "stores" => Err(format!("“{rest}” isn't a Dutch postal code (like 3584AA).")),
        "c" | "cart" => go(View::Cart),
        "cat" | "categories" => go(View::Categories(rest.to_string())),
        "card" | "bonuskaart" => go(View::Card(None)),
        "account" | "login" | "logout" | "whoami" => go(View::Account),
        "p" | "product" => match rest.parse::<u64>() {
            Ok(id) => go(View::Product(id)),
            Err(_) => Err("Give a product id: product 1607".into()),
        },
        "a" | "add" if !rest.is_empty() => Ok(Global::Msg(add(rest))),
        "a" | "add" => Err("What to add? add 2x melk, kaas".into()),
        "home" | "h" => go(View::Home),
        "help" | "?" => {
            help();
            Ok(Global::Done)
        }
        "q" | "quit" | "exit" | "q!" => Ok(Global::Exit(Exit::Quit)),
        other => Err(format!("Unknown command “{other}”. Try search, offers, mine, cart, recipes, stores, add … or help.")),
    }
}

/// What `:add …` asks to add, if the line is one.
fn add_request(line: &str) -> Option<String> {
    let line = line.trim().trim_start_matches(':');
    let (word, rest) = line.split_once(' ')?;
    (matches!(word, "a" | "add") && !rest.trim().is_empty()).then(|| rest.trim().to_string())
}

/// `:add 2x melk, kaas`: the best match for each, added to the cart.
fn add(text: &str) -> String {
    let mut done = vec![];
    for chunk in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (qty, what) = commands::split_quantity(chunk, 1);
        match commands::best_match(&what, false, &[]) {
            Ok(Some((p, _))) => match api::basket_add(&[(api::id(&p), qty)]) {
                Ok(_) => done.push(format!("{qty}× {}", api::title(&p))),
                Err(e) => return c(format!("✗ {e}"), RED),
            },
            Ok(None) => return c(format!("✗ Nothing orderable found for “{what}”"), RED),
            Err(e) => return c(format!("✗ {e}"), RED),
        }
    }
    format!("{} Added {}", c("✓", GREEN), done.join(", "))
}

/// The `:` prompt in the status line, with Tab completion of the command word.
fn command(status: &mut dyn FnMut(&str)) -> Global {
    let mut text = String::new();
    loop {
        let cursor = if ui::color_enabled() { "\x1b[7m \x1b[0m" } else { "_" };
        let options = match command_matches(&text).as_slice() {
            [] | [_] if !text.is_empty() => String::new(),
            many => c(format!("   {}", many.join("  ")), DIM),
        };
        status(&format!("{}{text}{cursor}{options}", c(":", BLUE)));
        let k = tui::next_key();
        match k.code {
            KeyCode::Enter => break,
            KeyCode::Esc => return Global::Done,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Global::Done,
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
            KeyCode::Tab => text = complete_command(&text),
            KeyCode::Backspace => {
                if text.pop().is_none() {
                    return Global::Done;
                }
            }
            KeyCode::Char(ch) => text.push(ch),
            _ => {}
        }
    }
    if text.trim() == "refresh" {
        return Global::Exit(Exit::Refresh);
    }
    if let Some(what) = add_request(&text) {
        return Global::Msg(tui::wait("Adding to the cart…", status, move || add(&what)));
    }
    match parse_command(&text) {
        Ok(Global::Msg(m)) => Global::Msg(m),
        Ok(g) => g,
        Err(e) => Global::Msg(c(format!("✗ {e}"), RED)),
    }
}

// ------------------------------------------------------------------------- help

fn help() {
    let section = |title: &str, keys: &[(&str, &str)]| {
        let mut l = vec![c(title, BOLD)];
        l.extend(keys.iter().map(|(k, what)| format!("  {}  {what}", c(format!("{k:<12}"), BLUE))));
        l.push(String::new());
        l
    };
    let mut left = section(
        "Views",
        &[
            ("1", "Search"),
            ("2", "Offers (m: your own)"),
            ("3", "Cart"),
            ("4", "Categories"),
            ("5", "Bonuskaart"),
            ("6", "Account"),
            ("7", "Bought before"),
            ("8", "Recipes"),
            ("9", "Stores"),
            ("m", "Store map (on Home; :map anywhere)"),
            ("0", "Home"),
        ],
    );
    left.extend(section(
        "Everywhere",
        &[
            ("↑↓  j k", "select"),
            ("←→  PgUp/Dn", "page"),
            ("Enter", "open"),
            ("Esc", "back"),
            ("q", "back; quits at the top"),
            ("Ctrl-R  F5", "refresh, past the cache"),
            ("Ctrl-C", "quit"),
        ],
    ));
    let mut right = section(
        "Products and cart",
        &[("+  a", "add one to the cart"), ("-", "take one out"), ("d", "remove (cart)"), ("o", "open on ah.nl"), ("/  Tab", "search bar")],
    );
    right.extend(section(
        "Commands  (:, Tab completes)",
        &[
            (":search …", "search products"),
            (":add …", "add the best match: add 2x melk, kaas"),
            (":product ID", "a product"),
            (":offers …", "offers, optionally filtered"),
            (":mine", "your own offers"),
            (":recipes …", "recipes; :recipe ID for one"),
            (":stores PC", "stores near a postal code"),
            (":map", "every store on a map (m in Stores)"),
            (":cart :card", "cart, Bonuskaart"),
            (":q", "quit"),
        ],
    ));
    right.push(c("From your shell: ah search \"bananen brood\", ah cart, …", DIM));
    let _crumb = Crumb::push("help");
    loop {
        let (w, _) = tui::size();
        let lines: Vec<String> = if w >= 100 {
            let col: usize = 46;
            (0..left.len().max(right.len()))
                .map(|i| {
                    let l = left.get(i).cloned().unwrap_or_default();
                    let pad = " ".repeat(col.saturating_sub(ui::width(&l)));
                    format!(" {l}{pad}{}", right.get(i).cloned().unwrap_or_default())
                })
                .collect()
        } else {
            left.iter().chain(&right).map(|l| format!(" {l}")).collect()
        };
        tui::screen(&c("Help", BOLD), "", lines, "", &[("any key", "back")]);
        if tui::next_key().code != KeyCode::Null {
            return;
        }
    }
}

// ------------------------------------------------------------------------- running

/// Run the app, starting at `start`, until the user quits.
pub fn run(start: View) -> CmdResult {
    let screen = tui::Screen::enter().map_err(|e| fail(&format!("Can't use the terminal: {e}")))?;
    ACTIVE.store(true, Ordering::Relaxed);
    if matches!(start, View::Home) && !crate::splash::play_fullscreen() {
        ACTIVE.store(false, Ordering::Relaxed);
        return Ok(()); // Ctrl-C or q during the welcome
    }
    refresh_info();
    let mut view = start;
    loop {
        let exit = {
            let _crumb = Crumb::push(view.name());
            open(&view)
        };
        match exit {
            Exit::Quit => break,
            Exit::Go(v) => view = v,
            Exit::Refresh => {}
            Exit::Back | Exit::Picked(_) => {
                if matches!(view, View::Home) {
                    break;
                }
                view = View::Home;
            }
        }
    }
    ACTIVE.store(false, Ordering::Relaxed);
    drop(screen);
    Ok(())
}

fn open(view: &View) -> Exit {
    match view {
        View::Home => home(),
        View::Search(start) => {
            let rows = tui::list_rows();
            let start = start.clone().unwrap_or(SearchStart {
                params: SearchParams::default(),
                sort: Sort::Relevance,
                filters: String::new(),
                page: 0,
            });
            let pages = Pages::search(start.params.clone(), start.sort, rows);
            List::new(start.filters, pages, Mode::Products { search: Some((start.params, start.sort)) })
                .starting_at(start.page)
                .run()
        }
        View::Offers(filter) => match tui::loading("Offers", "Loading offers…", {
            let filter = filter.clone();
            move || commands::load_offers(&filter)
        }) {
            None => Exit::Back,
            Some(Ok(segs)) => {
                let title = match (filter.mine, filter.text.is_empty()) {
                    (true, _) => "Your offers this week".to_string(),
                    (false, true) => "Offers this week".to_string(),
                    (false, false) => format!("Offers: “{}”", filter.text),
                };
                List::new(title, Pages::list(segs, tui::list_rows()), Mode::Offers { mine: filter.mine }).run()
            }
            Some(Err(e)) => tui::message(if filter.mine { "Your offers" } else { "Offers" }, &c(format!("✗ {e}"), RED)),
        },
        View::Bought => {
            if !api::is_logged_in() {
                return tui::message("Bought before", &format!("Your purchase history needs a login. Press {} to log in.", c("6", BOLD)));
            }
            let params = SearchParams { previously_bought: true, ..Default::default() };
            let pages = Pages::search(params, Sort::Relevance, tui::list_rows());
            List::new("Bought before", pages, Mode::Products { search: None }).run()
        }
        View::Recipes(text) => {
            let text = if text.trim().is_empty() {
                match tui::ask("Recipes", "What do you want to cook? ", "") {
                    Some(t) if !t.is_empty() => t,
                    _ => return Exit::Back,
                }
            } else {
                text.clone()
            };
            let find = text.clone();
            match tui::loading("Recipes", "Finding recipes…", move || api::recipe_search(&find, 0, commands::RECIPE_BATCH)) {
                None => Exit::Back,
                Some(Ok((items, total))) => {
                    let more = if total > items.len() as u64 { format!("  (the first {} of {total})", items.len()) } else { String::new() };
                    List::new(format!("Recipes: “{text}”{more}"), Pages::list(items, tui::list_rows()), Mode::Recipes).run()
                }
                Some(Err(e)) => tui::message("Recipes", &c(format!("✗ {e}"), RED)),
            }
        }
        View::Recipe(id) => match tui::loading("Recipe", "Loading recipe…", { let id = *id; move || api::recipe(id) }) {
            None => Exit::Back,
            Some(Ok(r)) => tui::show_recipe(&r),
            Some(Err(e)) => tui::message("Recipe", &c(format!("✗ {e}"), RED)),
        },
        View::Map(focus, place) => crate::map::run(*focus, place),
        View::Stores(pc) => {
            let pc = match pc.clone().filter(|p| !p.is_empty()).or_else(|| pc.is_none().then(api::saved_postal_code).flatten()) {
                Some(pc) => pc,
                None => match tui::ask("Stores", "Your postal code (e.g. 3584AA): ", "") {
                    Some(pc) if api::valid_postal_code(&pc) => pc,
                    Some(pc) if !pc.is_empty() => return tui::message("Stores", &c(format!("“{pc}” isn't a Dutch postal code."), RED)),
                    _ => return Exit::Back,
                },
            };
            api::save_postal_code(&pc);
            tui::stores_view(&pc)
        }
        View::Cart => match tui::loading("Cart", "Loading cart…", api::basket) {
            None => Exit::Back,
            Some(Ok(b)) => {
                let title = if api::is_logged_in() { "Your cart" } else { "Cart (anonymous: press 6 to log in)" };
                let items = b["items"].as_array().cloned().unwrap_or_default();
                List::new(title, Pages::list(items, tui::cart_rows()), Mode::Cart { basket: b }).run()
            }
            Some(Err(e)) => tui::message("Cart", &c(format!("✗ {e}"), RED)),
        },
        View::Categories(q) => {
            let find = q.clone();
            let Some(cats) = tui::loading("Categories", "Loading categories…", move || {
                if find.is_empty() { complete::cached_categories() } else { api::categories(&find).unwrap_or_default() }
            }) else {
                return Exit::Back;
            };
            let mut items: Vec<Value> = cats.iter().map(|c| json!({"id": c.id, "name": c.name, "count": c.count})).collect();
            items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            let title = if q.is_empty() { "Categories".to_string() } else { format!("Categories for “{q}”") };
            List::new(title, Pages::list(items, tui::list_rows()), Mode::Categories).run()
        }
        View::Card(known) => {
            let card = match known {
                Some(k) => Ok(k.clone()),
                None => match tui::loading("Bonuskaart", "Loading your card…", || commands::card_number(None)) {
                    Some(card) => card.map(|(digits, note)| (digits, note.to_string())),
                    None => return Exit::Back,
                },
            };
            match card {
                Ok((digits, note)) => tui::show_card(&digits, &note),
                Err(_) if !api::is_logged_in() && api::saved_card().is_none() => tui::message(
                    "Bonuskaart",
                    &format!(
                        "No card number yet. Press {} to log in, or give it once from your shell: {}",
                        c("6", BOLD),
                        c("ah card --number <13 digits>", BOLD)
                    ),
                ),
                Err(e) => tui::message("Bonuskaart", &c(e, RED)),
            }
        }
        View::Account => account(),
        View::Product(id) => match tui::loading("Product", "Loading…", { let id = *id; move || api::product(id) }) {
            None => Exit::Back,
            Some(Some(p)) => tui::show_product(&p),
            Some(None) => tui::message("Product", &c(format!("✗ No product with id {id}"), RED)),
        },
    }
}

/// The home view: the views as a menu.
fn home() -> Exit {
    let mut sel = 0usize;
    let mut msg = crate::update::notice().unwrap_or_default();
    loop {
        let cart = api::remembered_summary().or_else(|| CART.lock().unwrap().clone());
        let mut body = vec![String::new()];
        for (i, (key, name, what)) in MENU.iter().enumerate() {
            let what = match (*key, &cart) {
                ('3', Some(s)) => format!(
                    "{what} · {}, {}",
                    items(s["quantity"].as_i64().unwrap_or(0)),
                    ui::euro(s["price"]["totalPrice"]["amount"].as_f64())
                ),
                ('6', _) if api::is_logged_in() => "Logged in · log out".into(),
                _ => what.to_string(),
            };
            let line = format!("  {}  {}  {}", c(key.to_string(), BLUE), c(format!("{name:<12}"), BOLD), c(what, DIM));
            body.push(if i == sel { ui::highlight(&line) } else { line });
        }
        body.push(String::new());
        body.push(format!("  {}", c("Type : for a command, / to search, ? for all keys.", DIM)));
        tui::screen(
            &c("Home", BOLD),
            "",
            body.clone(),
            &msg,
            &[("↑↓", "select"), ("Enter", "open"), ("1–9 m", "jump"), (":", "command"), ("?", "help"), ("q", "quit")],
        );
        // the cart in the menu fills in when the header's fetch is done
        let Some(k) = tui::next_key_within(info_loading().then_some(crate::job::TICK)) else { continue };
        msg.clear();
        let mut status = |s: &str| tui::screen(&c("Home", BOLD), "", body.clone(), s, &[]);
        if let Some(g) = global_key(&k, &mut status) {
            match g {
                Global::Exit(e) => return e,
                Global::Msg(m) => msg = m,
                Global::Done => {}
            }
            continue;
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => sel = (sel + 1).min(MENU.len() - 1),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                return Exit::Go(menu_view(MENU[sel].0).unwrap_or(View::Home));
            }
            KeyCode::Char('/') => return Exit::Go(View::Search(None)),
            KeyCode::Char('m') => return Exit::Go(View::Map(None, String::new())),
            KeyCode::Esc | KeyCode::Char('q') => return Exit::Quit,
            _ => {}
        }
    }
}

/// Account: who's logged in; l logs in (in the browser), o logs out.
fn account() -> Exit {
    let mut msg = String::new();
    loop {
        let logged_in = api::is_logged_in();
        let who = ACCOUNT.lock().unwrap().clone();
        let mut body = vec![String::new()];
        if logged_in {
            body.push(format!("  {} Logged in{}", c("●", GREEN), who.map(|n| format!(" as {}", c(n, BOLD))).unwrap_or_default()));
            body.push(String::new());
            body.push(format!("  {}", c("Your own cart and your Bonuskaart are available.", DIM)));
        } else {
            body.push(format!("  {} Not logged in: an anonymous session with a temporary cart.", c("○", DIM)));
            body.push(String::new());
            body.push(format!("  {}", c("Log in to use your own cart and Bonuskaart. You log in on AH's own website;", DIM)));
            body.push(format!("  {}", c("ah never sees your password.", DIM)));
        }
        let keys: &[(&str, &str)] = if logged_in { &[("o", "log out"), ("Esc", "back")] } else { &[("l", "log in"), ("Esc", "back")] };
        tui::screen(&c("Account", BOLD), "", body.clone(), &msg, keys);
        let Some(k) = tui::next_key_within(info_loading().then_some(crate::job::TICK)) else { continue };
        msg.clear();
        let mut status = |s: &str| tui::screen(&c("Account", BOLD), "", body.clone(), s, &[]);
        if let Some(g) = global_key(&k, &mut status) {
            match g {
                Global::Exit(e) => return e,
                Global::Msg(m) => msg = m,
                Global::Done => {}
            }
            continue;
        }
        match k.code {
            KeyCode::Char('l') if !logged_in => {
                let ok = tui::suspended(|| crate::login::login(None, false, false).is_ok());
                refresh_info();
                msg = if ok { format!("{} Logged in", c("✓", GREEN)) } else { c("Login cancelled", DIM) };
            }
            KeyCode::Char('o') if logged_in => {
                api::logout();
                refresh_info();
                msg = format!("{} Logged out", c("✓", GREEN));
            }
            KeyCode::Esc => return Exit::Back,
            KeyCode::Char('q') => return Exit::Quit,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn go(line: &str) -> Option<&'static str> {
        match parse_command(line) {
            Ok(Global::Exit(Exit::Go(v))) => Some(v.name()),
            _ => None,
        }
    }

    #[test]
    fn commands_open_views() {
        assert_eq!(go("search bananen brood"), Some("search"));
        assert_eq!(go(":s kaas"), Some("search"));
        assert_eq!(go("offers"), Some("offers"));
        assert_eq!(go("bonus koffie"), Some("offers"));
        assert_eq!(go("cart"), Some("cart"));
        assert_eq!(go("cat brood"), Some("categories"));
        assert_eq!(go("card"), Some("bonuskaart"));
        assert_eq!(go("login"), Some("account"));
        assert_eq!(go("product 1607"), Some("product"));
        assert_eq!(go("home"), Some("home"));
        assert_eq!(go("mine"), Some("offers"));
        assert_eq!(go("bought"), Some("bought"));
        assert_eq!(go("recipes lasagne"), Some("recipes"));
        assert_eq!(go("recipe 1202418"), Some("recipe"));
        assert_eq!(go("stores 3584 AA"), Some("stores"));
        assert_eq!(go("stores"), Some("stores"));
        assert_eq!(go("map"), Some("map"));
        assert!(parse_command("stores utrecht").is_err(), "not a postal code");
        assert!(matches!(parse_command("q"), Ok(Global::Exit(Exit::Quit))));
        assert!(parse_command("product abc").is_err());
        assert!(parse_command("add").is_err());
        assert!(parse_command("frobnicate").is_err());
        assert!(matches!(parse_command(""), Ok(Global::Done)));
    }

    #[test]
    fn search_command_keeps_the_whole_query() {
        match parse_command("search Bananen brood") {
            Ok(Global::Exit(Exit::Go(View::Search(Some(s))))) => assert_eq!(s.params.query, "Bananen brood"),
            _ => panic!("expected a search"),
        }
        assert!(matches!(parse_command("search"), Ok(Global::Exit(Exit::Go(View::Search(None))))));
    }

    #[test]
    fn tab_completes_the_command_word() {
        assert_eq!(complete_command("sea"), "search ");
        assert_eq!(complete_command("ca"), "ca", "cart, card and categories: ambiguous");
        assert_eq!(complete_command("car"), "car", "cart and card");
        assert_eq!(complete_command("lo"), "log", "login and logout agree on log");
        assert_eq!(command_matches("ca"), vec!["cart", "categories", "card"]);
        assert_eq!(complete_command("cart"), "cart ");
        assert_eq!(complete_command("search ka"), "search ka", "only the first word");
    }

    #[test]
    fn number_keys_map_to_views() {
        assert_eq!(menu_view('1').map(|v| v.name()), Some("search"));
        assert_eq!(menu_view('3').map(|v| v.name()), Some("cart"));
        assert_eq!(menu_view('0').map(|v| v.name()), Some("home"));
        assert_eq!(menu_view('9').map(|v| v.name()), Some("stores"));
        assert_eq!(menu_view('m').map(|v| v.name()), Some("map"));
        assert!(MENU.iter().all(|(k, ..)| menu_view(*k).is_some()), "every menu entry opens a view");
        assert!(menu_view('x').is_none());
        assert!(MENU.iter().all(|(k, _, _)| menu_view(*k).is_some()));
    }

    #[test]
    fn crumbs_follow_the_views() {
        let before = CRUMBS.lock().unwrap().len();
        {
            let _a = Crumb::push("offers");
            let _b = Crumb::push("Kerstkaas");
            assert_eq!(CRUMBS.lock().unwrap().len(), before + 2);
        }
        assert_eq!(CRUMBS.lock().unwrap().len(), before);
    }
}
