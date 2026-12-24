//! Thin client for the (unofficial) api.ah.nl mobile API: auth, GraphQL and a few REST calls.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};

pub const API: &str = "https://api.ah.nl";
pub const CLIENT_ID: &str = "appie";
pub const LOGIN_URL: &str = "https://login.ah.nl/secure/oauth/authorize?client_id=appie&redirect_uri=appie%3A%2F%2Flogin-exit&response_type=code";
const USER_AGENT: &str = "Appie/8.22.3";

#[derive(Debug)]
pub enum ApiError {
    Auth(String),
    /// AH can't be reached, has a problem, or asked us to slow down: cached data may stand in.
    Unavailable(String),
    Other(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Auth(m) | ApiError::Unavailable(m) | ApiError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ApiError {}

pub type Result<T> = std::result::Result<T, ApiError>;

// ------------------------------------------------------------------------- paths

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("ah-cli")
}

pub fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("ah-cli")
}

fn session_file() -> PathBuf {
    config_dir().join("session.json")
}

fn anon_file() -> PathBuf {
    cache_dir().join("anonymous.json")
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn write_private(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        opts.open(&tmp)?.write_all(content.as_bytes())?;
    }
    fs::rename(tmp, path)
}

// ------------------------------------------------------------------------- HTTP

/// One agent for the whole process, so connections to api.ah.nl are reused (keep-alive).
fn agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| ureq::Agent::config_builder().http_status_as_error(false).build().into())
}

fn cooldown_file() -> PathBuf {
    cache_dir().join("cooldown")
}

/// When AH answered "too many requests", no request is sent until this time (shared by all processes).
fn cooldown_until() -> f64 {
    fs::read_to_string(cooldown_file()).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0.0)
}

/// The GraphQL field a request asks for (`productSearch`, `basket`, …), for the request log.
fn operation(path: &str, payload: Option<&Value>) -> String {
    let q = payload.and_then(|p| p["query"].as_str()).unwrap_or("");
    let body = q.find('{').map(|i| &q[i + 1..]).unwrap_or("");
    let field: String = body.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    if field.is_empty() { path.split('?').next().unwrap_or(path).to_string() } else { format!("{path} {field}") }
}

fn http(method: &str, path: &str, payload: Option<&Value>, token: Option<&str>, timeout: f64) -> Result<Value> {
    let what = operation(path, payload);
    let until = cooldown_until();
    if until > now() {
        crate::cache::log(&format!("held back {what}: cooling down"));
        return Err(ApiError::Unavailable(format!(
            "AH asked to slow down; ah sends nothing until {}",
            crate::cache::clock(until)
        )));
    }
    let url = if path.starts_with("http") { path.to_string() } else { format!("{API}{path}") };
    let auth = token.map(|t| format!("Bearer {t}"));
    let timeout = Some(Duration::from_secs_f64(timeout));
    macro_rules! headers {
        ($req:expr) => {{
            let mut r = $req
                .header("User-Agent", USER_AGENT)
                .header("x-client-name", "appie-android")
                .header("x-application", "AHWEBSHOP")
                .header("Content-Type", "application/json");
            if let Some(a) = &auth {
                r = r.header("Authorization", a);
            }
            r.config().timeout_global(timeout).build()
        }};
    }
    let started = std::time::Instant::now();
    let res = if method == "GET" {
        headers!(agent().get(&url)).call()
    } else {
        let body = payload.map(|p| p.to_string()).unwrap_or_default();
        headers!(agent().post(&url)).send(body.as_bytes())
    };
    let mut resp = match res {
        Ok(r) => r,
        Err(e) => {
            crate::cache::log(&format!("{method} {what} failed: {e}"));
            return Err(ApiError::Unavailable(format!("Could not reach api.ah.nl: {e}")));
        }
    };
    let status = resp.status().as_u16();
    crate::cache::log(&format!("{method} {what} {status} {}ms", started.elapsed().as_millis()));
    if status == 429 {
        let wait = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(60.0)
            .clamp(10.0, 900.0);
        let _ = fs::create_dir_all(cache_dir());
        let _ = fs::write(cooldown_file(), (now() + wait).to_string());
        return Err(ApiError::Unavailable(format!(
            "AH asked to slow down; ah sends nothing for {wait:.0} seconds"
        )));
    }
    let mut bytes = resp
        .body_mut()
        .with_config()
        .limit(100 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| ApiError::Unavailable(format!("Reading response failed: {e}")))?;
    if bytes.starts_with(&[0x1f, 0x8b]) {
        // the API gzips regardless of Accept-Encoding
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_end(&mut out)
            .map_err(|e| ApiError::Other(format!("Bad gzip response: {e}")))?;
        bytes = out;
    }
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let msg = || {
        parsed["message"]
            .as_str()
            .or(parsed["detail"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned())
    };
    if status == 401 {
        return Err(ApiError::Auth(msg()));
    }
    if status >= 500 {
        return Err(ApiError::Unavailable(format!("AH's servers answered HTTP {status}")));
    }
    if status >= 400 {
        return Err(ApiError::Other(format!("HTTP {status}: {}", msg())));
    }
    Ok(parsed)
}

// ------------------------------------------------------------------------- auth

fn with_expiry(mut data: Value) -> Value {
    let exp = now() + data["expires_in"].as_f64().unwrap_or(0.0);
    data["expires_at"] = json!(exp);
    data
}

pub fn load_session() -> Option<Value> {
    let text = fs::read_to_string(session_file()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn is_logged_in() -> bool {
    load_session().is_some()
}

pub fn exchange_code(code: &str) -> Result<()> {
    let data = http("POST", "/mobile-auth/v1/auth/token", Some(&json!({"clientId": CLIENT_ID, "code": code})), None, 20.0)?;
    if data["access_token"].as_str().is_none() {
        return Err(ApiError::Auth("Login failed: no token returned".into()));
    }
    forget_cached();
    write_private(&session_file(), &with_expiry(data).to_string()).map_err(|e| ApiError::Other(e.to_string()))
}

/// Forget cached answers and the remembered cart (they belong to the previous account or session).
pub fn forget_cached() {
    crate::cache::clear();
    if let Ok(mut b) = BASKET.lock() {
        *b = None;
    }
}

pub fn logout() {
    let _ = fs::remove_file(session_file());
    forget_card();
    forget_cached();
}

pub fn extract_code(text: &str) -> Option<String> {
    let text = text.trim();
    let re = Regex::new(r"(?:^|[?&\s])code=([^&\s#]+)").unwrap();
    if let Some(c) = re.captures(text) {
        return Some(percent_decode(&c[1]));
    }
    let bare = Regex::new(r"^[A-Za-z0-9._~\-]{8,}$").unwrap();
    bare.is_match(text).then(|| text.to_string())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn refresh(session: &Value) -> Result<Value> {
    let rt = session["refresh_token"].as_str().unwrap_or_default();
    let data = http(
        "POST",
        "/mobile-auth/v1/auth/token/refresh",
        Some(&json!({"clientId": CLIENT_ID, "refreshToken": rt})),
        None,
        20.0,
    )
    .map_err(|e| match e {
        ApiError::Auth(_) => ApiError::Auth("Your AH session has expired. Run `ah login` again.".into()),
        other => other,
    })?;
    let mut data = with_expiry(data);
    if data["refresh_token"].is_null() {
        data["refresh_token"] = json!(rt);
    }
    write_private(&session_file(), &data.to_string()).map_err(|e| ApiError::Other(e.to_string()))?;
    Ok(data)
}

fn anonymous_token(force: bool) -> Result<String> {
    if !force {
        if let Some(d) = fs::read_to_string(anon_file()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            if d["expires_at"].as_f64().unwrap_or(0.0) > now() + 60.0 {
                if let Some(t) = d["access_token"].as_str() {
                    return Ok(t.to_string());
                }
            }
        }
    }
    let data = with_expiry(http("POST", "/mobile-auth/v1/auth/token/anonymous", Some(&json!({"clientId": CLIENT_ID})), None, 20.0)?);
    let _ = write_private(&anon_file(), &data.to_string());
    Ok(data["access_token"].as_str().unwrap_or_default().to_string())
}

/// The logged-in user's token if there is a session, otherwise an anonymous one.
///
/// One thread at a time: the app runs requests on several threads, and two refreshes at once would both
/// spend the same refresh token, so the second could log the user out. Who waits finds the new token.
pub fn token(force_refresh: bool) -> Result<String> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    match load_session() {
        None => anonymous_token(force_refresh),
        Some(mut s) => {
            if force_refresh || s["expires_at"].as_f64().unwrap_or(0.0) < now() + 60.0 {
                s = refresh(&s)?;
            }
            Ok(s["access_token"].as_str().unwrap_or_default().to_string())
        }
    }
}

pub fn authed(method: &str, path: &str, payload: Option<&Value>, timeout: f64) -> Result<Value> {
    match http(method, path, payload, Some(&token(false)?), timeout) {
        Err(ApiError::Auth(_)) => http(method, path, payload, Some(&token(true)?), timeout),
        other => other,
    }
}

pub fn gql_timeout(query: &str, variables: Value, timeout: f64) -> Result<Value> {
    let resp = authed("POST", "/graphql", Some(&json!({"query": query, "variables": variables})), timeout)?;
    let data = &resp["data"];
    if let Some(errs) = resp["errors"].as_array() {
        if !errs.is_empty() && (data.is_null() || data.as_object().is_some_and(|o| o.values().all(Value::is_null))) {
            let msg: Vec<&str> = errs.iter().map(|e| e["message"].as_str().unwrap_or("?")).collect();
            return Err(ApiError::Other(msg.join("; ")));
        }
    }
    Ok(data.clone())
}

pub fn gql(query: &str, variables: Value) -> Result<Value> {
    gql_timeout(query, variables, 20.0)
}

// ------------------------------------------------------------------------- queries

const PRODUCT_FIELDS: &str = "
  id title brand salesUnitSize icons
  priceV2 {
    now { amount }
    was { amount }
    unitInfo { description price { amount } }
    discount { description type }
    promotionLabel { type }
  }
  availability { isOrderable availabilityLabel }
";

fn basket_fields() -> String {
    format!(
        "id summary {{ quantity price {{ totalPrice {{ amount }} discount {{ amount }} priceBeforeDiscount {{ amount }} }} }}
         items {{ id quantity product {{ {PRODUCT_FIELDS} }} }}"
    )
}

pub const PROP_ORGANIC: &str = "np_biologisch";
pub const PROP_VEGETARIAN: &str = "sp_include_dieet_vegetarisch";
pub const PROP_VEGAN: &str = "sp_include_dieet_veganistisch";

#[derive(Clone, Default)]
pub struct SearchParams {
    pub query: String,
    pub bonus: bool,
    pub category: Option<u64>,
    pub properties: Vec<&'static str>,
    /// Only products you bought before ("Eerder gekocht"); needs a login.
    pub previously_bought: bool,
}

#[derive(Clone)]
pub struct SearchPage {
    pub total: u64,
    pub total_pages: u64,
    pub products: Vec<Value>,
}

pub fn search(p: &SearchParams, page: u64, size: u64) -> Result<SearchPage> {
    let mut input = json!({"query": p.query, "page": page, "size": size});
    if p.bonus {
        input["bonus"] = json!("ALL");
    }
    if let Some(c) = p.category {
        input["taxonomyId"] = json!(c);
    }
    if !p.properties.is_empty() {
        input["properties"] = json!(p.properties.join(","));
    }
    if p.previously_bought {
        input["previouslyBought"] = json!(true);
    }
    // purchase history is personal: memory only
    let policy = if p.previously_bought { &crate::cache::BOUGHT } else { &crate::cache::SEARCH };
    let key = crate::cache::key(policy, &json!(search_key(&input)));
    let r = crate::cache::get(policy, &key, || {
        let q = format!(
            "query($i: ProductSearchInput!) {{ productSearch(input: $i) {{ page {{ totalElements totalPages }} products {{ {PRODUCT_FIELDS} }} }} }}"
        );
        Ok(gql(&q, json!({"i": input}))?["productSearch"].clone())
    })?;
    Ok(SearchPage {
        total: r["page"]["totalElements"].as_u64().unwrap_or(0),
        total_pages: r["page"]["totalPages"].as_u64().unwrap_or(0),
        products: r["products"].as_array().cloned().unwrap_or_default(),
    })
}

/// The cache key of a search: its input, with the query's case and spacing normalised.
fn search_key(input: &Value) -> String {
    let mut k = input.clone();
    if let Some(q) = input["query"].as_str() {
        k["query"] = json!(q.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
    }
    k.to_string()
}

pub fn product(id: u64) -> Option<Value> {
    let q = format!(
        "query($id: Int!) {{ product(id: $id) {{ {PRODUCT_FIELDS} category summary highlights
           taxonomies {{ id name }} imagePack {{ large {{ url }} }} }} }}"
    );
    let key = crate::cache::key(&crate::cache::PRODUCT, &json!({"product": id}));
    let p = crate::cache::get(&crate::cache::PRODUCT, &key, || Ok(gql(&q, json!({"id": id}))?["product"].clone())).ok()?;
    (!p.is_null()).then_some(p)
}

pub fn products(ids: &[u64]) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let q = format!("query($i: [ProductsInput!]!) {{ products(productsInput: $i) {{ {PRODUCT_FIELDS} }} }}");
    let input: Vec<Value> = ids.iter().map(|i| json!({"id": i})).collect();
    let key = crate::cache::key(&crate::cache::PRODUCT, &json!({"products": ids}));
    let d = crate::cache::get(&crate::cache::PRODUCT, &key, || Ok(gql(&q, json!({"i": input}))?["products"].clone()))?;
    Ok(d.as_array().cloned().unwrap_or_default().into_iter().filter(|p| !p.is_null()).collect())
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn suggestions(text: &str, timeout: f64) -> Vec<String> {
    if text.trim().is_empty() {
        return vec![];
    }
    let path = format!("/mobile-services/product/search/v2/suggestions?query={}", urlencode(text));
    let key = crate::cache::key(&crate::cache::SUGGEST, &json!(text.trim().to_lowercase()));
    crate::cache::get(&crate::cache::SUGGEST, &key, || authed("GET", &path, None, timeout))
        .ok()
        .and_then(|d| d["suggestions"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

#[derive(Clone)]
pub struct Category {
    pub id: String,
    pub name: String,
    pub count: Option<u64>,
}

/// Product categories (taxonomy facets), optionally narrowed to those matching a search.
pub fn categories(query: &str) -> Result<Vec<Category>> {
    let mut path = "/mobile-services/product/search/v2?size=1&sortOn=RELEVANCE".to_string();
    if !query.is_empty() {
        path.push_str(&format!("&query={}", urlencode(query)));
    }
    let key = crate::cache::key(&crate::cache::FACETS, &json!(query.trim().to_lowercase()));
    let d = crate::cache::get(&crate::cache::FACETS, &key, || authed("GET", &path, None, 20.0))?;
    let filters = d["filters"].as_array().cloned().unwrap_or_default();
    Ok(filters
        .iter()
        .find(|f| f["id"] == "taxonomy")
        .and_then(|f| f["options"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|o| Category {
            id: o["id"].as_str().map(str::to_string).unwrap_or_else(|| o["id"].to_string()),
            name: o["label"].as_str().unwrap_or("?").to_string(),
            count: o["count"].as_u64(),
        })
        .collect())
}

pub fn bonus_categories() -> Result<Vec<Category>> {
    let d = gql("{ bonusCategories { id title type } }", json!({}))?;
    Ok(d["bonusCategories"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| Category {
            id: c["id"].as_str().unwrap_or("?").to_string(),
            name: c["title"].as_str().unwrap_or("?").to_string(),
            count: None,
        })
        .collect())
}

pub fn bonus_segments() -> Result<Vec<Value>> {
    let q = "{ bonusSegments {
        id title subtitle category productCount productIds storeOnly promotionType segmentType: type
        price { now { amount } was { amount } }
        discountLabels { code defaultDescription }
    } }";
    let key = crate::cache::key(&crate::cache::OFFERS, &json!("bonusSegments"));
    let d = crate::cache::get(&crate::cache::OFFERS, &key, || Ok(gql(q, json!({}))?["bonusSegments"].clone()))?;
    Ok(d.as_array().cloned().unwrap_or_default())
}

pub fn member() -> Option<Value> {
    let d = gql("{ member { id emailAddress name { first last } } }", json!({})).ok()?;
    let m = d["member"].clone();
    (!m.is_null()).then_some(m)
}

// ------------------------------------------------------------------------- bonus card

// ------------------------------------------------------------------------- personal offers

/// Products you bought before that are on offer this week ("Eerder gekocht" on the app's bonus page), as
/// product ids. Personal: not cached. Needs a login.
pub fn bought_on_offer() -> Result<Vec<u64>> {
    if !is_logged_in() {
        return Err(ApiError::Auth("Log in to see the offers on products you bought before.".into()));
    }
    let date = crate::cache::iso_date(crate::cache::week_start(now()));
    let path = format!("/mobile-services/bonuspage/v2/section/previously-bought?application=AHWEBSHOP&date={date}");
    let d = authed("GET", &path, None, 20.0)?;
    Ok(d["bonusGroupOrProducts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["product"]["webshopId"].as_u64())
        .collect())
}

// ------------------------------------------------------------------------- recipes

const RECIPE_SUMMARY: &str = "id title slug rating { average count }";

/// Allerhande recipes matching a text, `size` from `start`; and how many match in all.
pub fn recipe_search(text: &str, start: u64, size: u64) -> Result<(Vec<Value>, u64)> {
    let params = json!({"searchText": text.trim(), "start": start, "size": size});
    let key = crate::cache::key(&crate::cache::RECIPES, &json!({"search": search_key(&json!({"query": text})), "start": start, "size": size}));
    let r = crate::cache::get(&crate::cache::RECIPES, &key, || {
        let q = format!("query($p: RecipeSearchParams!) {{ recipeSearch(query: $p) {{ result {{ {RECIPE_SUMMARY} }} page {{ total }} }} }}");
        Ok(gql(&q, json!({"p": params}))?["recipeSearch"].clone())
    })?;
    Ok((r["result"].as_array().cloned().unwrap_or_default(), r["page"]["total"].as_u64().unwrap_or(0)))
}

/// One recipe with its ingredients and steps.
pub fn recipe(id: u64) -> Result<Value> {
    let key = crate::cache::key(&crate::cache::RECIPES, &json!({"recipe": id}));
    crate::cache::get(&crate::cache::RECIPES, &key, || {
        let q = "query($id: Int!) { recipe(id: $id) { id title description cookTime servings { number }
                   ingredients { text quantity name { singular plural } } preparation { steps } } }";
        let r = gql(q, json!({"id": id}))?["recipe"].clone();
        if r.is_null() {
            return Err(ApiError::Other(format!("No recipe with id {id}")));
        }
        Ok(r)
    })
}

// ------------------------------------------------------------------------- stores

/// AH stores nearest to a Dutch postal code, nearest first, with two weeks of opening hours.
pub fn stores(postal_code: &str, limit: u64) -> Result<Vec<Value>> {
    let pc: String = postal_code.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase();
    let key = crate::cache::key(&crate::cache::STORES, &json!({"postalCode": pc, "limit": limit}));
    let r = crate::cache::get(&crate::cache::STORES, &key, || {
        let q = "query($f: StoresFilterInput, $n: Int) { storesSearch(filter: $f, limit: $n) { result {
                   id name storeType distance phone
                   address { street houseNumber postalCode city }
                   openingDays { date dayName type openingHour { openFrom openUntil } }
                   services { code description } } } }";
        Ok(gql(q, json!({"f": {"postalCode": pc}, "n": limit}))?["storesSearch"]["result"].clone())
    })?;
    Ok(r.as_array().cloned().unwrap_or_default())
}

/// Every AH store with its location and opening hours, for the map. One request, cached for a day.
pub fn all_stores() -> Result<Vec<Value>> {
    let key = crate::cache::key(&crate::cache::ALL_STORES, &json!({"all": true}));
    let r = crate::cache::get(&crate::cache::ALL_STORES, &key, || {
        let q = "query($f: StoresFilterInput, $n: Int) { storesSearch(filter: $f, limit: $n) { result {
                   id name storeType phone
                   address { street houseNumber postalCode city }
                   geoLocation { latitude longitude }
                   openingDays { date dayName type openingHour { openFrom openUntil } }
                   services { code description } } } }";
        // the middle of the country, and a limit well above the number of stores (1,096 in December 2026)
        let f = json!({"location": {"latitude": 52.1, "longitude": 5.3}});
        Ok(gql(q, json!({"f": f, "n": 5000}))?["storesSearch"]["result"].clone())
    })?;
    Ok(r.as_array().cloned().unwrap_or_default())
}

/// A Dutch postal code: 4 digits, then 2 letters ("3584 AA" or "3584aa").
pub fn valid_postal_code(pc: &str) -> bool {
    let s: Vec<char> = pc.chars().filter(|c| !c.is_whitespace()).collect();
    s.len() == 6 && s[..4].iter().all(char::is_ascii_digit) && s[4..].iter().all(char::is_ascii_alphabetic)
}

fn store_file() -> PathBuf {
    config_dir().join("store.json")
}

/// The postal code last used for stores, kept on this machine (mode 600).
pub fn saved_postal_code() -> Option<String> {
    let v: Value = serde_json::from_str(&fs::read_to_string(store_file()).ok()?).ok()?;
    v["postalCode"].as_str().map(str::to_string)
}

pub fn forget_postal_code() {
    let _ = fs::remove_file(store_file());
}

pub fn save_postal_code(pc: &str) {
    let pc: String = pc.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase();
    let _ = write_private(&store_file(), &json!({ "postalCode": pc }).to_string());
}

fn card_file() -> PathBuf {
    config_dir().join("card.json")
}

/// The Bonuskaart number of the logged-in account (13 digits, EAN-13).
pub fn bonus_card() -> Result<Option<String>> {
    let d = gql_timeout("{ member { cards { bonus } } }", json!({}), 8.0)?;
    Ok(d["member"]["cards"]["bonus"].as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

/// The card number kept on this machine, so the barcode also works without a connection.
pub fn saved_card() -> Option<String> {
    let v: Value = serde_json::from_str(&fs::read_to_string(card_file()).ok()?).ok()?;
    v["bonus"].as_str().map(str::to_string)
}

pub fn save_card(number: &str) {
    let _ = write_private(&card_file(), &json!({ "bonus": number }).to_string());
}

pub fn forget_card() {
    let _ = fs::remove_file(card_file());
}

pub fn member_name(m: &Value) -> String {
    [m["name"]["first"].as_str(), m["name"]["last"].as_str()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------------------------- cart

/// The cart as last seen by this process, and when. Every cart change returns the new cart, so this is
/// usually current. Kept in memory only: it's personal, and may change in the AH app at any moment.
static BASKET: std::sync::Mutex<Option<(f64, Value)>> = std::sync::Mutex::new(None);

/// How old the remembered cart may be before an action that changes the cart uses it.
const BASKET_FOR_CHANGES: f64 = 20.0;
/// How old it may be for display only (the shell prompt, "2 in your cart").
const BASKET_FOR_DISPLAY: f64 = 300.0;

fn remember_basket(b: &Value) {
    if let Ok(mut m) = BASKET.lock() {
        *m = Some((now(), b.clone()));
    }
}

fn remembered_basket(max_age: f64) -> Option<Value> {
    if crate::cache::fresh_requested() {
        return None;
    }
    let m = BASKET.lock().ok()?;
    m.as_ref().filter(|(t, _)| now() - t < max_age).map(|(_, b)| b.clone())
}

/// The cart, remembered for a few seconds (for actions that change it).
pub fn basket() -> Result<Value> {
    if let Some(b) = remembered_basket(BASKET_FOR_CHANGES) {
        crate::cache::log("cache basket");
        return Ok(b);
    }
    basket_refresh()
}

/// The cart as remembered, without asking AH: recent enough to base a change on.
pub fn remembered_basket_for_changes() -> Option<Value> {
    remembered_basket(BASKET_FOR_CHANGES)
}

/// The cart as remembered, without asking AH: recent enough to show.
pub fn remembered_basket_for_display() -> Option<Value> {
    remembered_basket(BASKET_FOR_DISPLAY)
}

/// The cart, for showing only: may be a few minutes old.
pub fn basket_for_display() -> Result<Value> {
    if let Some(b) = remembered_basket(BASKET_FOR_DISPLAY) {
        crate::cache::log("cache basket");
        return Ok(b);
    }
    basket_refresh()
}

/// The cart, always fetched.
pub fn basket_refresh() -> Result<Value> {
    let b = gql(&format!("{{ basket {{ {} }} }}", basket_fields()), json!({}))?["basket"].clone();
    remember_basket(&b);
    Ok(b)
}

/// The summary of the cart as last seen by this process, however old (for the app's header).
pub fn remembered_summary() -> Option<Value> {
    BASKET.lock().ok()?.as_ref().map(|(_, b)| b["summary"].clone())
}

/// Quantity and total for the app's header: from the remembered cart when there is one.
pub fn basket_summary(timeout: f64) -> Result<Value> {
    if let Some(b) = remembered_basket(BASKET_FOR_DISPLAY) {
        crate::cache::log("cache basket summary");
        return Ok(b["summary"].clone());
    }
    let d = gql_timeout("{ basket { summary { quantity price { totalPrice { amount } } } } }", json!({}), timeout)?;
    Ok(d["basket"]["summary"].clone())
}

fn basket_mutation(name: &str, items: &[(u64, i64)]) -> Result<Value> {
    let q = format!(
        "mutation($i: [BasketMutation!]!) {{ {name}(items: $i) {{ status result {{ {} }} }} }}",
        basket_fields()
    );
    let input: Vec<Value> = items.iter().map(|(id, q)| json!({"id": id, "quantity": q})).collect();
    let r = gql(&q, json!({"i": input}))?[name].clone();
    if r["status"] != "SUCCESS" {
        return Err(ApiError::Other(format!("Updating the cart failed ({})", r["status"])));
    }
    remember_basket(&r["result"]);
    Ok(r["result"].clone())
}

/// Increase quantities: items is [(product_id, quantity_to_add)].
pub fn basket_add(items: &[(u64, i64)]) -> Result<Value> {
    basket_mutation("basketItemsAdd", items)
}

/// Set absolute quantities; 0 removes the item.
pub fn basket_set(items: &[(u64, i64)]) -> Result<Value> {
    basket_mutation("basketItemsUpdate", items)
}

// ------------------------------------------------------------------------- product helpers

pub fn id(p: &Value) -> u64 {
    p["id"].as_u64().unwrap_or(0)
}

pub fn title(p: &Value) -> &str {
    p["title"].as_str().unwrap_or("?")
}

/// A real discount (not just a label like 'Feestfavoriet').
pub fn is_deal(p: &Value) -> bool {
    p["priceV2"]["discount"]["type"].as_str().is_some()
}

pub fn deal_text(p: &Value) -> Option<&str> {
    p["priceV2"]["discount"]["description"].as_str()
}

pub fn nutriscore(p: &Value) -> Option<String> {
    p["icons"].as_array()?.iter().filter_map(Value::as_str).find_map(|i| i.strip_prefix("NUTRISCORE_").map(str::to_string))
}

pub fn price_now(p: &Value) -> Option<f64> {
    p["priceV2"]["now"]["amount"].as_f64()
}

pub fn price_was(p: &Value) -> Option<f64> {
    p["priceV2"]["was"]["amount"].as_f64()
}

pub fn unit_price(p: &Value) -> Option<f64> {
    p["priceV2"]["unitInfo"]["price"]["amount"].as_f64()
}

pub fn orderable(p: &Value) -> bool {
    p["availability"]["isOrderable"] != Value::Bool(false)
}

pub fn web_url(id: u64) -> String {
    format!("https://www.ah.nl/producten/product/wi{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_codes() {
        assert_eq!(extract_code("appie://login-exit?code=abc123def&x=1").as_deref(), Some("abc123def"));
        assert_eq!(extract_code("  Zt9-k_ab12 ").as_deref(), Some("Zt9-k_ab12"));
        assert_eq!(extract_code("code=a%2Fb12345").as_deref(), Some("a/b12345"));
        assert_eq!(extract_code("hello world"), None);
    }

    #[test]
    fn extract_code_edge_cases() {
        assert_eq!(extract_code("https://x/?a=1&code=xyz98765#frag").as_deref(), Some("xyz98765"));
        assert_eq!(extract_code("short"), None, "bare codes need 8+ characters");
        assert_eq!(extract_code(""), None);
        assert_eq!(extract_code("abc def ghijkl"), None);
    }

    #[test]
    fn percent_decodes() {
        assert_eq!(percent_decode("a%20b%2Fc"), "a b/c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
    }

    #[test]
    fn urlencodes() {
        assert_eq!(urlencode("hagelslag puur"), "hagelslag+puur");
        assert_eq!(urlencode("a-b_c.d~e"), "a-b_c.d~e");
        assert_eq!(urlencode("café&x=1"), "caf%C3%A9%26x%3D1");
        assert_eq!(percent_decode(&urlencode("kaas/48+")), "kaas/48+");
    }

    #[test]
    fn adds_expiry() {
        let before = now();
        let d = with_expiry(json!({"access_token": "t", "expires_in": 600}));
        let exp = d["expires_at"].as_f64().unwrap();
        assert!(exp >= before + 600.0 && exp <= now() + 600.0);
        assert_eq!(d["access_token"], "t");
        let d = with_expiry(json!({}));
        assert!(d["expires_at"].as_f64().unwrap() <= now());
    }

    fn sample() -> Value {
        json!({
            "id": 1607,
            "title": "AH Hagelslag puur",
            "priceV2": {
                "now": {"amount": 2.19},
                "was": {"amount": 2.79},
                "unitInfo": {"price": {"amount": 5.48}},
                "discount": {"type": "BONUS", "description": "2e halve prijs"}
            },
            "icons": ["VEGAN", "NUTRISCORE_E"],
            "availability": {"isOrderable": true}
        })
    }

    #[test]
    fn reads_product_fields() {
        let p = sample();
        assert_eq!(id(&p), 1607);
        assert_eq!(title(&p), "AH Hagelslag puur");
        assert!(is_deal(&p));
        assert_eq!(deal_text(&p), Some("2e halve prijs"));
        assert_eq!(nutriscore(&p).as_deref(), Some("E"));
        assert_eq!(price_now(&p), Some(2.19));
        assert_eq!(price_was(&p), Some(2.79));
        assert_eq!(unit_price(&p), Some(5.48));
        assert!(orderable(&p));
        assert_eq!(web_url(id(&p)), "https://www.ah.nl/producten/product/wi1607");
    }

    #[test]
    fn product_fields_have_safe_defaults() {
        let p = json!({});
        assert_eq!(id(&p), 0);
        assert_eq!(title(&p), "?");
        assert!(!is_deal(&p));
        assert_eq!(deal_text(&p), None);
        assert_eq!(nutriscore(&p), None);
        assert_eq!(price_now(&p), None);
        assert!(orderable(&p), "unknown availability counts as orderable");
        assert!(!orderable(&json!({"availability": {"isOrderable": false}})));
        // a label without a discount type is not a deal
        assert!(!is_deal(&json!({"priceV2": {"discount": {"description": "Feestfavoriet"}}})));
    }

    #[test]
    fn search_keys_ignore_case_and_spacing() {
        let a = search_key(&json!({"query": "  Hagelslag   Puur ", "page": 0, "size": 20}));
        let b = search_key(&json!({"query": "hagelslag puur", "page": 0, "size": 20}));
        assert_eq!(a, b);
        assert_ne!(a, search_key(&json!({"query": "hagelslag puur", "page": 1, "size": 20})));
        assert_ne!(a, search_key(&json!({"query": "hagelslag puur", "page": 0, "size": 20, "bonus": "ALL"})));
    }

    #[test]
    fn writes_private_files() {
        let dir = std::env::temp_dir().join(format!("ah-cli-test-{}", std::process::id()));
        let file = dir.join("nested").join("session.json");
        write_private(&file, "{\"a\":1}").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}");
        write_private(&file, "{}").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
        assert!(!file.with_extension("tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
