//! Caching of AH's responses, so repeated questions don't reach AH's servers.
//!
//! Two layers: memory (this process: the shell and full-screen views) and disk (shared by every `ah`
//! process, for public data only). Every entry has a lifetime that fits how fast the data changes, and
//! anything with prices or offers also expires when a new bonus week starts (Monday 00:00). When AH can't
//! be reached, or has asked us to slow down, older cached data is shown instead, clearly marked.
//! Personal data (the cart, the account) never goes to disk.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use serde_json::{Value, json};

use crate::api::{self, ApiError, now};

/// How long one kind of data may be served from the cache.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    pub name: &'static str,
    /// Seconds.
    pub ttl: f64,
    /// Also keep it on disk, for other `ah` processes (public data only).
    pub disk: bool,
    /// Expire at the start of a new bonus week (prices and offers change then).
    pub weekly: bool,
}

const HOUR: f64 = 3600.0;
const DAY: f64 = 24.0 * HOUR;

/// Search results: prices change rarely within a day, and every page view would otherwise be a request.
pub const SEARCH: Policy = Policy { name: "search", ttl: HOUR, disk: true, weekly: true };
/// Product details and the products of an offer.
pub const PRODUCT: Policy = Policy { name: "product", ttl: 6.0 * HOUR, disk: true, weekly: true };
/// This week's offers. Logged in they can include personal offers, so the key includes the account scope
/// and the cache is cleared at login and logout.
pub const OFFERS: Policy = Policy { name: "offers", ttl: 6.0 * HOUR, disk: true, weekly: true };
/// Your purchase history ("Eerder gekocht"): personal, so in memory only, for this process.
pub const BOUGHT: Policy = Policy { name: "bought", ttl: 10.0 * 60.0, disk: false, weekly: false };
/// Allerhande recipes: public, and they rarely change.
pub const RECIPES: Policy = Policy { name: "recipes", ttl: DAY, disk: true, weekly: false };
/// Stores near a postal code, with their opening hours (holiday hours are announced days ahead).
pub const STORES: Policy = Policy { name: "stores", ttl: 12.0 * HOUR, disk: true, weekly: false };
/// Every store, for the map: one request (about 270 KB) for all 1,100 of them.
pub const ALL_STORES: Policy = Policy { name: "allstores", ttl: DAY, disk: true, weekly: false };
/// Category facets for a search.
pub const FACETS: Policy = Policy { name: "facets", ttl: DAY, disk: true, weekly: false };
/// Search suggestions for shell completion: words for product names hardly ever change.
pub const SUGGEST: Policy = Policy { name: "suggest", ttl: 7.0 * DAY, disk: true, weekly: false };

/// How old cached data may be to stand in when AH can't be reached.
const STALE_MAX: f64 = 7.0 * DAY;
/// Most entries kept in memory and on disk.
const MEMORY_MAX: usize = 500;
const DISK_MAX: usize = 3000;

// ------------------------------------------------------------------------- switches

static FRESH: AtomicBool = AtomicBool::new(false);

/// Skip the cache for reading (`--fresh`, Ctrl-R in lists); answers are still stored. Returns the
/// previous setting.
pub fn set_fresh(on: bool) -> bool {
    FRESH.swap(on, Ordering::Relaxed)
}

fn fresh() -> bool {
    FRESH.load(Ordering::Relaxed) || std::env::var_os("AH_NO_CACHE").is_some()
}

/// Whether the user asked for fresh data (for caches outside this module, like the remembered cart).
pub fn fresh_requested() -> bool {
    fresh()
}

// ------------------------------------------------------------------------- where data came from

/// Where the data of the last cached call came from, so views can say "prices from 14:05".
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Network,
    /// From the cache, this many seconds old.
    Cache(f64),
    /// AH couldn't be reached: older data, this many seconds old.
    Stale(f64),
}

static LAST: Mutex<Option<Source>> = Mutex::new(None);

fn note(s: Source) {
    if let Ok(mut l) = LAST.lock() {
        // within one view the oldest data counts
        let older = |a: Source, b: Source| match (a, b) {
            (Source::Stale(_), _) => a,
            (_, Source::Stale(_)) => b,
            (Source::Cache(x), Source::Cache(y)) => Source::Cache(x.max(y)),
            (Source::Cache(_), _) => a,
            _ => b,
        };
        *l = Some(l.map_or(s, |prev| older(prev, s)));
    }
}

/// The oldest source since the last call (and forget it).
pub fn take_source() -> Option<Source> {
    LAST.lock().ok().and_then(|mut l| l.take())
}

/// A short note for data that isn't current, or None.
pub fn source_note(s: Option<Source>) -> Option<String> {
    match s? {
        Source::Stale(age) => Some(format!("offline: showing data from {}", clock(now() - age))),
        Source::Cache(age) if age >= 120.0 => Some(format!("prices from {} (cached) · Ctrl-R refreshes", clock(now() - age))),
        _ => None,
    }
}

// ------------------------------------------------------------------------- request log

/// With AH_LOG_REQUESTS=<file>, every request and cache hit is appended to that file, so anyone can see
/// exactly what is sent. Never tokens or request bodies.
pub fn log(line: &str) {
    let Some(path) = std::env::var_os("AH_LOG_REQUESTS") else { return };
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{:.3} {line}", now());
    }
}

// ------------------------------------------------------------------------- time

#[cfg(unix)]
fn local(t: f64) -> libc::tm {
    let tt = t as libc::time_t;
    // SAFETY: localtime_r only writes into the tm we pass
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&tt, &mut tm);
        tm
    }
}

/// Start of the bonus week (Monday 00:00 local time) that `t` falls in.
pub fn week_start(t: f64) -> f64 {
    #[cfg(unix)]
    {
        let tm = local(t);
        let into_day = (tm.tm_hour * 3600 + tm.tm_min * 60 + tm.tm_sec) as f64 + t.fract();
        t - ((tm.tm_wday + 6) % 7) as f64 * DAY - into_day
    }
    #[cfg(not(unix))]
    {
        // 1970-01-01 was a Thursday; UTC is close enough here
        let days = (t / DAY).floor();
        (days - (days + 3.0).rem_euclid(7.0)) * DAY
    }
}

/// "2026-12-21" for a time, in local time.
pub fn iso_date(t: f64) -> String {
    #[cfg(unix)]
    {
        let tm = local(t);
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
    }
    #[cfg(not(unix))]
    {
        let z = (t / DAY).floor() as i64 + 719_468;
        let doe = z.rem_euclid(146_097);
        let era = z.div_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
        format!("{y:04}-{m:02}-{d:02}")
    }
}

/// "14:05" for a time, in local time, whatever day it is.
pub fn hour_minute(t: f64) -> String {
    #[cfg(unix)]
    {
        let tm = local(t);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
    #[cfg(not(unix))]
    {
        let s = (t.rem_euclid(DAY)) as u64;
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    }
}

/// "22 dec" for a time.
pub fn date(t: f64) -> String {
    const MONTHS: [&str; 12] = ["jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec"];
    #[cfg(unix)]
    {
        let tm = local(t);
        format!("{} {}", tm.tm_mday, MONTHS[tm.tm_mon.clamp(0, 11) as usize])
    }
    #[cfg(not(unix))]
    {
        // days since 1970 to a civil date (UTC)
        let z = (t / DAY).floor() as i64 + 719_468;
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        format!("{d} {}", MONTHS[(m - 1) as usize])
    }
}

/// "14:05" for a time today, "ma 14:05" for another day.
pub fn clock(t: f64) -> String {
    #[cfg(unix)]
    {
        let tm = local(t);
        let today = local(now());
        let hm = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
        if tm.tm_yday == today.tm_yday && tm.tm_year == today.tm_year {
            hm
        } else {
            let days = ["zo", "ma", "di", "wo", "do", "vr", "za"];
            format!("{} {hm}", days[tm.tm_wday.clamp(0, 6) as usize])
        }
    }
    #[cfg(not(unix))]
    {
        format!("{} min ago", ((now() - t) / 60.0).round())
    }
}

fn valid(t: f64, at: f64, p: &Policy) -> bool {
    let age = at - t;
    (-60.0..p.ttl).contains(&age) && (!p.weekly || t >= week_start(at))
}

// ------------------------------------------------------------------------- memory

type Entries = HashMap<String, (f64, Value)>;

fn memory() -> &'static Mutex<Entries> {
    static M: OnceLock<Mutex<Entries>> = OnceLock::new();
    M.get_or_init(Default::default)
}

fn remember(map: &mut Entries, key: String, t: f64, v: Value) {
    if map.len() >= MEMORY_MAX
        && !map.contains_key(&key)
        && let Some(oldest) = map.iter().min_by(|a, b| a.1.0.total_cmp(&b.1.0)).map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.insert(key, (t, v));
}

// ------------------------------------------------------------------------- disk

fn disk_dir() -> PathBuf {
    api::cache_dir().join("api")
}

/// How many answers are cached on disk (for the welcome screen).
pub fn disk_entries() -> usize {
    std::fs::read_dir(disk_dir()).map(|d| d.filter_map(Result::ok).count()).unwrap_or(0)
}

/// FNV-1a: a stable file name for a key (std's hasher may change between Rust versions).
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

fn disk_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{:016x}.json", fnv(key)))
}

fn read_disk(dir: &Path, key: &str) -> Option<(f64, Value)> {
    let v: Value = serde_json::from_str(&fs::read_to_string(disk_path(dir, key)).ok()?).ok()?;
    // the key is stored too, in case two keys ever share a file name
    (v["k"] == key).then(|| (v["t"].as_f64().unwrap_or(0.0), v["v"].clone()))
}

fn write_disk(dir: &Path, key: &str, t: f64, v: &Value) {
    let _ = api::write_private(&disk_path(dir, key), &json!({"k": key, "t": t, "v": v}).to_string());
}

/// Drop entries too old to be of any use, and the oldest beyond DISK_MAX. Once per process.
fn prune(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs_f64(STALE_MAX);
    let excess = files.len().saturating_sub(DISK_MAX);
    for (i, (t, path)) in files.iter().enumerate() {
        if i < excess || *t < cutoff {
            let _ = fs::remove_file(path);
        }
    }
}

// ------------------------------------------------------------------------- the cache

/// The cache key: what is asked, by whom (anonymous or logged in), and the request itself.
pub fn key(p: &Policy, request: &Value) -> String {
    let scope = if api::is_logged_in() { "user" } else { "anon" };
    format!("{}|{scope}|{request}", p.name)
}

fn lookup(p: &Policy, key: &str, accept: impl Fn(f64) -> bool) -> Option<(f64, Value)> {
    if let Some((t, v)) = memory().lock().ok()?.get(key).filter(|(t, _)| accept(*t)).cloned() {
        return Some((t, v));
    }
    if !p.disk {
        return None;
    }
    let (t, v) = read_disk(&disk_dir(), key).filter(|(t, _)| accept(*t))?;
    if let Ok(mut m) = memory().lock() {
        remember(&mut m, key.to_string(), t, v.clone());
    }
    Some((t, v))
}

fn store(p: &Policy, key: &str, v: &Value) {
    if v.is_null() {
        return;
    }
    let t = now();
    if let Ok(mut m) = memory().lock() {
        remember(&mut m, key.to_string(), t, v.clone());
    }
    if p.disk {
        static PRUNED: Once = Once::new();
        let dir = disk_dir();
        PRUNED.call_once(|| prune(&dir));
        write_disk(&dir, key, t, v);
    }
}

/// The answer from the cache when it's still good, otherwise from `fetch` (and then cached). When
/// AH can't be reached or asks to slow down, data up to a week old stands in, marked as such.
pub fn get(p: &Policy, key: &str, fetch: impl FnOnce() -> api::Result<Value>) -> api::Result<Value> {
    let at = now();
    if !fresh()
        && let Some((t, v)) = lookup(p, key, |t| valid(t, at, p))
    {
        log(&format!("cache {} ({:.0}s old)", p.name, at - t));
        note(Source::Cache(at - t));
        return Ok(v);
    }
    match fetch() {
        Ok(v) => {
            store(p, key, &v);
            note(Source::Network);
            Ok(v)
        }
        Err(ApiError::Unavailable(msg)) => match lookup(p, key, |t| at - t < STALE_MAX) {
            Some((t, v)) => {
                log(&format!("stale {} ({:.0}s old): {msg}", p.name, at - t));
                note(Source::Stale(at - t));
                Ok(v)
            }
            None => Err(ApiError::Unavailable(msg)),
        },
        Err(e) => Err(e),
    }
}

/// Forget everything (at login and logout: offers can be personal).
pub fn clear() {
    if let Ok(mut m) = memory().lock() {
        m.clear();
    }
    let _ = fs::remove_dir_all(disk_dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEM: Policy = Policy { name: "test", ttl: 60.0, disk: false, weekly: false };

    #[test]
    fn serves_from_memory_until_it_expires() {
        let k = format!("test-{}", fnv("serves"));
        let calls = std::cell::Cell::new(0);
        let fetch = || {
            calls.set(calls.get() + 1);
            Ok(json!({"n": 1}))
        };
        assert_eq!(get(&MEM, &k, fetch).unwrap()["n"], 1);
        assert_eq!(get(&MEM, &k, fetch).unwrap()["n"], 1);
        assert_eq!(calls.get(), 1, "second call from the cache");
        // an entry older than the ttl is fetched again
        memory().lock().unwrap().get_mut(&k).unwrap().0 -= 61.0;
        get(&MEM, &k, fetch).unwrap();
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn falls_back_to_old_data_when_ah_is_unreachable() {
        let k = format!("test-{}", fnv("stale"));
        get(&MEM, &k, || Ok(json!(42))).unwrap();
        memory().lock().unwrap().get_mut(&k).unwrap().0 -= 3600.0; // expired, but less than a week old
        let _ = take_source();
        let v = get(&MEM, &k, || Err(ApiError::Unavailable("offline".into()))).unwrap();
        assert_eq!(v, json!(42));
        assert!(matches!(take_source(), Some(Source::Stale(age)) if age >= 3600.0));
        // other errors are not hidden
        assert!(get(&MEM, &k, || Err(ApiError::Other("bad query".into()))).is_err());
        // nothing cached at all: the error comes through
        assert!(get(&MEM, "test-never", || Err(ApiError::Unavailable("offline".into()))).is_err());
    }

    #[test]
    fn errors_and_nulls_are_not_cached() {
        let k = format!("test-{}", fnv("null"));
        get(&MEM, &k, || Ok(Value::Null)).unwrap();
        assert!(memory().lock().unwrap().get(&k).is_none());
    }

    #[test]
    fn memory_is_bounded() {
        let mut m = Entries::new();
        for i in 0..MEMORY_MAX + 20 {
            remember(&mut m, format!("k{i}"), i as f64, json!(i));
        }
        assert_eq!(m.len(), MEMORY_MAX);
        assert!(!m.contains_key("k0"), "oldest dropped first");
        assert!(m.contains_key(&format!("k{}", MEMORY_MAX + 19)));
    }

    #[test]
    fn disk_entries_round_trip_and_check_their_key() {
        let dir = std::env::temp_dir().join(format!("ah-cli-cache-test-{}", std::process::id()));
        write_disk(&dir, "a", 123.0, &json!({"x": 1}));
        assert_eq!(read_disk(&dir, "a"), Some((123.0, json!({"x": 1}))));
        assert_eq!(read_disk(&dir, "b"), None);
        // a file whose stored key differs (a hash collision) is not used
        fs::write(disk_path(&dir, "c"), json!({"k": "other", "t": 1.0, "v": 1}).to_string()).unwrap();
        assert_eq!(read_disk(&dir, "c"), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_names_are_stable() {
        assert_eq!(fnv(""), 0xcbf29ce484222325);
        assert_eq!(fnv("a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn weeks_start_on_monday_at_midnight() {
        // mid-January and mid-July 2026, away from daylight saving changes
        for t in [1_768_478_400.0, 1_784_116_800.0] {
            let ws = week_start(t);
            assert!(ws <= t && t - ws < 7.0 * DAY);
            #[cfg(unix)]
            {
                let tm = local(ws);
                assert_eq!((tm.tm_wday, tm.tm_hour, tm.tm_min, tm.tm_sec), (1, 0, 0, 0));
            }
        }
    }

    #[test]
    fn weekly_data_expires_with_the_bonus_week() {
        let weekly = Policy { weekly: true, ttl: 30.0 * DAY, ..MEM };
        let monday = week_start(1_768_478_400.0);
        assert!(valid(monday + 10.0, monday + 3600.0, &weekly));
        assert!(!valid(monday - 10.0, monday + 3600.0, &weekly), "from last week");
        assert!(valid(monday - 10.0, monday + 3600.0, &Policy { weekly: false, ..weekly }));
        assert!(!valid(monday, monday + 31.0 * DAY, &weekly), "past its ttl");
    }

    #[test]
    fn notes_only_for_old_or_offline_data() {
        assert_eq!(source_note(None), None);
        assert_eq!(source_note(Some(Source::Network)), None);
        assert_eq!(source_note(Some(Source::Cache(30.0))), None);
        assert!(source_note(Some(Source::Cache(600.0))).unwrap().contains("cached"));
        assert!(source_note(Some(Source::Stale(600.0))).unwrap().starts_with("offline"));
    }
}
