//! Command implementations.

use std::sync::OnceLock;
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};
use regex::Regex;
use serde_json::{Value, json};

use crate::api::{self, SearchParams};
use crate::shell::{clear_screen, interactive, prompt};
use crate::ui::{self, BLUE, BOLD, DIM, GREEN, c};
use crate::{BonusArgs, CmdResult, Exit, SearchArgs, Sort, complete, fail};

const SORT_LIMIT: u64 = 1000; // client-side sorting over at most this many results
const SORT_CHUNK: u64 = 200; // the price subgraph fails on very large pages

pub fn spinner(msg: &str) -> ProgressBar {
    let pb = ProgressBar::new_spinner();
    pb.set_style(ProgressStyle::with_template("{spinner:.cyan} {msg}").unwrap());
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

pub enum Source {
    Search { params: SearchParams, sort: Sort, all: Option<Vec<Value>> },
    List(Vec<Value>),
}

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
                    let rest: Vec<api::Result<api::SearchPage>> = std::thread::scope(|s| {
                        let handles: Vec<_> =
                            (1..pages).map(|p| s.spawn(move || api::search(params, p, SORT_CHUNK))).collect();
                        handles.into_iter().map(|h| h.join().expect("search thread panicked")).collect()
                    });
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

fn pick_index<'a>(arg: &str, items: &'a [Value], offset: u64) -> Option<&'a Value> {
    let i: u64 = arg.parse().ok()?;
    let i = i.checked_sub(1 + offset)?;
    items.get(i as usize)
}

const PAGER_HINTS: &str = "n/Enter next · p prev · 3 details · a 3 [qty] add to cart · o 3 open web · /text new search · q quit";

pub enum BrowseEnd {
    Quit,
    NewSearch(String),
}

fn add_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:(?:a|add)\s+|\+)(\d+)(?:\s+(\d+))?$").unwrap())
}

pub fn browse(pages: &mut Pages, title: &str, start: u64, allow_new_search: bool) -> Result<BrowseEnd, Exit> {
    let mut page = start;
    let mut first = true;
    loop {
        let items = match pages.page(page) {
            Ok(i) => i,
            Err(e) => {
                ui::error(&e.to_string());
                return if first { Err(Exit(1)) } else { Ok(BrowseEnd::Quit) };
            }
        };
        if !first && interactive() {
            clear_screen();
        }
        first = false;
        let offset = page * pages.size;
        let caption = format!("page {}/{} · {} results", page + 1, pages.pages, pages.total);
        if items.is_empty() {
            print!("{}", ui::panel(&[c("No products found.", DIM)], Some(title)));
        } else {
            print!("{}", ui::product_table(&items, offset as usize + 1, Some(title), Some(&caption)));
        }
        if !interactive() {
            return Ok(BrowseEnd::Quit);
        }
        let mut showing_detail = false;
        loop {
            let Some(cmd) = prompt(PAGER_HINTS) else { return Ok(BrowseEnd::Quit) };
            if matches!(cmd.to_lowercase().as_str(), "q" | "quit" | "exit") {
                return Ok(BrowseEnd::Quit);
            }
            if cmd.is_empty() && showing_detail {
                break; // back to the list
            }
            showing_detail = false;
            if matches!(cmd.as_str(), "" | "n" | "next" | "j") {
                if page + 1 < pages.pages {
                    page += 1;
                    break;
                }
                ui::info("This is the last page.");
                continue;
            }
            if matches!(cmd.as_str(), "p" | "prev" | "k") {
                if page > 0 {
                    page -= 1;
                    break;
                }
                ui::info("This is the first page.");
                continue;
            }
            if let Some(q) = cmd.strip_prefix('/') {
                if allow_new_search && !q.trim().is_empty() {
                    return Ok(BrowseEnd::NewSearch(q.trim().to_string()));
                }
                continue;
            }
            if let Some(m) = add_re().captures(&cmd) {
                match pick_index(&m[1], &items, offset) {
                    Some(p) => {
                        let qty = m.get(2).and_then(|q| q.as_str().parse().ok()).unwrap_or(1);
                        let _ = add_to_cart(&[(p.clone(), qty)]);
                    }
                    None => ui::warn("Pick a number from the list."),
                }
                continue;
            }
            if let Some(n) = cmd.strip_prefix("o ").or(cmd.strip_prefix("open ")) {
                if let Some(p) = pick_index(n.trim(), &items, offset) {
                    let _ = open::that(api::web_url(api::id(p)));
                }
                continue;
            }
            if let Some(p) = pick_index(&cmd, &items, offset) {
                let full = with_spinner("Loading…", || api::product(api::id(p))).unwrap_or_else(|| p.clone());
                print!("{}", ui::product_panel(&full));
                println!("{}", c("Enter: back to the list", DIM));
                showing_detail = true;
                continue;
            }
            ui::warn(&format!("Unknown input. {PAGER_HINTS}"));
        }
    }
}

// ------------------------------------------------------------------------- search / product

pub fn search(a: SearchArgs) -> CmdResult {
    let q = a.query.join(" ");
    if q.is_empty() && a.category.is_none() && !a.bonus {
        return Err(fail("Give a search term, a --category or --bonus."));
    }
    let props = a.diet.properties();
    let params = SearchParams { query: q.clone(), bonus: a.bonus, category: a.category, properties: props };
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
    let mut title = format!("Search: {}", label.join(" · "));
    let mut start = a.page - 1;
    loop {
        match browse(&mut pages, &title, start, true)? {
            BrowseEnd::Quit => return Ok(()),
            BrowseEnd::NewSearch(text) => {
                title = format!("Search: “{text}”");
                pages = Pages::search(SearchParams { query: text, ..params.clone() }, a.sort, a.size);
                start = 0;
            }
        }
    }
}

pub fn product(id: u64, open_web: bool, as_json: bool) -> CmdResult {
    let Some(p) = with_spinner("Loading…", || api::product(id)) else {
        return Err(fail(&format!("No product with id {id}")));
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&p).unwrap());
        return Ok(());
    }
    print!("{}", ui::product_panel(&p));
    if open_web {
        let _ = open::that(api::web_url(id));
    }
    Ok(())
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
    let mut segs = with_spinner("Fetching offers…", api::bonus_segments)?;
    if !a.all {
        segs.retain(|s| {
            matches!(s["segmentType"].as_str(), Some("AH" | "AH_ONLINE_ONLY")) && s["promotionType"] != "INCENTIVE"
        });
    }
    if let Some(cat) = &a.category {
        let name = complete::cached_bonus_categories()
            .into_iter()
            .find(|c| &c.id == cat)
            .map(|c| c.name)
            .unwrap_or_else(|| cat.clone())
            .to_lowercase();
        segs.retain(|s| s["category"].as_str().unwrap_or("").to_lowercase() == name);
    }
    if !a.text.is_empty() {
        let needle = a.text.join(" ").to_lowercase();
        segs.retain(|s| {
            s["title"].as_str().unwrap_or("").to_lowercase().contains(&needle)
                || s["category"].as_str().unwrap_or("").to_lowercase().contains(&needle)
        });
    }
    if a.json {
        println!("{}", serde_json::to_string_pretty(&segs).unwrap());
        return Ok(());
    }
    let size = a.size;
    let total = segs.len() as u64;
    let npages = total.div_ceil(size).max(1);
    let mut page = 0u64;
    let mut first = true;
    let hints = "n/Enter next · p prev · 3 show products · a 3 add first product · q quit";
    loop {
        let items: Vec<Value> = segs.iter().skip((page * size) as usize).take(size as usize).cloned().collect();
        let caption = format!("page {}/{npages} · {total} offers", page + 1);
        if !first && interactive() {
            clear_screen();
        }
        first = false;
        print!("{}", ui::segment_table(&items, (page * size) as usize + 1, Some(&caption)));
        if !interactive() {
            return Ok(());
        }
        loop {
            let Some(cmd) = prompt(hints) else { return Ok(()) };
            match cmd.as_str() {
                "q" | "quit" => return Ok(()),
                "" | "n" if page + 1 < npages => {
                    page += 1;
                    break;
                }
                "p" if page > 0 => {
                    page -= 1;
                    break;
                }
                "" | "n" | "p" => {
                    ui::info("No more pages that way.");
                    continue;
                }
                _ => {}
            }
            let parts: Vec<&str> = cmd.split_whitespace().collect();
            let adding = matches!(parts[0], "a" | "add") && parts.len() > 1;
            let Some(seg) = pick_index(if adding { parts[1] } else { parts[0] }, &items, page * size) else {
                ui::warn("Pick a number from the list.");
                continue;
            };
            let ids: Vec<u64> = seg["productIds"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
            let prods = match with_spinner("Loading products…", || api::products(&ids)) {
                Ok(p) => p,
                Err(e) => {
                    ui::error(&e.to_string());
                    continue;
                }
            };
            if adding {
                match prods.iter().find(|p| api::orderable(p)) {
                    Some(p) => {
                        let _ = add_to_cart(&[(p.clone(), 1)]);
                    }
                    None => ui::warn("No orderable products in this offer."),
                }
                continue;
            }
            let mut sub = Pages::list(prods, 10);
            browse(&mut sub, seg["title"].as_str().unwrap_or("Offer"), 0, false)?;
            print!("{}", ui::segment_table(&items, (page * size) as usize + 1, Some(&caption)));
        }
    }
}

// ------------------------------------------------------------------------- cart

pub fn warn_anonymous() {
    if !api::is_logged_in() {
        ui::warn(&format!("Not logged in: using a temporary anonymous cart. Run {} to use your own.", c("ah login", BOLD)));
    }
}

pub fn add_to_cart(entries: &[(Value, i64)]) -> Result<Value, Exit> {
    let items: Vec<(u64, i64)> = entries.iter().map(|(p, q)| (api::id(p), *q)).collect();
    let b = api::basket_add(&items)?;
    let in_cart: Vec<(u64, i64)> = b["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| (i["id"].as_u64().unwrap_or(0), i["quantity"].as_i64().unwrap_or(0)))
        .collect();
    for (p, q) in entries {
        let id = api::id(p);
        match in_cart.iter().find(|(i, _)| *i == id) {
            None => ui::error(&format!("{} was not added (not available?)", api::title(p))),
            Some((_, n)) => {
                let mut line = format!("{} Added {q}× {}  {}", c("✓", GREEN), c(api::title(p), BOLD), ui::price_text(p));
                let deal = ui::deal_badge(p);
                if !deal.is_empty() {
                    line += &format!("  {deal}");
                }
                line += &c(format!("  ({n} in cart)"), DIM);
                println!("{line}");
            }
        }
    }
    let s = &b["summary"];
    println!(
        "{} {} items · {}",
        c("Cart:", DIM),
        s["quantity"].as_i64().unwrap_or(0),
        c(ui::euro(s["price"]["totalPrice"]["amount"].as_f64()), BOLD)
    );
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
fn resolve(text: &str, bonus: bool, pick: bool, props: &[&'static str]) -> Option<Value> {
    if let Ok(id) = text.parse::<u64>() {
        let p = api::product(id);
        if p.is_none() {
            ui::error(&format!("No product with id {id}"));
        }
        return p;
    }
    let base = SearchParams { query: text.to_string(), bonus: false, category: None, properties: props.to_vec() };
    let fetched = with_spinner(&format!("Finding “{text}”…"), || -> api::Result<Vec<Value>> {
        let mut r = api::search(&base, 0, 30)?.products;
        if bonus {
            r.extend(api::search(&SearchParams { bonus: true, ..base.clone() }, 0, 30)?.products);
        }
        Ok(r)
    });
    let results = match fetched {
        Ok(r) => r,
        Err(e) => {
            ui::error(&e.to_string());
            return None;
        }
    };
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
    if cands.is_empty() {
        ui::error(&format!("No orderable products found for “{text}”{}.", if bonus { " with a discount" } else { "" }));
        return None;
    }
    if bonus && !api::is_deal(&cands[0]) {
        ui::warn(&format!("No discounted product found for “{text}”; using the best regular match."));
    }
    if !pick || !interactive() {
        return Some(cands.swap_remove(0));
    }
    cands.truncate(20);
    print!("{}", ui::product_table(&cands, 1, Some(&format!("Pick one for “{text}”")), None));
    loop {
        let a = prompt("number pick · Enter best match · s skip")?;
        if a == "s" {
            return None;
        }
        if a.is_empty() {
            return Some(cands.swap_remove(0));
        }
        if let Some(p) = pick_index(&a, &cands, 0) {
            return Some(p.clone());
        }
    }
}

pub fn cart_add(items: &str, quantity: i64, bonus: bool, pick: bool, props: &[&'static str]) -> Result<Value, Exit> {
    warn_anonymous();
    let mut entries = vec![];
    for chunk in items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (qty, text) = match qty_re().captures(chunk) {
            Some(m) if m.get(1).is_some() => (m[1].parse().unwrap_or(quantity), m[2].to_string()),
            Some(m) => (m[4].parse().unwrap_or(quantity), m[3].to_string()),
            None => (quantity, chunk.to_string()),
        };
        if let Some(p) = resolve(text.trim(), bonus, pick, props) {
            entries.push((p, qty));
        }
    }
    if entries.is_empty() {
        return Err(Exit(1));
    }
    add_to_cart(&entries)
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
    warn_anonymous();
    print!("{}", ui::cart_view(&b));
    if interactive() {
        cart_interactive(b);
    }
    Ok(())
}

fn cart_interactive(mut b: Value) {
    let hints = "+3/-3 one more/less · 3=5 set qty · d 3 delete · a text add · r refresh · q quit";
    let step = Regex::new(r"^([+-])\s*(\d+)$").unwrap();
    let set = Regex::new(r"^(\d+)\s*=\s*(\d+)$").unwrap();
    let del = Regex::new(r"^(?:d|del|rm)\s+(\d+)$").unwrap();
    let add = Regex::new(r"^a(?:dd)?\s+(.+)$").unwrap();
    loop {
        let Some(cmd) = prompt(hints) else { return };
        if matches!(cmd.as_str(), "" | "q" | "quit") {
            return;
        }
        let items = cart_items(&b);
        let row = |s: &str| s.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| items.get(i)).cloned();
        let result: Option<api::Result<Value>> = if let Some(m) = step.captures(&cmd) {
            row(&m[2]).map(|it| {
                let q = it["quantity"].as_i64().unwrap_or(0) + if &m[1] == "+" { 1 } else { -1 };
                api::basket_set(&[(api::id(&it), q.max(0))])
            })
        } else if let Some(m) = set.captures(&cmd) {
            row(&m[1]).map(|it| api::basket_set(&[(api::id(&it), m[2].parse().unwrap_or(0))]))
        } else if let Some(m) = del.captures(&cmd) {
            row(&m[1]).map(|it| api::basket_set(&[(api::id(&it), 0)]))
        } else if let Some(m) = add.captures(&cmd) {
            let _ = cart_add(&m[1], 1, false, false, &[]);
            Some(api::basket())
        } else if cmd == "r" {
            Some(api::basket())
        } else {
            ui::warn("Unknown input.");
            continue;
        };
        match result {
            None => ui::warn("No such row."),
            Some(Err(e)) => ui::error(&e.to_string()),
            Some(Ok(nb)) => {
                b = nb;
                print!("{}", ui::cart_view(&b));
            }
        }
    }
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
