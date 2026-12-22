//! The store map: every AH store on a map of the Netherlands, drawn with braille characters (each character
//! cell holds 2 × 4 dots), so it works in any terminal with a Unicode font.
//!
//! Plus and minus (or the mouse wheel) zoom, the arrow keys (or dragging) move, / finds a town, street, postal
//! code or store and Enter jumps to it, Tab goes from store to store, and Enter (or a second click on a store)
//! shows its address and opening hours.
//!
//! The coast and borders come from Natural Earth (public domain), simplified, in `map_outline.txt`. Roads, water
//! and place names come from OpenStreetMap (© OpenStreetMap contributors, ODbL), in `map_osm.txt.gz`, made by
//! `scripts/osm-map.py`. The stores come from one cached request ([`api::all_stores`]): moving around the map
//! sends nothing.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
use crossterm::execute;
use serde_json::Value;

use crate::api;
use crate::app::{self, Global};
use crate::tui::{self, Exit};
use crate::ui::{self, BOLD, DIM, RED, c};

const OUTLINE: &str = include_str!("map_outline.txt");
const OSM: &[u8] = include_bytes!("map_osm.txt.gz");
/// Shown on the map, as the OpenStreetMap license asks.
pub const OSM_CREDIT: &str = "© OpenStreetMap contributors";

/// The latitude the map is drawn true to: east-west distances shrink with the cosine of the latitude.
const LAT_REF: f64 = 52.2;
/// The whole-country view: south, north, west, east.
const COUNTRY: (f64, f64, f64, f64) = (50.74, 53.56, 3.33, 7.24);
/// Dots per degree of latitude: from a bit more than the country to about 2 m a dot.
const MIN_SCALE: f64 = 20.0;
const MAX_SCALE: f64 = 50_000.0;
/// From this zoom on (about 450 m a character) stores show as markers instead of dots.
const MARKER_SCALE: f64 = 500.0;
/// From this zoom on (about 180 m a character) stores have their names next to them, where they fit; before
/// that, towns have theirs.
const LABEL_SCALE: f64 = 1_200.0;
/// The zoom a store or postal code is shown at after a jump (about 4 km across a 100-column map).
const STORE_SCALE: f64 = 5_000.0;
const METERS_PER_DEGREE: f64 = 111_320.0;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

fn k() -> f64 {
    LAT_REF.to_radians().cos()
}

// ------------------------------------------------------------------------- data

struct Line {
    /// The Dutch coast or border (drawn brighter), or a neighbour's.
    home: bool,
    /// (longitude, latitude)
    points: Vec<(f64, f64)>,
}

fn outline() -> Vec<Line> {
    OUTLINE
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.split_whitespace();
            let home = parts.next() == Some("N");
            let points = parts
                .filter_map(|p| p.split_once(','))
                .filter_map(|(x, y)| Some((x.parse::<f64>().ok()? / 1e4, y.parse::<f64>().ok()? / 1e4)))
                .collect();
            Line { home, points }
        })
        .collect()
}

// ------------------------------------------------------------------------- OpenStreetMap

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Feat {
    Motorway,
    Trunk,
    Primary,
    /// Provincial and town through roads.
    Secondary,
    /// District roads, a town's main streets.
    Tertiary,
    River,
    Canal,
    Lake,
}

impl Feat {
    /// Shown from this zoom on (dots per degree; the whole country is about 45).
    fn min_scale(self) -> f64 {
        match self {
            Feat::Motorway | Feat::Lake => 0.0,
            // the whole country would drown in rivers: they come in with the first zoom step
            Feat::River => 70.0,
            Feat::Trunk => 90.0,
            Feat::Canal => 150.0,
            Feat::Primary => 280.0,
            Feat::Secondary => 400.0,
            Feat::Tertiary => 900.0,
        }
    }

    /// Drawing order: what's higher wins a character's colour.
    fn layer(self) -> u8 {
        match self {
            Feat::Lake | Feat::River | Feat::Canal => 2,
            Feat::Secondary | Feat::Tertiary => 3,
            Feat::Primary | Feat::Trunk => 4,
            Feat::Motorway => 5,
        }
    }

    fn color(self) -> &'static str {
        match self {
            Feat::Lake | Feat::River | Feat::Canal => WATER_COLOR,
            Feat::Primary => "38;2;125;118;92",
            Feat::Secondary => "38;2;105;102;90",
            Feat::Tertiary => "38;2;78;82;92",
            Feat::Trunk => "38;2;175;130;85",
            Feat::Motorway => "38;2;200;95;85",
        }
    }

    fn is_road(self) -> bool {
        matches!(self, Feat::Motorway | Feat::Trunk | Feat::Primary | Feat::Secondary | Feat::Tertiary)
    }
}

/// west, south, east, north, in degrees.
type Bounds = (f64, f64, f64, f64);

struct Feature {
    feat: Feat,
    /// A road's number (A2, N201) or a river's, canal's or lake's name.
    label: String,
    /// (longitude, latitude)
    points: Vec<(f64, f64)>,
    bbox: Bounds,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlaceKind {
    City,
    Town,
    Village,
}

struct Place {
    name: String,
    kind: PlaceKind,
    lat: f64,
    lon: f64,
}

/// A road number like A2, N201 or S100 (shown as a sign), not a street name.
fn is_road_number(label: &str) -> bool {
    let mut c = label.chars();
    matches!(c.next(), Some('A' | 'N' | 'S')) && c.next().is_some_and(|d| d.is_ascii_digit())
}

/// The roads, water and places built into ah (see `scripts/osm-map.py` for the format).
fn osm() -> (Vec<Feature>, Vec<Place>) {
    let mut text = String::new();
    let _ = std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(OSM), &mut text);
    parse_osm(&text)
}

fn parse_osm(text: &str) -> (Vec<Feature>, Vec<Place>) {
    let (mut features, mut places) = (vec![], vec![]);
    let pair = |p: &str| -> Option<(i64, i64)> {
        let (x, y) = p.split_once(',')?;
        Some((x.parse().ok()?, y.parse().ok()?))
    };
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut f = line.splitn(4, '\t');
        let (Some(kind), Some(class), Some(label), Some(coords)) = (f.next(), f.next(), f.next(), f.next()) else { continue };
        if kind == "P" {
            let Some((x, y)) = pair(coords) else { continue };
            let kind = match class {
                "c" => PlaceKind::City,
                "t" => PlaceKind::Town,
                _ => PlaceKind::Village,
            };
            places.push(Place { name: label.to_string(), kind, lat: y as f64 / 1e5, lon: x as f64 / 1e5 });
            continue;
        }
        let feat = match (kind, class) {
            ("R", "m") => Feat::Motorway,
            ("R", "t") => Feat::Trunk,
            ("R", "s") => Feat::Secondary,
            ("R", "q") => Feat::Tertiary,
            ("R", _) => Feat::Primary,
            ("W", "r") => Feat::River,
            ("W", "c") => Feat::Canal,
            _ => Feat::Lake,
        };
        // the first point whole, every next one relative to the one before
        let (mut x, mut y) = (0i64, 0i64);
        let mut points = vec![];
        for (i, p) in coords.split(' ').filter_map(pair).enumerate() {
            if i == 0 {
                (x, y) = p;
            } else {
                x += p.0;
                y += p.1;
            }
            points.push((x as f64 / 1e5, y as f64 / 1e5));
        }
        if points.len() < 2 {
            continue;
        }
        let bbox = points.iter().fold((f64::MAX, f64::MAX, f64::MIN, f64::MIN), |b, &(x, y)| (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y)));
        features.push(Feature { feat, label: label.to_string(), points, bbox });
    }
    (features, places)
}

/// Metres between two points (flat earth: fine within the country).
fn meters(a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = (a.1 - b.1) * k() * METERS_PER_DEGREE;
    let dy = (a.0 - b.0) * METERS_PER_DEGREE;
    (dx * dx + dy * dy).sqrt()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Supermarket,
    ToGo,
    Xl,
}

impl Kind {
    fn of(s: &Value) -> Kind {
        match s["storeType"].as_str() {
            Some("TOGO") => Kind::ToGo,
            Some("XL") => Kind::Xl,
            _ => Kind::Supermarket,
        }
    }

    fn color(self) -> &'static str {
        match self {
            Kind::Supermarket => "1;38;2;0;160;226",
            Kind::ToGo => "1;38;2;80;220;140",
            Kind::Xl => "1;38;2;255;121;0",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Supermarket => "supermarket",
            Kind::ToGo => "AH to go",
            Kind::Xl => "AH XL",
        }
    }
}

struct Store {
    lat: f64,
    lon: f64,
    kind: Kind,
    /// "Twijnstraat" for "Utrecht Twijnstraat" in Utrecht: the name without its town, for labels.
    short: String,
    city: String,
    /// Lower-case name, street, town and postal code, to search in.
    text: String,
    value: Value,
}

fn stores_from(values: Vec<Value>) -> Vec<Store> {
    values
        .into_iter()
        .filter_map(|v| {
            let lat = v["geoLocation"]["latitude"].as_f64()?;
            let lon = v["geoLocation"]["longitude"].as_f64()?;
            let name = v["name"].as_str().unwrap_or("").to_string();
            let a = &v["address"];
            let city = a["city"].as_str().unwrap_or("").to_string();
            let short = name.strip_prefix(&city).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&name).to_string();
            let text = normalize(&format!(
                "{name} {} {} {city} {}",
                a["street"].as_str().unwrap_or(""),
                a["houseNumber"].as_str().unwrap_or(""),
                a["postalCode"].as_str().unwrap_or("")
            ));
            Some(Store { lat, lon, kind: Kind::of(&v), short, city, text, value: v })
        })
        .collect()
}

/// Lower case, without accents and with single spaces, so "den haag" finds "Den Haag" and "s-hertogenbosch"
/// finds "'s-Hertogenbosch".
fn normalize(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|ch| match ch {
            'à' | 'á' | 'â' | 'ä' | 'À' | 'Á' | 'Â' | 'Ä' => 'a',
            'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
            'ò' | 'ó' | 'ô' | 'ö' | 'Ò' | 'Ó' | 'Ô' | 'Ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
            '\'' | '’' => ' ',
            other => other.to_ascii_lowercase(),
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------------- projection

/// What part of the world is on screen: its centre, and how many dots one degree of latitude spans.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Viewport {
    lat: f64,
    lon: f64,
    scale: f64,
}

impl Viewport {
    /// The view that shows the box south..north × west..east in `w` × `h` dots.
    fn fit(south: f64, north: f64, west: f64, east: f64, w: f64, h: f64) -> Viewport {
        let sx = w / ((east - west) * k()).max(1e-6);
        let sy = h / (north - south).max(1e-6);
        Viewport { lat: (south + north) / 2.0, lon: (west + east) / 2.0, scale: sx.min(sy).clamp(MIN_SCALE, MAX_SCALE) }
    }

    fn dots_of(self, lat: f64, lon: f64, w: f64, h: f64) -> (f64, f64) {
        ((lon - self.lon) * k() * self.scale + w / 2.0, (self.lat - lat) * self.scale + h / 2.0)
    }

    fn geo_of(self, x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
        (self.lat - (y - h / 2.0) / self.scale, self.lon + (x - w / 2.0) / (k() * self.scale))
    }

    /// Zoomed by `factor`, keeping what's at dot (x, y) where it is (the mouse pointer, or the middle).
    fn zoom(&self, factor: f64, x: f64, y: f64, w: f64, h: f64) -> Viewport {
        let (lat, lon) = self.geo_of(x, y, w, h);
        let scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        Viewport { lat: lat + (y - h / 2.0) / scale, lon: lon - (x - w / 2.0) / (k() * scale), scale }
    }

    /// Moved so that the map shifts by (dx, dy) dots: dragging it to the right shows more of the west.
    fn shift(&self, dx: f64, dy: f64) -> Viewport {
        Viewport { lat: self.lat + dy / self.scale, lon: self.lon - dx / (k() * self.scale), ..*self }
    }

    /// Metres one character spans across.
    fn meters_per_cell(&self) -> f64 {
        2.0 * METERS_PER_DEGREE / self.scale
    }
}

/// A scale bar for the view: a round distance and how many characters wide it is.
fn scale_bar(v: &Viewport) -> (usize, String) {
    const STEPS: [f64; 13] = [20.0, 50.0, 100.0, 200.0, 500.0, 1e3, 2e3, 5e3, 1e4, 2e4, 5e4, 1e5, 2e5];
    let per_cell = v.meters_per_cell();
    let m = STEPS.iter().rev().copied().find(|m| m / per_cell <= 12.0).unwrap_or(STEPS[0]);
    let cells = ((m / per_cell).round() as usize).max(1);
    let label = if m >= 1000.0 { format!("{} km", m / 1000.0) } else { format!("{m} m") };
    (cells, label)
}

// ------------------------------------------------------------------------- drawing

/// Braille bit for the dot at (column 0–1, row 0–3) in a character.
const BRAILLE: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

const BORDER_COLOR: &str = "38;2;70;90;110";
const COAST_COLOR: &str = "38;2;120;150;175";
const SELECTED: &str = "1;38;2;255;230;80";
const TOWN_COLOR: &str = "38;2;200;205;215";
const CITY_COLOR: &str = "1;38;2;225;230;240";
const VILLAGE_COLOR: &str = "38;2;150;155;165";
/// Darker and greyer than the supermarket blue, so stores stand out from the water.
const WATER_COLOR: &str = "38;2;45;85;120";
const WATER_LABEL: &str = "3;38;2;110;160;210";
/// Street names: quiet, under everything else.
const STREET_LABEL: &str = "38;2;120;125;135";
/// Street names from this zoom on (the 500 m scale bar).
const STREET_SCALE: f64 = 3_500.0;
/// Road numbers like the signs: A-roads white on red, N-roads black on yellow.
const MOTORWAY_SIGN: &str = "1;97;48;2;175;45;40";
const N_ROAD_SIGN: &str = "1;30;48;2;235;195;60";
const CREDIT_COLOR: &str = "38;2;125;130;140";

/// A grid of characters, each with braille dots and a colour, and characters drawn over them (markers, labels).
struct Canvas {
    w: usize,
    h: usize,
    dots: Vec<u8>,
    /// Higher layers win the colour of a character: 1 neighbours, 2 the Dutch coast, 3+ stores.
    layer: Vec<u8>,
    color: Vec<&'static str>,
    text: Vec<Option<(char, &'static str)>>,
    /// Which text is a store marker (names may go over markers, never over other names).
    marker: Vec<bool>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, dots: vec![0; w * h], layer: vec![0; w * h], color: vec![""; w * h], text: vec![None; w * h], marker: vec![false; w * h] }
    }

    fn dot(&mut self, x: f64, y: f64, layer: u8, color: &'static str) {
        if x < 0.0 || y < 0.0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.w * 2 || y >= self.h * 4 {
            return;
        }
        let i = (y / 4) * self.w + x / 2;
        self.dots[i] |= BRAILLE[y % 4][x % 2];
        if layer >= self.layer[i] {
            self.layer[i] = layer;
            self.color[i] = color;
        }
    }

    /// A straight line, cut to the canvas first (zoomed in, a coast segment can be far bigger than the screen).
    fn line(&mut self, a: (f64, f64), b: (f64, f64), layer: u8, color: &'static str) {
        let Some((a, b)) = clip(a, b, (self.w * 2) as f64, (self.h * 4) as f64) else { return };
        let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs()).ceil().max(1.0) as usize;
        for i in 0..=steps {
            let t = i as f64 / steps as f64;
            self.dot(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, layer, color);
        }
    }

    /// Text over the map from character (col, row); false (and nothing drawn) when it doesn't fit or would
    /// cover other text.
    fn put(&mut self, col: i64, row: i64, s: &str, color: &'static str, force: bool) -> bool {
        self.put_spaced(col, row, s, color, force, 0, false)
    }

    /// A store marker: text that names may cover.
    fn marker(&mut self, col: i64, row: i64, color: &'static str) {
        if self.put(col, row, "●", color, false) {
            self.marker[row as usize * self.w + col as usize] = true;
        }
    }

    /// `put`, keeping `gap` free characters around the text (town names need room to be readable); with
    /// `over_markers`, only other names are in the way.
    #[allow(clippy::too_many_arguments)]
    fn put_spaced(&mut self, col: i64, row: i64, s: &str, color: &'static str, force: bool, gap: i64, over_markers: bool) -> bool {
        let n = s.chars().count() as i64;
        if row < 0 || row >= self.h as i64 || col < 0 || col + n > self.w as i64 {
            return false;
        }
        let at = |i: i64| row as usize * self.w + (col + i) as usize;
        if !force {
            for r in (row - gap.min(1)).max(0)..=(row + gap.min(1)).min(self.h as i64 - 1) {
                for x in (col - gap).max(0)..(col + n + gap).min(self.w as i64) {
                    let i = r as usize * self.w + x as usize;
                    if self.text[i].is_some() && !(over_markers && self.marker[i]) {
                        return false;
                    }
                }
            }
        }
        for (i, ch) in s.chars().enumerate() {
            let a = at(i as i64);
            self.text[a] = Some((ch, color));
            self.marker[a] = false;
        }
        true
    }

    fn lines(&self) -> Vec<String> {
        let color_on = ui::color_enabled();
        (0..self.h)
            .map(|row| {
                let mut out = String::new();
                let mut current = "";
                for col in 0..self.w {
                    let i = row * self.w + col;
                    let (ch, color) = match self.text[i] {
                        Some((ch, color)) => (ch, color),
                        None if self.dots[i] == 0 => (' ', ""),
                        None => (char::from_u32(0x2800 + self.dots[i] as u32).unwrap_or(' '), self.color[i]),
                    };
                    if color_on && color != current {
                        out.push_str("\x1b[0m");
                        if !color.is_empty() {
                            out.push_str(&format!("\x1b[{color}m"));
                        }
                        current = color;
                    }
                    out.push(ch);
                }
                if color_on && !current.is_empty() {
                    out.push_str("\x1b[0m");
                }
                out
            })
            .collect()
    }
}

/// The part of segment a–b inside 0..w × 0..h (Liang–Barsky), if any.
fn clip(a: (f64, f64), b: (f64, f64), w: f64, h: f64) -> Option<((f64, f64), (f64, f64))> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, a.0), (dx, w - 1e-9 - a.0), (-dy, a.1), (dy, h - 1e-9 - a.1)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    (t0 <= t1).then_some(((a.0 + t0 * dx, a.1 + t0 * dy), (a.0 + t1 * dx, a.1 + t1 * dy)))
}

// ------------------------------------------------------------------------- search

enum Hit {
    /// A town: its name and the box around its stores.
    Town { name: String, count: usize, south: f64, north: f64, west: f64, east: f64 },
    /// A city, town or village from OpenStreetMap that has no AH of its own.
    Place(usize),
    Store(usize),
    /// A full postal code: the nearest store, asked of AH.
    PostalCode(String),
}

/// What a search finds, best first: towns, then stores, by how well they match.
fn find(stores: &[Store], places: &[Place], query: &str, limit: usize) -> Vec<Hit> {
    let q = normalize(query);
    if q.is_empty() {
        return vec![];
    }
    let mut hits: Vec<(u8, String, Hit)> = vec![];
    if api::valid_postal_code(query) {
        let pc: String = query.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase();
        hits.push((0, String::new(), Hit::PostalCode(pc)));
    }
    let mut towns: BTreeMap<String, Vec<&Store>> = BTreeMap::new();
    for s in stores {
        towns.entry(s.city.clone()).or_default().push(s);
    }
    let rank = |hay: &str| -> Option<u8> {
        if hay == q {
            Some(1)
        } else if hay.starts_with(&q) {
            Some(2)
        } else if hay.split([' ', '-']).any(|w| w.starts_with(&q)) {
            Some(3)
        } else if q.split(' ').all(|w| hay.contains(w)) {
            Some(5)
        } else {
            None
        }
    };
    for (name, list) in &towns {
        if let Some(r) = rank(&normalize(name)) {
            let lats = list.iter().map(|s| s.lat);
            let lons = list.iter().map(|s| s.lon);
            hits.push((
                r,
                name.clone(),
                Hit::Town {
                    name: name.clone(),
                    count: list.len(),
                    south: lats.clone().fold(f64::MAX, f64::min),
                    north: lats.fold(f64::MIN, f64::max),
                    west: lons.clone().fold(f64::MAX, f64::min),
                    east: lons.fold(f64::MIN, f64::max),
                },
            ));
        }
    }
    // places without a store of their own; a place that has stores is already a town above
    let with_stores: std::collections::HashSet<String> = towns.keys().map(|t| normalize(t)).collect();
    for (i, p) in places.iter().enumerate() {
        let name = normalize(&p.name);
        if with_stores.contains(&name) {
            continue;
        }
        if let Some(r) = rank(&name) {
            hits.push((r, name, Hit::Place(i)));
        }
    }
    for (i, s) in stores.iter().enumerate() {
        let name = normalize(s.value["name"].as_str().unwrap_or(""));
        // a store ranks after the town of the same name: "utrecht" first jumps to Utrecht, then its stores
        if let Some(r) = rank(&name).or_else(|| rank(&s.text).map(|r| r.max(4))) {
            hits.push((r + 1, name, Hit::Store(i)));
        }
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    hits.into_iter().take(limit).map(|(_, _, h)| h).collect()
}

/// The store nearest to a point, and how far it is.
fn nearest_store(stores: &[Store], lat: f64, lon: f64) -> Option<(usize, f64)> {
    stores.iter().enumerate().map(|(i, s)| (i, meters((lat, lon), (s.lat, s.lon)))).min_by(|a, b| a.1.total_cmp(&b.1))
}

fn hit_label(stores: &[Store], places: &[Place], hit: &Hit) -> String {
    match hit {
        Hit::Place(i) => {
            let p = &places[*i];
            let kind = match p.kind {
                PlaceKind::City => "city",
                PlaceKind::Town => "town",
                PlaceKind::Village => "village",
            };
            let near = nearest_store(stores, p.lat, p.lon).map(|(_, m)| format!(" · nearest AH {}", ui::distance(Some(m as u64)))).unwrap_or_default();
            format!("{}  {}", c(&p.name, BOLD), c(format!("{kind}{near}"), DIM))
        }
        Hit::Town { name, count, .. } => {
            format!("{}  {}", c(name, BOLD), c(if *count == 1 { "town · 1 store".into() } else { format!("town · {count} stores") }, DIM))
        }
        Hit::Store(i) => {
            let s = &stores[*i];
            let a = &s.value["address"];
            format!(
                "{}  {}",
                c(format!("AH {}", s.value["name"].as_str().unwrap_or("")), s.kind.color()),
                c(format!("{} {}, {} · {}", a["street"].as_str().unwrap_or(""), a["houseNumber"].as_str().unwrap_or(""), s.city, s.kind.name()), DIM)
            )
        }
        Hit::PostalCode(pc) => format!("{}  {}", c(format!("Postal code {pc}"), BOLD), c("the nearest store", DIM)),
    }
}

// ------------------------------------------------------------------------- the view

#[derive(Clone, Copy, PartialEq, Eq)]
enum Show {
    All,
    Only(Kind),
}

struct Search {
    text: String,
    sel: usize,
}

struct Drag {
    col: u16,
    row: u16,
    from: Viewport,
    moved: bool,
}

struct MapView {
    stores: Vec<Store>,
    outline: Vec<Line>,
    features: Vec<Feature>,
    places: Vec<Place>,
    view: Option<Viewport>,
    sel: Option<usize>,
    show: Show,
    open_now: bool,
    search: Option<Search>,
    drag: Option<Drag>,
    last_click: Option<(Instant, usize)>,
    msg: String,
    today: String,
    clock: String,
}

/// Mouse reporting on for as long as this lives.
struct Mouse;

impl Mouse {
    fn on() -> Mouse {
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
        Mouse
    }
}

impl Drop for Mouse {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
}

/// The store map, centred on store `focus` when given, or at the first thing `place` finds.
pub fn run(focus: Option<u64>, place: &str) -> Exit {
    tui::screen(&c("Store map", BOLD), "", vec![String::new(), format!(" {}", c("Loading the stores…", DIM))], "", &[]);
    let values = match api::all_stores() {
        Ok(v) => v,
        Err(e) => return tui::message("Store map", &c(format!("✗ {e}"), RED)),
    };
    let now = api::now();
    let stores = stores_from(values);
    let (features, places) = osm();
    let mut map = MapView {
        stores,
        outline: outline(),
        features,
        places,
        view: None,
        sel: None,
        show: Show::All,
        open_now: false,
        search: None,
        drag: None,
        last_click: None,
        msg: String::new(),
        today: crate::cache::iso_date(now),
        clock: crate::cache::hour_minute(now),
    };
    if let Some(id) = focus {
        map.sel = map.stores.iter().position(|s| s.value["id"].as_u64() == Some(id));
    }
    if !place.trim().is_empty() {
        map.search = Some(Search { text: place.trim().to_string(), sel: 0 });
        if map.find(place, 1).is_empty() {
            map.msg = c(format!("Nothing found for “{}”: try another spelling.", place.trim()), RED);
        } else {
            map.jump(0, 1);
        }
    }
    let mut mouse = Some(Mouse::on());
    loop {
        let body = map.render();
        map.draw(&body);
        let mut exit = None;
        let first = event::read().ok();
        let mut events: Vec<Event> = first.into_iter().collect();
        // take everything already waiting (a fast drag or wheel), then draw once
        while events.len() < 64 && event::poll(Duration::ZERO).unwrap_or(false) {
            match event::read() {
                Ok(e) => events.push(e),
                Err(_) => break,
            }
        }
        for ev in events {
            let step = match ev {
                Event::Key(k) if k.kind == KeyEventKind::Press => map.key(&k, &body),
                Event::Mouse(m) => map.mouse(&m),
                _ => Step::Stay,
            };
            match step {
                Step::Stay => {}
                Step::Exit(e) => {
                    exit = Some(e);
                    break;
                }
                Step::Details(i) => {
                    drop(mouse.take()); // the details view scrolls with keys
                    let s = &map.stores[i].value;
                    let lines: Vec<String> = ui::store_panel(s).lines().map(str::to_string).collect();
                    let e = tui::show_text(&format!("AH {}", s["name"].as_str().unwrap_or("")), "", &lines);
                    mouse = Some(Mouse::on());
                    if !matches!(e, Exit::Back) {
                        exit = Some(e);
                        break;
                    }
                }
            }
        }
        if let Some(e) = exit {
            drop(mouse);
            return e;
        }
    }
}

enum Step {
    Stay,
    Exit(Exit),
    Details(usize),
}

impl MapView {
    /// The map area in characters: (first column, first row on screen, columns, rows).
    fn area(&self) -> (usize, usize, usize, usize) {
        tui::body_area()
    }

    fn dims(&self) -> (f64, f64) {
        let (_, _, w, h) = self.area();
        ((w * 2) as f64, (h * 4) as f64)
    }

    fn viewport(&mut self) -> Viewport {
        let (w, h) = self.dims();
        *self.view.get_or_insert_with(|| match self.sel {
            Some(i) => Viewport { lat: self.stores[i].lat, lon: self.stores[i].lon, scale: STORE_SCALE },
            None => {
                let (s, n, west, east) = COUNTRY;
                Viewport::fit(s, n, west, east, w, h)
            }
        })
    }

    fn shown(&self, s: &Store) -> bool {
        (match self.show {
            Show::All => true,
            Show::Only(k) => s.kind == k,
        }) && (!self.open_now || ui::open_at(&s.value, &self.today, &self.clock))
    }

    fn render(&mut self) -> Vec<String> {
        let v = self.viewport();
        let (_, _, cols, rows) = self.area();
        let (w, h) = self.dims();
        let mut cv = Canvas::new(cols, rows);
        // what's on screen, in degrees, with a little margin for lines that cross the edge
        let (north, west) = v.geo_of(-8.0, -8.0, w, h);
        let (south, east) = v.geo_of(w + 8.0, h + 8.0, w, h);
        let on_screen = |b: &Bounds| b.2 >= west && b.0 <= east && b.3 >= south && b.1 <= north;
        for f in self.features.iter().filter(|f| v.scale >= f.feat.min_scale() && on_screen(&f.bbox)) {
            for pair in f.points.windows(2) {
                let a = v.dots_of(pair[0].1, pair[0].0, w, h);
                let b = v.dots_of(pair[1].1, pair[1].0, w, h);
                cv.line(a, b, f.feat.layer(), f.feat.color());
            }
        }
        for line in &self.outline {
            let (layer, color) = if line.home { (6, COAST_COLOR) } else { (1, BORDER_COLOR) };
            for pair in line.points.windows(2) {
                let a = v.dots_of(pair[0].1, pair[0].0, w, h);
                let b = v.dots_of(pair[1].1, pair[1].0, w, h);
                cv.line(a, b, layer, color);
            }
        }
        let markers = v.scale >= MARKER_SCALE;
        let labels = v.scale >= LABEL_SCALE;
        let mut visible: Vec<(usize, f64, f64)> = vec![];
        for (i, s) in self.stores.iter().enumerate() {
            if !self.shown(s) {
                continue;
            }
            let (x, y) = v.dots_of(s.lat, s.lon, w, h);
            if x < 0.0 || y < 0.0 || x >= w || y >= h {
                continue;
            }
            visible.push((i, x, y));
            if markers {
                cv.marker((x / 2.0) as i64, (y / 4.0) as i64, s.kind.color());
            } else {
                let layer = match s.kind {
                    Kind::ToGo => 7,
                    Kind::Supermarket => 8,
                    Kind::Xl => 9,
                };
                cv.dot(x, y, layer, s.kind.color());
            }
        }
        // the selected store's name first, so nothing else takes its place
        let mut selected_label = None;
        if let Some(i) = self.sel {
            let s = &self.stores[i];
            let (x, y) = v.dots_of(s.lat, s.lon, w, h);
            let (col, row) = ((x / 2.0) as i64, (y / 4.0) as i64);
            let name = format!(" AH {} ", s.value["name"].as_str().unwrap_or(""));
            if cv.put(col, row, "◉", SELECTED, true) {
                let n = name.chars().count() as i64;
                let at = if col + 1 + n <= cols as i64 { col + 1 } else { col - n };
                cv.put(at, row, &name, SELECTED, true);
                selected_label = Some((at, row, name));
            }
        }
        if labels {
            for &(i, x, y) in &visible {
                if Some(i) != self.sel {
                    let s = &self.stores[i];
                    cv.put_spaced((x / 2.0) as i64 + 2, (y / 4.0) as i64, &s.short, TOWN_COLOR, false, 1, false);
                }
            }
        }
        self.place_labels(&mut cv, v, w, h);
        self.feature_labels(&mut cv, v, w, h, &on_screen);
        // the credit the OpenStreetMap license asks for, in the corner
        let credit = format!(" {OSM_CREDIT} ");
        cv.put(cols as i64 - credit.chars().count() as i64, rows as i64 - 1, &credit, CREDIT_COLOR, true);
        if let Some((at, row, name)) = selected_label {
            cv.put(at, row, &name, SELECTED, true); // over anything drawn since
        }
        let mut lines = cv.lines();
        if let Some(search) = &self.search {
            let hits = self.find(&search.text, rows.saturating_sub(3).min(10));
            let cursor = if ui::color_enabled() { "\x1b[7m \x1b[0m" } else { "_" };
            let mut over = vec![format!(" {} {}{cursor}", c("Find:", ui::BLUE), search.text)];
            if hits.is_empty() && !search.text.trim().is_empty() {
                over.push(format!("   {}", c("No place, street, postal code or store found.", DIM)));
            }
            for (n, hit) in hits.iter().enumerate() {
                let line = format!("   {}", hit_label(&self.stores, &self.places, hit));
                over.push(if n == search.sel { ui::highlight(&line) } else { line });
            }
            over.push(c("─".repeat(cols), ui::BORDER));
            for (i, l) in over.into_iter().enumerate() {
                if i < lines.len() {
                    lines[i] = l;
                }
            }
        }
        lines
    }

    /// Names of cities, towns and villages: the bigger ones first, more as you zoom in, a few per screen.
    fn place_labels(&self, cv: &mut Canvas, v: Viewport, w: f64, h: f64) {
        let mut room = (cv.w * cv.h / 150).max(4);
        for p in &self.places {
            let (min_scale, color) = match p.kind {
                PlaceKind::City => (0.0, CITY_COLOR),
                PlaceKind::Town => (60.0, TOWN_COLOR),
                PlaceKind::Village => (900.0, VILLAGE_COLOR),
            };
            if room == 0 {
                break;
            }
            if v.scale < min_scale {
                continue;
            }
            let (x, y) = v.dots_of(p.lat, p.lon, w, h);
            if x < 0.0 || y < 0.0 || x >= w || y >= h {
                continue;
            }
            let col = (x / 2.0) as i64 - p.name.chars().count() as i64 / 2;
            let row = (y / 4.0) as i64;
            // a free spot on or around the middle of the place; cities may go over store markers
            let gap = if p.kind == PlaceKind::Village { 1 } else { 2 };
            let placed = [0, -1, 1].iter().any(|d| cv.put_spaced(col, row + d, &p.name, color, false, gap, false))
                || (p.kind == PlaceKind::City && cv.put_spaced(col, row - 1, &p.name, color, false, 1, true));
            if placed {
                room -= 1;
            }
        }
    }

    /// Road numbers like their signs, and names of rivers, canals and lakes: once each, where they fit.
    fn feature_labels(&self, cv: &mut Canvas, v: Viewport, w: f64, h: f64, on_screen: &dyn Fn(&Bounds) -> bool) {
        let mut done = std::collections::HashSet::new();
        // the most important first: they get the room
        let rank = |f: &Feature| match f.feat {
            Feat::Motorway => 0,
            Feat::River | Feat::Lake | Feat::Canal => 1,
            Feat::Trunk | Feat::Primary => 2,
            Feat::Secondary => 3,
            Feat::Tertiary => 4,
        };
        let mut order: Vec<&Feature> = self.features.iter().filter(|f| !f.label.is_empty() && on_screen(&f.bbox)).collect();
        order.sort_by_key(|f| rank(f));
        for f in order {
            let numbered = is_road_number(&f.label);
            let (min_scale, style): (f64, &str) = match f.feat {
                Feat::Motorway => (450.0, MOTORWAY_SIGN),
                Feat::Trunk | Feat::Primary => (1_600.0, N_ROAD_SIGN),
                Feat::Secondary | Feat::Tertiary if numbered => (1_600.0, N_ROAD_SIGN),
                Feat::Secondary | Feat::Tertiary => (STREET_SCALE, STREET_LABEL),
                Feat::River | Feat::Lake => (250.0, WATER_LABEL),
                Feat::Canal => (1_600.0, WATER_LABEL),
            };
            if f.label.is_empty() || v.scale < min_scale.max(f.feat.min_scale()) || !on_screen(&f.bbox) || done.contains(&f.label) {
                continue;
            }
            // the middle of the part that's on screen
            let inside: Vec<(f64, f64)> =
                f.points.iter().map(|&(lon, lat)| v.dots_of(lat, lon, w, h)).filter(|&(x, y)| x >= 0.0 && y >= 0.0 && x < w && y < h).collect();
            let Some(&(x, y)) = inside.get(inside.len() / 2) else { continue };
            let text = if f.feat.is_road() && numbered { format!(" {} ", f.label) } else { f.label.clone() };
            let col = (x / 2.0) as i64 - text.chars().count() as i64 / 2;
            if cv.put_spaced(col, (y / 4.0) as i64, &text, style, false, 1, false) {
                done.insert(f.label.clone());
            }
        }
    }

    fn find(&self, text: &str, limit: usize) -> Vec<Hit> {
        find(&self.stores, &self.places, text, limit)
    }

    fn title_right(&mut self) -> String {
        let v = self.viewport();
        let count = self.stores.iter().filter(|s| self.shown(s)).count();
        let what = match (self.show, self.open_now) {
            (Show::All, false) => format!("{count} stores"),
            (Show::All, true) => format!("{count} open now"),
            (Show::Only(k), false) => format!("{count} × {}", k.name()),
            (Show::Only(k), true) => format!("{count} × {}, open now", k.name()),
        };
        let legend = [Kind::Supermarket, Kind::ToGo, Kind::Xl].iter().map(|k| format!("{} {}", c("●", k.color()), c(k.name(), DIM))).collect::<Vec<_>>().join(" ");
        let (cells, label) = scale_bar(&v);
        let bar = format!("├{}┤ {label}", "─".repeat(cells.saturating_sub(2)));
        format!("{}  {legend}  {}", c(what, DIM), c(bar, DIM))
    }

    fn status(&self) -> String {
        if !self.msg.is_empty() {
            return self.msg.clone();
        }
        match self.sel {
            Some(i) => {
                let s = &self.stores[i];
                let a = &s.value["address"];
                let today = ui::store_day(&s.value, &self.today)
                    .map(|d| match (d["openingHour"]["openFrom"].as_str(), d["openingHour"]["openUntil"].as_str()) {
                        (Some(f), Some(u)) => format!("today {f} – {u}"),
                        _ => "closed today".into(),
                    })
                    .unwrap_or_default();
                let open = ui::open_at(&s.value, &self.today, &self.clock);
                let today = if today.is_empty() || today.starts_with("closed") || open { today } else { format!("{today} · closed now") };
                format!(
                    "{} {}  {}  {}",
                    c("◉", SELECTED),
                    c(format!("AH {}", s.value["name"].as_str().unwrap_or("")), BOLD),
                    c(format!("{} {}, {}", a["street"].as_str().unwrap_or(""), a["houseNumber"].as_str().unwrap_or(""), s.city), DIM),
                    c(today, if open { ui::GREEN } else { RED })
                )
            }
            None => c("Click a store, or press / to find a town, street, postal code or store.", DIM),
        }
    }

    fn keys(&self) -> &'static [(&'static str, &'static str)] {
        if self.search.is_some() {
            &[("type", "town, street, postal code, store"), ("↑↓", "choose"), ("Enter  click", "go there"), ("Esc", "close")]
        } else {
            &[
                ("+ -  wheel", "zoom"),
                ("arrows  drag", "move"),
                ("/", "find"),
                ("Tab", "next store"),
                ("Enter  click", "details"),
                ("f", "kind"),
                ("o", "open now"),
                ("w", "whole country"),
                ("Esc", "back"),
            ]
        }
    }

    fn draw(&mut self, body: &[String]) {
        let right = self.title_right();
        tui::screen(&c("Store map", BOLD), &right, body.to_vec(), &self.status(), self.keys());
    }

    // --------------------------------------------------------------------- keys

    fn key(&mut self, k: &KeyEvent, body: &[String]) -> Step {
        if self.search.is_some() {
            return self.search_key(k);
        }
        self.msg.clear();
        let right = self.title_right();
        let mut status = |s: &str| tui::screen(&c("Store map", BOLD), &right, body.to_vec(), s, &[]);
        if let Some(g) = app::global_key(k, &mut status) {
            return match g {
                Global::Exit(Exit::Refresh) | Global::Done => Step::Stay,
                Global::Exit(e) => Step::Exit(e),
                Global::Msg(m) => {
                    self.msg = m;
                    Step::Stay
                }
            };
        }
        let v = self.viewport();
        let (w, h) = self.dims();
        let pan = |dx: f64, dy: f64| Some(v.shift(dx, dy));
        let new_view = match k.code {
            KeyCode::Char('+') | KeyCode::Char('=') => Some(self.zoom_keeping_selection(1.5)),
            KeyCode::Char('-') | KeyCode::Char('_') => Some(self.zoom_keeping_selection(1.0 / 1.5)),
            KeyCode::Left | KeyCode::Char('h') => pan(w / 6.0, 0.0),
            KeyCode::Right | KeyCode::Char('l') => pan(-w / 6.0, 0.0),
            KeyCode::Up | KeyCode::Char('k') => pan(0.0, h / 6.0),
            KeyCode::Down | KeyCode::Char('j') => pan(0.0, -h / 6.0),
            KeyCode::Char('w') | KeyCode::Home => {
                let (s, n, west, east) = COUNTRY;
                Some(Viewport::fit(s, n, west, east, w, h))
            }
            _ => None,
        };
        if let Some(nv) = new_view {
            self.view = Some(nv);
            return Step::Stay;
        }
        match k.code {
            KeyCode::Char('/') | KeyCode::Char('s') => self.search = Some(Search { text: String::new(), sel: 0 }),
            KeyCode::Tab => self.next_store(1),
            KeyCode::BackTab => self.next_store(-1),
            KeyCode::Enter => {
                if let Some(i) = self.sel {
                    return Step::Details(i);
                }
                self.msg = c("Select a store first: click one, or press Tab.", DIM);
            }
            KeyCode::Char('f') => {
                self.show = match self.show {
                    Show::All => Show::Only(Kind::Supermarket),
                    Show::Only(Kind::Supermarket) => Show::Only(Kind::ToGo),
                    Show::Only(Kind::ToGo) => Show::Only(Kind::Xl),
                    Show::Only(Kind::Xl) => Show::All,
                };
                self.drop_hidden_selection();
            }
            KeyCode::Char('o') => {
                let now = api::now();
                self.today = crate::cache::iso_date(now);
                self.clock = crate::cache::hour_minute(now);
                self.open_now = !self.open_now;
                self.drop_hidden_selection();
            }
            KeyCode::Null => {}
            _ => {
                if let Some(e) = tui::leave_key(k) {
                    return Step::Exit(e);
                }
            }
        }
        Step::Stay
    }

    /// Zoom around the selected store when it's on screen, else around the middle.
    fn zoom_keeping_selection(&mut self, factor: f64) -> Viewport {
        let v = self.viewport();
        let (w, h) = self.dims();
        let (x, y) = match self.sel {
            Some(i) => {
                let (x, y) = v.dots_of(self.stores[i].lat, self.stores[i].lon, w, h);
                if (0.0..w).contains(&x) && (0.0..h).contains(&y) { (x, y) } else { (w / 2.0, h / 2.0) }
            }
            None => (w / 2.0, h / 2.0),
        };
        v.zoom(factor, x, y, w, h)
    }

    fn drop_hidden_selection(&mut self) {
        if self.sel.is_some_and(|i| !self.shown(&self.stores[i])) {
            self.sel = None;
        }
    }

    /// Tab: the next store on screen, nearest to the middle first; it's moved into view.
    fn next_store(&mut self, dir: i64) {
        let v = self.viewport();
        let (w, h) = self.dims();
        let mut on_screen: Vec<(f64, usize)> = self
            .stores
            .iter()
            .enumerate()
            .filter(|(_, s)| self.shown(s))
            .filter_map(|(i, s)| {
                let (x, y) = v.dots_of(s.lat, s.lon, w, h);
                ((0.0..w).contains(&x) && (0.0..h).contains(&y)).then(|| ((x - w / 2.0).powi(2) + (y - h / 2.0).powi(2), i))
            })
            .collect();
        if on_screen.is_empty() {
            self.msg = c("No stores here. Zoom out with -, or press / to find one.", DIM);
            return;
        }
        on_screen.sort_by(|a, b| a.0.total_cmp(&b.0));
        let order: Vec<usize> = on_screen.into_iter().map(|(_, i)| i).collect();
        let next = match self.sel.and_then(|s| order.iter().position(|&i| i == s)) {
            Some(p) => (p as i64 + dir).rem_euclid(order.len() as i64) as usize,
            None => 0,
        };
        self.sel = Some(order[next]);
    }

    fn search_key(&mut self, k: &KeyEvent) -> Step {
        let (_, _, _, rows) = self.area();
        let limit = rows.saturating_sub(3).min(10);
        let Some(search) = self.search.as_mut() else { return Step::Stay };
        match k.code {
            KeyCode::Esc => self.search = None,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Step::Exit(Exit::Quit),
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => search.text.clear(),
            KeyCode::Up => search.sel = search.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => {
                let n = find(&self.stores, &self.places, &search.text, limit).len();
                search.sel = (search.sel + 1).min(n.saturating_sub(1));
            }
            KeyCode::Backspace => {
                search.text.pop();
                search.sel = 0;
            }
            KeyCode::Enter => {
                let n = search.sel;
                self.jump(n, limit);
            }
            KeyCode::Char(ch) => {
                search.text.push(ch);
                search.sel = 0;
            }
            _ => {}
        }
        Step::Stay
    }

    /// Go to search result `n`.
    fn jump(&mut self, n: usize, limit: usize) {
        let Some(search) = &self.search else { return };
        let hits = self.find(&search.text, limit);
        let Some(hit) = hits.into_iter().nth(n) else { return };
        let (w, h) = self.dims();
        match hit {
            Hit::Town { name, south, north, west, east, .. } => {
                // a little room around the stores, and never closer than a village's size
                let pad_lat = ((north - south) * 0.15).max(0.012);
                let pad_lon = ((east - west) * 0.15).max(0.02);
                self.view = Some(Viewport::fit(south - pad_lat, north + pad_lat, west - pad_lon, east + pad_lon, w, h));
                let v = self.viewport();
                self.sel = self
                    .stores
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.city == name)
                    .min_by(|a, b| ((a.1.lat - v.lat).powi(2) + (a.1.lon - v.lon).powi(2)).total_cmp(&((b.1.lat - v.lat).powi(2) + (b.1.lon - v.lon).powi(2))))
                    .map(|(i, _)| i);
            }
            Hit::Place(i) => {
                let p = &self.places[i];
                let scale = match p.kind {
                    PlaceKind::City => 1_500.0,
                    PlaceKind::Town => 3_000.0,
                    PlaceKind::Village => 5_000.0,
                };
                self.view = Some(Viewport { lat: p.lat, lon: p.lon, scale });
                if let Some((s, m)) = nearest_store(&self.stores, p.lat, p.lon) {
                    self.sel = Some(s);
                    let name = self.stores[s].value["name"].as_str().unwrap_or("");
                    self.msg = format!("{} {} has no AH; the nearest is AH {name}, {} away.", c("◉", SELECTED), p.name, ui::distance(Some(m as u64)));
                    if self.view.is_some_and(|v| {
                        let (x, y) = v.dots_of(self.stores[s].lat, self.stores[s].lon, w, h);
                        x < 0.0 || y < 0.0 || x >= w || y >= h
                    }) {
                        // zoom out until the store is on screen too
                        let st = &self.stores[s];
                        let pad = 0.01;
                        self.view = Some(Viewport::fit(
                            p.lat.min(st.lat) - pad,
                            p.lat.max(st.lat) + pad,
                            p.lon.min(st.lon) - pad,
                            p.lon.max(st.lon) + pad,
                            w,
                            h,
                        ));
                    }
                }
            }
            Hit::Store(i) => self.focus(i),
            Hit::PostalCode(pc) => {
                tui::screen(&c("Store map", BOLD), "", vec![], &c(format!("Finding the store nearest to {pc}…"), DIM), &[]);
                match api::stores(&pc, 1) {
                    Ok(found) => match found.first().and_then(|s| s["id"].as_u64()).and_then(|id| self.stores.iter().position(|s| s.value["id"].as_u64() == Some(id))) {
                        Some(i) => {
                            self.focus(i);
                            let d = ui::distance(found[0]["distance"].as_u64());
                            self.msg = format!("{} The nearest store to {pc}, {d} away.", c("◉", SELECTED));
                        }
                        None => self.msg = c(format!("No store found near {pc}."), RED),
                    },
                    Err(e) => self.msg = c(format!("✗ {e}"), RED),
                }
            }
        }
        self.search = None;
    }

    fn focus(&mut self, i: usize) {
        let s = &self.stores[i];
        let scale = self.view.map(|v| v.scale).unwrap_or(0.0).max(STORE_SCALE);
        self.view = Some(Viewport { lat: s.lat, lon: s.lon, scale });
        self.sel = Some(i);
        if !self.shown(&self.stores[i]) {
            // a store you went to by name is shown even when a filter would hide it
            self.show = Show::All;
            self.open_now = false;
        }
    }

    // --------------------------------------------------------------------- mouse

    fn mouse(&mut self, m: &MouseEvent) -> Step {
        let (x0, y0, cols, rows) = self.area();
        let inside = (m.column as usize) >= x0 && (m.column as usize) < x0 + cols && (m.row as usize) >= y0 && (m.row as usize) < y0 + rows;
        // the dot under the pointer: the middle of its character
        let (px, py) = ((m.column as f64 - x0 as f64) * 2.0 + 1.0, (m.row as f64 - y0 as f64) * 4.0 + 2.0);
        let (w, h) = self.dims();
        match m.kind {
            MouseEventKind::ScrollUp if inside && self.search.is_none() => {
                self.view = Some(self.viewport().zoom(1.25, px, py, w, h));
            }
            MouseEventKind::ScrollDown if inside && self.search.is_none() => {
                self.view = Some(self.viewport().zoom(1.0 / 1.25, px, py, w, h));
            }
            MouseEventKind::Down(MouseButton::Left) if inside => {
                let from = self.viewport();
                self.drag = Some(Drag { col: m.column, row: m.row, from, moved: false });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(d) = self.drag.as_mut() {
                    let (dx, dy) = (m.column as f64 - d.col as f64, m.row as f64 - d.row as f64);
                    if dx != 0.0 || dy != 0.0 {
                        d.moved = true;
                    }
                    if self.search.is_none() {
                        self.view = Some(d.from.shift(dx * 2.0, dy * 4.0));
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(d) = self.drag.take() else { return Step::Stay };
                if d.moved || !inside {
                    return Step::Stay;
                }
                return self.click(m.row as usize - y0, px, py);
            }
            _ => {}
        }
        Step::Stay
    }

    fn click(&mut self, row: usize, px: f64, py: f64) -> Step {
        if let Some(search) = &self.search {
            // the results are on rows 1.. under the search line
            let (_, _, _, rows) = self.area();
            let limit = rows.saturating_sub(3).min(10);
            let n = self.find(&search.text, limit).len();
            if row >= 1 && row <= n {
                self.jump(row - 1, limit);
            } else {
                self.search = None;
            }
            return Step::Stay;
        }
        self.msg.clear();
        let v = self.viewport();
        let (w, h) = self.dims();
        // the nearest store within about two characters of the click
        let nearest = self
            .stores
            .iter()
            .enumerate()
            .filter(|(_, s)| self.shown(s))
            .map(|(i, s)| {
                let (x, y) = v.dots_of(s.lat, s.lon, w, h);
                ((x - px).powi(2) + ((y - py) / 2.0).powi(2), i)
            })
            .filter(|(d, _)| *d <= 5.0f64.powi(2))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| i);
        let Some(i) = nearest else {
            self.last_click = None;
            return Step::Stay;
        };
        let again = self.sel == Some(i) && self.last_click.is_some_and(|(t, j)| j == i && t.elapsed() < DOUBLE_CLICK * 3);
        self.sel = Some(i);
        self.last_click = Some((Instant::now(), i));
        if again {
            self.last_click = None;
            return Step::Details(i);
        }
        Step::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store(id: u64, name: &str, city: &str, kind: &str, lat: f64, lon: f64, pc: &str) -> Value {
        json!({"id": id, "name": name, "storeType": kind, "geoLocation": {"latitude": lat, "longitude": lon},
               "address": {"street": "Straat", "houseNumber": "1", "postalCode": pc, "city": city}})
    }

    fn stores() -> Vec<Store> {
        stores_from(vec![
            store(1, "Utrecht Twijnstraat", "Utrecht", "REGULAR", 52.085, 5.124, "3511ZK"),
            store(2, "Utrecht Stationshal", "Utrecht", "TOGO", 52.089, 5.110, "3511CE"),
            store(3, "Den Haag Spui", "'s-Gravenhage", "XL", 52.077, 4.316, "2511BT"),
            store(4, "Zonder plek", "Nergens", "REGULAR", 0.0, 0.0, "1000AA"),
            json!({"id": 5, "name": "No location", "address": {"city": "X"}}),
        ])
    }

    #[test]
    fn the_outline_covers_the_country() {
        let lines = outline();
        assert!(lines.iter().any(|l| l.home) && lines.iter().any(|l| !l.home), "Dutch coast and the neighbours' borders");
        let pts: Vec<&(f64, f64)> = lines.iter().filter(|l| l.home).flat_map(|l| &l.points).collect();
        assert!(pts.len() > 300);
        let (west, east) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
        let (south, north) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
        assert!(west < 3.5 && east > 7.1 && south < 50.8 && north > 53.4, "{west} {east} {south} {north}");
    }

    #[test]
    fn stores_need_a_location_and_lose_their_town_in_labels() {
        let s = stores();
        assert_eq!(s.len(), 4, "the one without coordinates is left out");
        assert_eq!(s[0].short, "Twijnstraat");
        assert_eq!(s[2].short, "Den Haag Spui", "a name that doesn't start with the town stays whole");
        assert_eq!(s[2].kind, Kind::Xl);
        assert_eq!(normalize("  Café  ’s-Hertogenbosch "), "cafe s-hertogenbosch");
    }

    #[test]
    fn projection_round_trips_and_zoom_keeps_the_pointer() {
        let v = Viewport { lat: 52.0, lon: 5.0, scale: 1000.0 };
        let (x, y) = v.dots_of(52.1, 5.2, 200.0, 100.0);
        let (lat, lon) = v.geo_of(x, y, 200.0, 100.0);
        assert!((lat - 52.1).abs() < 1e-9 && (lon - 5.2).abs() < 1e-9);
        let z = v.zoom(2.0, 30.0, 70.0, 200.0, 100.0);
        assert_eq!(z.scale, 2000.0);
        let before = v.geo_of(30.0, 70.0, 200.0, 100.0);
        let after = z.geo_of(30.0, 70.0, 200.0, 100.0);
        assert!((before.0 - after.0).abs() < 1e-9 && (before.1 - after.1).abs() < 1e-9, "the point under the pointer stays");
        assert_eq!(v.zoom(1e9, 0.0, 0.0, 1.0, 1.0).scale, MAX_SCALE);
        // dragging the map right and down shows what was left and above
        let s = v.shift(10.0, 20.0);
        assert!(s.lon < v.lon && s.lat > v.lat);
        let fit = Viewport::fit(COUNTRY.0, COUNTRY.1, COUNTRY.2, COUNTRY.3, 236.0, 104.0);
        for (lat, lon) in [(53.4, 6.8), (50.76, 5.9), (51.4, 3.4)] {
            let (x, y) = fit.dots_of(lat, lon, 236.0, 104.0);
            assert!((0.0..236.0).contains(&x) && (0.0..104.0).contains(&y), "the whole country fits: {lat},{lon}");
        }
    }

    #[test]
    fn scale_bar_picks_a_round_distance() {
        let (cells, label) = scale_bar(&Viewport { lat: 52.0, lon: 5.0, scale: 2.0 * METERS_PER_DEGREE / 1000.0 });
        assert_eq!((cells, label.as_str()), (10, "10 km"), "1 km a character");
        let (cells, label) = scale_bar(&Viewport { lat: 52.0, lon: 5.0, scale: 2.0 * METERS_PER_DEGREE / 30.0 });
        assert!(cells <= 12 && label == "200 m", "{cells} {label}");
    }

    #[test]
    fn lines_are_clipped_and_drawn_in_braille() {
        assert!(clip((-10.0, -10.0), (-5.0, 50.0), 20.0, 20.0).is_none());
        let ((ax, _), (bx, _)) = clip((-100.0, 5.0), (100.0, 5.0), 20.0, 20.0).unwrap();
        assert!(ax.abs() < 1e-9 && bx < 20.0);
        let mut cv = Canvas::new(2, 1);
        cv.line((0.0, 0.0), (0.0, 3.9), 1, "");
        assert_eq!(cv.dots[0], 0x01 | 0x02 | 0x04 | 0x40, "a vertical line fills the left column");
        cv.dot(3.0, 3.0, 4, "x");
        assert_eq!(cv.dots[1], 0x80);
        assert_eq!(ui::strip(&cv.lines()[0]), "⡇⢀");
        assert!(cv.put(0, 0, "ab", "", false) && !cv.put(1, 0, "c", "", false), "labels don't overlap");
        let mut cv = Canvas::new(6, 1);
        cv.marker(2, 0, "");
        assert!(!cv.put_spaced(0, 0, "town", "", false, 0, false), "a marker is in the way of a plain label");
        assert!(cv.put_spaced(0, 0, "town", "", false, 0, true), "but a town name may cover it");
        assert!(!cv.put_spaced(1, 0, "x", "", false, 0, true), "never another name");
        assert!(!cv.put(1, 0, "toolong", "", true), "or run off the edge");
    }

    #[test]
    fn osm_lines_are_delta_decoded() {
        let (features, places) = parse_osm(
            "# header\nR\tm\tA2\t500000,5200000 100,-50 -20,10\nW\tr\tWaal\t510000,5180000 5,5\nP\tv\tCothen\t531000,5199000\nR\tp\t\t1,1\n",
        );
        assert_eq!(features.len(), 2, "a line of one point is left out");
        let a2 = &features[0];
        assert_eq!((a2.feat, a2.label.as_str()), (Feat::Motorway, "A2"));
        assert_eq!(a2.points, vec![(5.0, 52.0), (5.001, 51.9995), (5.0008, 51.9996)]);
        assert_eq!(a2.bbox, (5.0, 51.9995, 5.001, 52.0));
        assert_eq!(features[1].feat, Feat::River);
        assert_eq!((places[0].name.as_str(), places[0].kind, places[0].lat), ("Cothen", PlaceKind::Village, 51.99));
    }

    #[test]
    fn road_numbers_are_told_from_street_names() {
        for number in ["A2", "N201", "S100", "N44"] {
            assert!(is_road_number(number), "{number}");
        }
        for name in ["Rijksstraatweg", "Noordeinde", "Annastraat", "A", "N", "Schoolstraat", ""] {
            assert!(!is_road_number(name), "{name}");
        }
    }

    #[test]
    fn the_built_in_osm_data_covers_the_country() {
        let (features, places) = osm();
        let count = |f: Feat| features.iter().filter(|x| x.feat == f).count();
        assert!(count(Feat::Motorway) > 100 && count(Feat::Primary) > 1000 && count(Feat::River) > 100, "roads and rivers");
        assert!(features.iter().any(|f| f.feat == Feat::Motorway && f.label == "A2"));
        assert!(count(Feat::Secondary) > 5000 && count(Feat::Tertiary) > 10000, "a town's through roads");
        // Wassenaar's main streets, by name
        for street in ["Rijksstraatweg", "Lange Kerkdam"] {
            assert!(
                features.iter().any(|f| matches!(f.feat, Feat::Secondary | Feat::Tertiary)
                    && f.label == street
                    && f.points.iter().any(|&(lon, lat)| (4.35..4.45).contains(&lon) && (52.12..52.17).contains(&lat))),
                "{street} in Wassenaar"
            );
        }
        assert!(places.iter().any(|p| p.name == "Amsterdam" && p.kind == PlaceKind::City));
        assert!(places.len() > 2000, "cities, towns and villages");
        assert_eq!(places[0].kind, PlaceKind::City, "biggest first");
        for p in &places {
            assert!((50.6..53.8).contains(&p.lat) && (3.0..7.4).contains(&p.lon), "{} is in the European Netherlands", p.name);
        }
        assert!(String::from_utf8_lossy(&{
            let mut t = vec![];
            std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(OSM), &mut t).unwrap();
            t
        })
        .contains("OpenStreetMap contributors"), "the data file carries its license");
    }

    #[test]
    fn places_without_a_store_are_found_with_the_nearest_one() {
        let s = stores();
        let places = vec![
            Place { name: "Utrecht".into(), kind: PlaceKind::City, lat: 52.09, lon: 5.12 },
            Place { name: "Cothen".into(), kind: PlaceKind::Village, lat: 51.995, lon: 5.31 },
        ];
        let hits = find(&s, &places, "cothen", 10);
        assert!(matches!(hits[..], [Hit::Place(1)]));
        assert!(matches!(find(&s, &places, "utrecht", 10)[0], Hit::Town { .. }), "a place with stores is found as the town, once");
        assert_eq!(find(&s, &places, "utrecht", 10).iter().filter(|h| matches!(h, Hit::Place(_))).count(), 0);
        let (nearest, m) = nearest_store(&s, 51.995, 5.31).unwrap();
        assert_eq!(nearest, 0, "Twijnstraat is nearest to Cothen");
        assert!((16_000.0..16_400.0).contains(&m), "{m} m: 10 km north-south, 12.7 km east-west");
        assert!(ui::strip(&hit_label(&s, &places, &hits[0])).contains("village · nearest AH 16.2 km"));
    }

    #[test]
    fn search_finds_towns_first_then_stores() {
        let s = stores();
        let hits = find(&s, &[], "utrecht", 10);
        assert!(matches!(&hits[0], Hit::Town { name, count: 2, .. } if name == "Utrecht"));
        assert!(matches!(hits[1], Hit::Store(_)) && hits.len() == 3);
        assert!(matches!(find(&s, &[], "gravenhage", 10)[0], Hit::Town { .. }), "'s-Gravenhage by its main word");
        assert!(matches!(find(&s, &[], "spui", 10)[0], Hit::Store(2)));
        assert!(matches!(find(&s, &[], "stationshal utrecht", 10)[0], Hit::Store(1)), "words in any order");
        assert!(matches!(find(&s, &[], "3511", 10)[..], [Hit::Store(_), Hit::Store(_)]), "postal code digits");
        assert!(matches!(find(&s, &[], "3511 zk", 10)[0], Hit::PostalCode(ref pc) if pc == "3511ZK"), "a whole postal code asks AH");
        assert!(find(&s, &[], "  ", 10).is_empty() && find(&s, &[], "amsterdam", 10).is_empty());
        assert_eq!(find(&s, &[], "utrecht", 1).len(), 1);
    }
}

