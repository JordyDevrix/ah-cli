//! Command implementations.

use std::sync::OnceLock;
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};
use regex::Regex;
use serde_json::{Value, json};

use crate::api::{self, SearchParams};
use crate::app::{self, OfferFilter, SearchStart, View};
use crate::shell::{interactive, prompt};
use crate::ui::{self, BLUE, BOLD, DIM, GREEN, c};
use crate::{BonusArgs, CmdResult, Exit, SearchArgs, Sort, barcode, complete, fail, tui};

const SORT_LIMIT: u64 = 1000; // client-side sorting over at most this many results
const SORT_CHUNK: u64 = 200; // the price subgraph fails on very large pages
const SORT_PARALLEL: usize = 2; // requests in flight at once while fetching results to sort

pub fn spinner(msg: &str) -> ProgressBar {
    if crate::tui::active() {
        return ProgressBar::hidden();
    }
    let pb = ProgressBar::new_spinner();
    pb.set_style(
        ProgressStyle::with_template("{spinner:.blue.bold} {msg:.dim}")
            .unwrap()
            .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]),
    );
    pb.set_message(msg.to_string());
    pb.enable_steady_tick(Duration::from_millis(80));
    pb
}

pub fn with_spinner<T>(msg: &str, f: impl FnOnce() -> T) -> T {
    let pb = spinner(msg);
    let r = f();
    pb.finish_and_clear();
    r
}

// ------------------------------------------------------------------------- paging

#[derive(Clone)]
pub enum Source {
    Search { params: SearchParams, sort: Sort, all: Option<Vec<Value>> },
    List(Vec<Value>),
}

#[derive(Clone)]
pub struct Pages {
    pub src: Source,
    pub size: u64,
    pub total: u64,
    pub pages: u64,
}

fn sort_key(sort: Sort, p: &Value) -> (f64, String) {
    let big = 1e9;
    match sort {
        Sort::Price => (api::price_now(p).unwrap_or(big), String::new()),
        Sort::PriceDesc => (-api::price_now(p).unwrap_or(0.0), String::new()),
        Sort::UnitPrice => (api::unit_price(p).unwrap_or(big), String::new()),
        Sort::Name | Sort::Relevance => (0.0, api::title(p).to_lowercase()),
    }
}

impl Pages {
    pub fn search(params: SearchParams, sort: Sort, size: u64) -> Self {
        Pages { src: Source::Search { params, sort, all: None }, size, total: 0, pages: 1 }
    }

    pub fn list(items: Vec<Value>, size: u64) -> Self {
        let total = items.len() as u64;
        Pages { src: Source::List(items), size, total, pages: total.div_ceil(size).max(1) }
    }

    /// Drop results kept for sorting, so the next page is fetched again (refresh).
    pub fn forget(&mut self) {
        if let Source::Search { all, .. } = &mut self.src {
            *all = None;
        }
    }

    /// Whether `page` can be given without asking AH (a list, or sorted results fetched already).
    pub fn at_hand(&self) -> bool {
        match &self.src {
            Source::List(_) => true,
            Source::Search { sort, all, .. } => *sort != Sort::Relevance && all.is_some(),
        }
    }

    pub fn page(&mut self, n: u64) -> api::Result<Vec<Value>> {
        let size = self.size;
        let slice = |v: &Vec<Value>| v.iter().skip((n * size) as usize).take(size as usize).cloned().collect();
        match &mut self.src {
            Source::List(items) => Ok(slice(items)),
            Source::Search { params, sort, .. } if *sort == Sort::Relevance => {
                let r = api::search(params, n, size)?;
                self.total = r.total;
                self.pages = r.total.div_ceil(size).max(1);
                Ok(r.products)
            }
            Source::Search { params, sort, all } => {
                if all.is_none() {
                    let pb = spinner("Fetching results to sort…");
                    let first = api::search(params, 0, SORT_CHUNK);
                    let first = match first {
                        Ok(f) => f,
                        Err(e) => {
                            pb.finish_and_clear();
                            return Err(e);
                        }
                    };
                    let pages = first.total_pages.min(SORT_LIMIT / SORT_CHUNK);
                    let params: &SearchParams = params;
                    // the other chunks, at most SORT_PARALLEL requests at a time
                    let chunks: Vec<u64> = (1..pages).collect();
                    let mut rest: Vec<api::Result<api::SearchPage>> = vec![];
                    for batch in chunks.chunks(SORT_PARALLEL) {
                        rest.extend(std::thread::scope(|s| {
                            let handles: Vec<_> =
                                batch.iter().map(|&p| s.spawn(move || api::search(params, p, SORT_CHUNK))).collect();
                            handles.into_iter().map(|h| h.join().expect("search thread panicked")).collect::<Vec<_>>()
                        }));
                    }
                    pb.finish_and_clear();
                    let mut prods = first.products;
                    for r in rest {
                        prods.extend(r?.products);
                    }
                    let key = *sort;
                    prods.sort_by(|a, b| {
                        let (ka, kb) = (sort_key(key, a), sort_key(key, b));
                        ka.0.total_cmp(&kb.0).then_with(|| ka.1.cmp(&kb.1))
                    });
                    *all = Some(prods);
                }
                let v = all.as_ref().unwrap();
                self.total = v.len() as u64;
                self.pages = self.total.div_ceil(size).max(1);
                Ok(slice(v))
            }
        }
    }
}

/// Print one page of products, for pipes and scripts (interactive terminals get the full-screen list).
fn print_page(pages: &mut Pages, title: &str, page: u64) -> CmdResult {
    let _ = crate::cache::take_source();
    let items = pages.page(page)?;
    let mut caption = format!("page {}/{} · {} results", page + 1, pages.pages, pages.total);
    if let Some(note) = crate::cache::source_note(crate::cache::take_source()) {
        caption += &format!(" · {}", note.replace(" · Ctrl-R refreshes", " · --fresh refreshes"));
    }
    if items.is_empty() {
        print!("{}", ui::panel(&[c("No products found.", DIM)], Some(title)));
    } else {
        print!("{}", ui::product_table(&items, (page * pages.size) as usize + 1, Some(title), Some(&caption)));
    }
    Ok(())
}

// ------------------------------------------------------------------------- bonus card

pub fn card(number: Option<String>, forget: bool) -> CmdResult {
    if forget {
        api::forget_card();
        ui::success("Forgot the card number.");
        return Ok(());
    }
    let (digits, note) = card_number(number).map_err(|e| fail(&e))?;
    if !interactive() {
        println!("{}", digits.iter().map(|d| char::from(b'0' + d)).collect::<String>());
        return Ok(());
    }
    app::run(View::Card(Some((digits, note.to_string()))))
}

/// The card's digits: given (and then saved), from AH when logged in, or the copy saved on this machine.
/// Also a note for the screen when the number may be out of date.
pub fn card_number(number: Option<String>) -> Result<(Vec<u8>, &'static str), String> {
    let (number, note) = match number {
        Some(n) => {
            let digits = barcode::parse_ean13(&n).map_err(|e| format!("That's not a card number: {e}"))?;
            let n: String = digits.iter().map(|d| char::from(b'0' + d)).collect();
            api::save_card(&n);
            (n, "")
        }
        None => {
            let online = if api::is_logged_in() { with_spinner("Loading your card…", api::bonus_card) } else { Ok(None) };
            match (online, api::saved_card()) {
                (Ok(Some(n)), _) => {
                    api::save_card(&n);
                    (n, "")
                }
                (Err(_), Some(n)) => (n, "offline: the number saved on this machine"),
                (Ok(None), Some(n)) => (n, ""),
                (Err(e), None) => return Err(format!("Couldn't load your card: {e}")),
                (Ok(None), None) => {
                    return Err(format!(
                        "No card number yet. Log in ({}) or give it once: {}",
                        c("ah login", BOLD),
                        c("ah card --number <13 digits>", BOLD)
                    ));
                }
            }
        }
    };
    let digits =
        barcode::parse_ean13(&number).map_err(|e| format!("The saved card number is invalid: {e} Run `ah card --forget`."))?;
    Ok((digits, note))
}

// ------------------------------------------------------------------------- search / product

pub fn search(a: SearchArgs) -> CmdResult {
    let q = a.query.join(" ");
    if q.is_empty() && a.category.is_none() && !a.bonus && (a.json || !interactive()) {
        return Err(fail("Give a search term, a --category or --bonus."));
    }
    let props = a.diet.properties();
    let params = SearchParams { query: q.clone(), bonus: a.bonus, category: a.category, properties: props, ..Default::default() };
    let mut pages = Pages::search(params.clone(), a.sort, a.size);
    if a.json {
        let items = pages.page(a.page - 1)?;
        let out = json!({"total": pages.total, "pages": pages.pages, "page": a.page, "products": items});
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }
    let mut label = vec![if q.is_empty() { "all products".to_string() } else { format!("“{q}”") }];
    if a.bonus {
        label.push("bonus".into());
    }
    if let Some(cat) = a.category {
        label.push(format!("category {cat}"));
    }
    for (on, name) in [(a.diet.organic, "organic"), (a.diet.vegetarian, "vegetarian"), (a.diet.vegan, "vegan")] {
        if on {
            label.push(name.into());
        }
    }
    if a.sort != Sort::Relevance {
        label.push(format!("sorted by {}", clap::ValueEnum::to_possible_value(&a.sort).unwrap().get_name()));
    }
    let title = format!("Search: {}", label.join(" · "));
    if !interactive() {
        return print_page(&mut pages, &title, a.page - 1);
    }
    let filters = label[1..].join(" · "); // the query itself is in the search bar
    // the page in rows of the app's list (which fits fewer or more rows than --size)
    let page = (a.page - 1) * a.size / app::list_rows_at_start();
    app::run(View::Search(Some(SearchStart { params, sort: a.sort, filters, page })))
}

pub fn product(id: u64, open_web: bool, as_json: bool) -> CmdResult {
    let Some(p) = with_spinner("Loading…", || api::product(id)) else {
        return Err(fail(&format!("No product with id {id}")));
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&p).unwrap());
        return Ok(());
    }
    if open_web {
        let _ = open::that(api::web_url(id));
    }
    if !interactive() {
        print!("{}", ui::product_panel(&p));
        return Ok(());
    }
    app::run(View::Product(id))
}

pub fn categories(query: &str, as_json: bool) -> CmdResult {
    let mut cats = if query.is_empty() { complete::cached_categories() } else { api::categories(query)? };
    cats.sort_by(|a, b| a.name.cmp(&b.name));
    if as_json {
        let v: Vec<Value> = cats.iter().map(|c| json!({"id": c.id, "name": c.name, "count": c.count})).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
        return Ok(());
    }
    let title = if query.is_empty() { "Categories".to_string() } else { format!("Categories for “{query}”") };
    let cols = [ui::col("ID", ui::Align::Right), ui::flex("Category"), ui::col("Products", ui::Align::Right)];
    let rows = cats
        .iter()
        .map(|cat| {
            vec![
                c(&cat.id, BLUE).into(),
                ui::Cell::Plain(cat.name.clone(), ""),
                c(cat.count.map(|n| n.to_string()).unwrap_or_default(), DIM).into(),
            ]
        })
        .collect();
    print!("{}", ui::table(Some(&title), &cols, rows, None));
    ui::info(&format!("Use with: {}", c("ah search <text> -c <ID>", BOLD)));
    Ok(())
}

// ------------------------------------------------------------------------- bonus

pub fn bonus(a: BonusArgs) -> CmdResult {
    if a.categories {
        let cols = [ui::col("ID", ui::Align::Left), ui::flex("Category")];
        let rows = complete::cached_bonus_categories()
            .into_iter()
            .map(|cat| vec![c(&cat.id, BLUE).into(), ui::Cell::Plain(cat.name, "")])
            .collect();
        print!("{}", ui::table(None, &cols, rows, None));
        return Ok(());
    }
    let filter = OfferFilter { all: a.all, mine: a.mine, category: a.category.clone(), text: a.text.join(" ") };
    if interactive() && !a.json {
        return app::run(View::Offers(filter));
    }
    let segs = with_spinner("Fetching offers…", || load_offers(&filter)).map_err(|e| fail(&e))?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&segs).unwrap());
        return Ok(());
    }
    let items: Vec<Value> = segs.iter().take(a.size as usize).cloned().collect();
    let caption = format!("page 1/{} · {} offers", (segs.len() as u64).div_ceil(a.size).max(1), segs.len());
    print!("{}", ui::segment_table(&items, 1, Some(&caption)));
    Ok(())
}

/// The offers `filter` asks for, fetched (and for `mine`, with the products you buy that are on offer).
pub fn load_offers(filter: &OfferFilter) -> Result<Vec<Value>, String> {
    let segs = api::bonus_segments().map_err(|e| e.to_string())?;
    if !filter.mine {
        return Ok(filter_offers(segs, filter));
    }
    if !api::is_logged_in() {
        return Err(if app::active() { "Your own offers need a login: press 6 to log in." } else { "Your own offers need a login: run `ah login`." }.into());
    }
    let bought = api::bought_on_offer().map_err(|e| e.to_string())?;
    Ok(filter_offers(mine_offers(segs, &bought), &OfferFilter { mine: false, all: true, ..filter.clone() }))
}

/// Your own offers: the personal ones on your Bonuskaart, then one entry with the products you bought before
/// that are on offer this week.
pub fn mine_offers(segs: Vec<Value>, bought: &[u64]) -> Vec<Value> {
    let mut mine: Vec<Value> = segs.into_iter().filter(is_personal).collect();
    if !bought.is_empty() {
        mine.push(json!({
            "id": 0,
            "title": "Products you buy, on offer this week",
            "category": "Eerder gekocht",
            "segmentType": "PREVIOUSLY_BOUGHT",
            "productIds": bought,
            "productCount": bought.len(),
            "discountLabels": [],
        }));
    }
    mine
}

fn is_personal(s: &Value) -> bool {
    s["segmentType"] == "PERSONAL_BONUS"
}

/// The offers `filter` asks for: only AH's own and your personal ones (unless `all`), in a category, matching
/// a text. Personal offers come first.
pub fn filter_offers(mut segs: Vec<Value>, filter: &OfferFilter) -> Vec<Value> {
    if !filter.all {
        segs.retain(|s| {
            matches!(s["segmentType"].as_str(), Some("AH" | "AH_ONLINE_ONLY" | "PERSONAL_BONUS")) && s["promotionType"] != "INCENTIVE"
        });
    }
    segs.sort_by_key(|s| !is_personal(s)); // stable: AH's order otherwise
    if let Some(cat) = &filter.category {
        let name = complete::cached_bonus_categories()
            .into_iter()
            .find(|c| &c.id == cat)
            .map(|c| c.name)
            .unwrap_or_else(|| cat.clone())
            .to_lowercase();
        segs.retain(|s| s["category"].as_str().unwrap_or("").to_lowercase() == name);
    }
    let needle = filter.text.trim().to_lowercase();
    if !needle.is_empty() {
        segs.retain(|s| {
            s["title"].as_str().unwrap_or("").to_lowercase().contains(&needle)
                || s["category"].as_str().unwrap_or("").to_lowercase().contains(&needle)
        });
    }
    segs
}

// ------------------------------------------------------------------------- bought, recipes, stores

pub fn bought(page: u64, size: u64, as_json: bool) -> CmdResult {
    if !api::is_logged_in() {
        return Err(fail(&format!("Your purchase history needs a login: {}", c("ah login", BOLD))));
    }
    let params = SearchParams { previously_bought: true, ..Default::default() };
    if as_json {
        let r = with_spinner("Loading…", || api::search(&params, page - 1, size))?;
        let out = json!({"total": r.total, "pages": r.total_pages, "page": page, "products": r.products});
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }
    if !interactive() {
        let mut pages = Pages::search(params, Sort::Relevance, size);
        return print_page(&mut pages, "Bought before", page - 1);
    }
    app::run(View::Bought)
}

/// Recipes to show at once: AH's search is paged, but one request of this many covers most searches.
pub const RECIPE_BATCH: u64 = 60;

pub fn recipe(text: &str, as_json: bool) -> CmdResult {
    if let Ok(id) = text.trim().parse::<u64>() {
        let r = with_spinner("Loading recipe…", || api::recipe(id))?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&r).unwrap());
            return Ok(());
        }
        if interactive() {
            return app::run(View::Recipe(id));
        }
        print!("{}", ui::recipe_panel(&r));
        return Ok(());
    }
    if interactive() && !as_json {
        return app::run(View::Recipes(text.to_string()));
    }
    let (items, total) = with_spinner("Searching recipes…", || api::recipe_search(text, 0, 15))?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({"total": total, "recipes": items})).unwrap());
        return Ok(());
    }
    if items.is_empty() {
        return Err(fail(&format!("No recipes found for “{text}”.")));
    }
    let caption = format!("{} of {total} recipes · ah recipe <ID> shows one", items.len());
    print!("{}", ui::recipe_table(&items, 1, Some(&caption)));
    Ok(())
}

/// `ah map [place]`: the store map, in the app.
pub fn map(place: String) -> CmdResult {
    if !interactive() {
        return Err(fail("The map needs a terminal. For a list, use: ah store 3584AA"));
    }
    app::run(View::Map(None, place))
}

pub fn store(postal_code: Option<String>, size: u64, forget: bool, as_json: bool) -> CmdResult {
    if forget {
        api::forget_postal_code();
        ui::success("Forgot the postal code.");
        return Ok(());
    }
    let pc = match postal_code {
        Some(pc) if api::valid_postal_code(&pc) => {
            api::save_postal_code(&pc);
            pc
        }
        Some(pc) => return Err(fail(&format!("“{pc}” isn't a Dutch postal code (like 3584AA)."))),
        None => match api::saved_postal_code() {
            Some(pc) => pc,
            None if interactive() && !as_json => return app::run(View::Stores(None)),
            None => return Err(fail(&format!("Give a postal code once: {} (it's remembered).", c("ah store 3584AA", BOLD)))),
        },
    };
    if interactive() && !as_json {
        return app::run(View::Stores(Some(pc)));
    }
    let stores = with_spinner("Finding stores…", || api::stores(&pc, size))?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&stores).unwrap());
        return Ok(());
    }
    let n = if stores.len() == 1 { "1 store".to_string() } else { format!("{} stores", stores.len()) };
    let caption = format!("{n} nearest to {} · opening hours: today", pc.to_uppercase());
    print!("{}", ui::store_table(&stores, 1, Some(&caption)));
    if let Some(first) = stores.first() {
        print!("{}", ui::store_panel(first));
    }
    Ok(())
}

// ------------------------------------------------------------------------- cart

pub fn warn_anonymous() {
    if !api::is_logged_in() {
        ui::warn(&format!("Not logged in: using a temporary anonymous cart. Run {} to use your own.", c("ah login", BOLD)));
    }
}

/// Add products to the cart; returns the new cart and a line per product (plus a totals line).
pub fn add_lines(entries: &[(Value, i64)]) -> api::Result<(Value, Vec<String>)> {
    let items: Vec<(u64, i64)> = entries.iter().map(|(p, q)| (api::id(p), *q)).collect();
    let b = api::basket_add(&items)?;
    let in_cart: Vec<(u64, i64)> = b["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| (i["id"].as_u64().unwrap_or(0), i["quantity"].as_i64().unwrap_or(0)))
        .collect();
    let mut lines = vec![];
    for (p, q) in entries {
        let id = api::id(p);
        match in_cart.iter().find(|(i, _)| *i == id) {
            None => lines.push(c(format!("✗ {} was not added (not available?)", api::title(p)), ui::RED)),
            Some((_, n)) => {
                let mut line = format!("{} Added {q}× {}  {}", c("✓", GREEN), c(api::title(p), BOLD), ui::price_text(p));
                let deal = ui::deal_badge(p);
                if !deal.is_empty() {
                    line += &format!("  {deal}");
                }
                line += &c(format!("  ({n} in cart)"), DIM);
                lines.push(line);
            }
        }
    }
    let s = &b["summary"];
    lines.push(format!(
        "{} {} items · {}",
        c("Cart:", DIM),
        s["quantity"].as_i64().unwrap_or(0),
        c(ui::euro(s["price"]["totalPrice"]["amount"].as_f64()), BOLD)
    ));
    Ok((b, lines))
}

pub fn add_to_cart(entries: &[(Value, i64)]) -> Result<Value, Exit> {
    let (b, lines) = add_lines(entries)?;
    for l in lines {
        println!("{l}");
    }
    Ok(b)
}

fn qty_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:(\d+)\s*[x×]\s+(.+)|(.+?)\s+[x×]\s*(\d+))$").unwrap())
}

fn multipack_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\d+-pack|\bstuks\b").unwrap())
}

/// AH's relevance order is noisy (and worse with the bonus filter), so merge both and re-rank.
/// The best orderable product for a text (or a product id), plus the ranked candidates.
/// `bonus` prefers products with a discount.
pub fn best_match(text: &str, bonus: bool, props: &[&'static str]) -> api::Result<Option<(Value, Vec<Value>)>> {
    if let Ok(id) = text.parse::<u64>() {
        return Ok(api::product(id).map(|p| (p.clone(), vec![p])));
    }
    let base = SearchParams { query: text.to_string(), properties: props.to_vec(), ..Default::default() };
    let mut results = api::search(&base, 0, 30)?.products;
    if bonus {
        results.extend(api::search(&SearchParams { bonus: true, ..base.clone() }, 0, 30)?.products);
    }
    let mut seen = std::collections::HashSet::new();
    let mut cands: Vec<Value> = results.into_iter().filter(|p| api::orderable(p) && seen.insert(api::id(p))).collect();
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    let word_re = Regex::new(r"\w+").unwrap();
    let score = |p: &Value| {
        let title = api::title(p).to_lowercase();
        let tokens: Vec<&str> = word_re.find_iter(&title).map(|m| m.as_str()).collect();
        let matched = if words.iter().all(|w| tokens.contains(&w.as_str())) {
            2
        } else if words.iter().all(|w| title.contains(w.as_str())) {
            1
        } else {
            0
        };
        let multipack = multipack_re().is_match(&format!("{title} {}", p["salesUnitSize"].as_str().unwrap_or("")));
        (if bonus { api::is_deal(p) } else { true }, matched, !multipack)
    };
    cands.sort_by_key(|p| std::cmp::Reverse(score(p))); // stable: keeps AH's order within ties
    Ok(cands.first().cloned().map(|best| (best, cands)))
}

fn resolve(text: &str, bonus: bool, pick: bool, props: &[&'static str]) -> Option<Value> {
    let found = match with_spinner(&format!("Finding “{text}”…"), || best_match(text, bonus, props)) {
        Ok(f) => f,
        Err(e) => {
            ui::error(&e.to_string());
            return None;
        }
    };
    let Some((best, mut cands)) = found else {
        if text.parse::<u64>().is_ok() {
            ui::error(&format!("No product with id {text}"));
        } else {
            ui::error(&format!("No orderable products found for “{text}”{}.", if bonus { " with a discount" } else { "" }));
        }
        return None;
    };
    if bonus && !api::is_deal(&best) {
        ui::warn(&format!("No discounted product found for “{text}”; using the best regular match."));
    }
    if !pick || !interactive() || cands.len() < 2 {
        return Some(best);
    }
    cands.truncate(30);
    tui::pick(&format!("Pick one for “{text}”  (Enter: choose · q: skip)"), cands)
}

pub fn cart_add(items: &str, quantity: i64, bonus: bool, pick: bool, props: &[&'static str]) -> Result<Value, Exit> {
    warn_anonymous();
    let mut entries = vec![];
    for chunk in items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (qty, text) = split_quantity(chunk, quantity);
        if let Some(p) = resolve(text.trim(), bonus, pick, props) {
            entries.push((p, qty));
        }
    }
    if entries.is_empty() {
        return Err(Exit(1));
    }
    add_to_cart(&entries)
}

/// "2x melk", "melk x2" or just "melk" (then `default` of it).
pub fn split_quantity(chunk: &str, default: i64) -> (i64, String) {
    match qty_re().captures(chunk.trim()) {
        Some(m) if m.get(1).is_some() => (m[1].parse().unwrap_or(default), m[2].to_string()),
        Some(m) => (m[4].parse().unwrap_or(default), m[3].to_string()),
        None => (default, chunk.trim().to_string()),
    }
}

fn cart_items(b: &Value) -> Vec<Value> {
    b["items"].as_array().cloned().unwrap_or_default()
}

fn item_title(it: &Value) -> String {
    it["product"]["title"].as_str().map(str::to_string).unwrap_or_else(|| it["id"].to_string())
}

fn match_cart_items(b: &Value, target: &str) -> Vec<Value> {
    let items = cart_items(b);
    if let Ok(n) = target.parse::<u64>() {
        let exact: Vec<Value> = items.iter().filter(|i| i["id"].as_u64() == Some(n)).cloned().collect();
        if !exact.is_empty() {
            return exact;
        }
        if n >= 1 && (n as usize) <= items.len() {
            return vec![items[n as usize - 1].clone()]; // row number as shown by `ah cart`
        }
        return vec![];
    }
    let t = target.to_lowercase();
    items.into_iter().filter(|i| item_title(i).to_lowercase().contains(&t)).collect()
}

fn one_cart_item(b: &Value, target: &str) -> Result<Value, Exit> {
    let mut m = match_cart_items(b, target);
    match m.len() {
        0 => Err(fail(&format!("Nothing in your cart matches “{target}”."))),
        1 => Ok(m.remove(0)),
        _ => {
            let names: Vec<String> = m.iter().map(|i| format!("{} ({})", item_title(i), i["id"])).collect();
            Err(fail(&format!("“{target}” matches several items: {}. Be more specific or use the id.", names.join(", "))))
        }
    }
}

pub fn cart_show(as_json: bool) -> CmdResult {
    let b = with_spinner("Loading cart…", api::basket)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&b).unwrap());
        return Ok(());
    }
    if !interactive() {
        warn_anonymous();
        print!("{}", ui::cart_view(&b));
        return Ok(());
    }
    app::run(View::Cart)
}

pub fn cart_remove(target: &str, quantity: Option<i64>) -> CmdResult {
    let b = api::basket()?;
    let it = one_cart_item(&b, target)?;
    let new = quantity.map(|q| (it["quantity"].as_i64().unwrap_or(0) - q).max(0)).unwrap_or(0);
    let b = api::basket_set(&[(api::id(&it), new)])?;
    if new == 0 {
        ui::success(&format!("Removed {}", item_title(&it)));
    } else {
        ui::success(&format!("Now {new}× {}", item_title(&it)));
    }
    print!("{}", ui::cart_view(&b));
    Ok(())
}

pub fn cart_set(target: &str, quantity: i64) -> CmdResult {
    let b = api::basket()?;
    let id = match (match_cart_items(&b, target).is_empty(), target.parse::<u64>()) {
        (true, Ok(id)) => id, // any product id, not yet in the cart
        _ => api::id(&one_cart_item(&b, target)?),
    };
    let b = api::basket_set(&[(id, quantity)])?;
    ui::success(&format!("Quantity set to {quantity}"));
    print!("{}", ui::cart_view(&b));
    Ok(())
}

pub fn cart_clear(yes: bool) -> CmdResult {
    let b = api::basket()?;
    let items = cart_items(&b);
    if items.is_empty() {
        ui::info("Cart is already empty.");
        return Ok(());
    }
    if !yes {
        if !interactive() {
            return Err(fail("Refusing to clear the cart without --yes when not in a terminal."));
        }
        match prompt(&format!("Remove all {} products from your cart? [y/N]", items.len())) {
            Some(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => {}
            _ => return Err(Exit(1)),
        }
    }
    let all: Vec<(u64, i64)> = items.iter().map(|i| (api::id(i), 0)).collect();
    api::basket_set(&all)?;
    ui::success("Cart emptied.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn qty(chunk: &str) -> Option<(String, String)> {
        qty_re().captures(chunk).map(|m| match m.get(1) {
            Some(n) => (n.as_str().to_string(), m[2].to_string()),
            None => (m[4].to_string(), m[3].to_string()),
        })
    }

    #[test]
    fn parses_quantities() {
        assert_eq!(qty("2x melk"), Some(("2".into(), "melk".into())));
        assert_eq!(qty("3 x volle melk"), Some(("3".into(), "volle melk".into())));
        assert_eq!(qty("hagelslag x3"), Some(("3".into(), "hagelslag".into())));
        assert_eq!(qty("kaas × 2"), Some(("2".into(), "kaas".into())));
        assert_eq!(qty("4X brood"), Some(("4".into(), "brood".into())));
        assert_eq!(qty("melk"), None);
        assert_eq!(qty("7up"), None);
        assert_eq!(qty("1607"), None);
    }

    #[test]
    fn personal_offers_come_first_and_mine_adds_what_you_buy() {
        let segs = vec![
            json!({"id": 1, "title": "Kaas", "segmentType": "AH"}),
            json!({"id": 2, "title": "Voor jou", "segmentType": "PERSONAL_BONUS"}),
            json!({"id": 3, "title": "Etos", "segmentType": "ETOS"}),
        ];
        let shown = filter_offers(segs.clone(), &OfferFilter::default());
        let ids: Vec<i64> = shown.iter().map(|s| s["id"].as_i64().unwrap()).collect();
        assert_eq!(ids, vec![2, 1], "personal first, Etos only with --all");
        let mine = mine_offers(segs.clone(), &[1608, 420727]);
        assert_eq!(mine.len(), 2);
        assert_eq!(mine[0]["title"], "Voor jou");
        assert_eq!(mine[1]["productIds"], json!([1608, 420727]));
        assert_eq!(mine_offers(segs, &[]).len(), 1, "no entry for bought products when there are none");
    }

    #[test]
    fn splits_quantities() {
        assert_eq!(split_quantity("2x melk", 1), (2, "melk".into()));
        assert_eq!(split_quantity(" kaas x3 ", 1), (3, "kaas".into()));
        assert_eq!(split_quantity("brood", 4), (4, "brood".into()));
    }

    #[test]
    fn filters_offers() {
        let segs = vec![
            json!({"title": "Kerstkaas", "category": "Kaas", "segmentType": "AH"}),
            json!({"title": "Koffie 1+1", "category": "Koffie", "segmentType": "AH_ONLINE_ONLY"}),
            json!({"title": "Etos deal", "category": "Drogist", "segmentType": "PARTNER"}),
            json!({"title": "Persoonlijk", "category": "Kaas", "segmentType": "AH", "promotionType": "INCENTIVE"}),
        ];
        let f = |all, text: &str| filter_offers(segs.clone(), &OfferFilter { all, text: text.into(), ..Default::default() }).len();
        assert_eq!(f(false, ""), 2, "AH's own offers only");
        assert_eq!(f(true, ""), 4);
        assert_eq!(f(false, "kaas"), 1, "title or category");
        assert_eq!(f(true, "KAAS"), 2, "ignores case");
    }

    #[test]
    fn recognises_multipacks() {
        assert!(multipack_re().is_match("ah halfvolle melk 6-pack"));
        assert!(multipack_re().is_match("eieren 10 stuks"));
        assert!(!multipack_re().is_match("ah hagelslag puur 400 g"));
    }

    fn basket() -> Value {
        json!({"items": [
            {"id": 1607, "quantity": 2, "product": {"title": "AH Hagelslag puur"}},
            {"id": 42, "quantity": 1, "product": {"title": "AH Halfvolle melk"}},
            {"id": 7, "quantity": 1, "product": {"title": "AH Volle melk"}},
        ]})
    }

    fn ids(v: &[Value]) -> Vec<u64> {
        v.iter().map(|i| i["id"].as_u64().unwrap()).collect()
    }

    #[test]
    fn matches_cart_items() {
        let b = basket();
        assert_eq!(ids(&match_cart_items(&b, "hagel")), vec![1607]);
        assert_eq!(ids(&match_cart_items(&b, "MELK")), vec![42, 7]);
        assert_eq!(ids(&match_cart_items(&b, "1607")), vec![1607], "product id");
        assert_eq!(ids(&match_cart_items(&b, "2")), vec![42], "row number");
        assert_eq!(ids(&match_cart_items(&b, "7")), vec![7], "an id wins over a row number");
        assert!(match_cart_items(&b, "9").is_empty());
        assert!(match_cart_items(&b, "kaas").is_empty());
        assert!(match_cart_items(&json!({}), "melk").is_empty());
    }

    #[test]
    fn picks_exactly_one_cart_item() {
        let b = basket();
        assert_eq!(one_cart_item(&b, "halfvolle").ok().map(|i| i["id"].as_u64()), Some(Some(42)));
        assert!(one_cart_item(&b, "volle").is_err(), "'halfvolle' contains 'volle' too");
        assert!(one_cart_item(&b, "AH").is_err());
        assert!(one_cart_item(&b, "kaas").is_err());
        assert_eq!(item_title(&json!({"id": 5})), "5");
    }

    #[test]
    fn sorts_products() {
        let cheap = json!({"title": "B", "priceV2": {"now": {"amount": 1.0}, "unitInfo": {"price": {"amount": 9.0}}}});
        let dear = json!({"title": "a", "priceV2": {"now": {"amount": 3.0}, "unitInfo": {"price": {"amount": 2.0}}}});
        let unknown = json!({"title": "c"});
        assert!(sort_key(Sort::Price, &cheap) < sort_key(Sort::Price, &dear));
        assert!(sort_key(Sort::Price, &dear) < sort_key(Sort::Price, &unknown), "no price sorts last");
        assert!(sort_key(Sort::PriceDesc, &dear) < sort_key(Sort::PriceDesc, &cheap));
        assert!(sort_key(Sort::UnitPrice, &dear) < sort_key(Sort::UnitPrice, &cheap));
        assert!(sort_key(Sort::Name, &dear) < sort_key(Sort::Name, &cheap), "case-insensitive");
    }

    #[test]
    fn pages_a_list() {
        let items: Vec<Value> = (0..25).map(|i| json!({"id": i})).collect();
        let mut p = Pages::list(items, 10);
        assert_eq!((p.total, p.pages), (25, 3));
        assert_eq!(p.page(0).unwrap().len(), 10);
        assert_eq!(p.page(2).unwrap().len(), 5);
        assert_eq!(Pages::list(vec![], 10).pages, 1);
    }
}
