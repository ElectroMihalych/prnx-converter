//! Ядро конвертера DevExpress PRNX -> PDF / HTML / DOCX / XLSX / CSV / TXT.
//!
//! PRNX-документ DevExpress XtraReports — это gzip-сжатый XML (PreviewSerializer),
//! в котором страницы описаны деревом «кирпичей» (Brick): Label, Table, Row,
//! CompositeBrick, PageInfoText и т.д. Модуль разбирает XML, вычисляет
//! абсолютные координаты, цвета, шрифты и готовит плоский список Visual.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use chrono::{Datelike, Local, NaiveDateTime, Offset, Timelike};
use flate2::read::GzDecoder;
use regex::Regex;

// ---------------------------------------------------------------------------
// Константы
// ---------------------------------------------------------------------------

/// 1 единица координат PRNX = 1/300 дюйма = 0.24 pt
pub const PT_PER_UNIT: f64 = 0.24;
pub const UNITS_PER_INCH: f64 = 300.0;
/// padding в PRNX задан в 1/100 дюйма (5-е значение — dpi)
pub const PADDING_UNITS_PER_VALUE: f64 = 3.0;
/// толщина рамки: BorderWidthSerializable=1 -> 1 px = 0.75 pt
pub const BORDER_PT_PER_VALUE: f64 = 0.75;

pub const SIDE_LEFT: u8 = 1;
pub const SIDE_TOP: u8 = 2;
pub const SIDE_RIGHT: u8 = 4;
pub const SIDE_BOTTOM: u8 = 8;
pub const SIDE_ALL: u8 = SIDE_LEFT | SIDE_TOP | SIDE_RIGHT | SIDE_BOTTOM;

// ---------------------------------------------------------------------------
// Цвета
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 255 };
}

fn named_color(name: &str) -> Option<Color> {
    let c = |r, g, b| Color { r, g, b, a: 255 };
    Some(match name {
        "black" => c(0, 0, 0),
        "white" => c(255, 255, 255),
        "red" => c(255, 0, 0),
        "green" => c(0, 128, 0),
        "blue" => c(0, 0, 255),
        "yellow" => c(255, 255, 0),
        "aqua" | "cyan" => c(0, 255, 255),
        "fuchsia" | "magenta" => c(255, 0, 255),
        "lime" => c(0, 255, 0),
        "maroon" => c(128, 0, 0),
        "navy" => c(0, 0, 128),
        "olive" => c(128, 128, 0),
        "purple" => c(128, 0, 128),
        "silver" => c(192, 192, 192),
        "gray" | "grey" => c(128, 128, 128),
        "darkgray" | "darkgrey" => c(169, 169, 169),
        "lightgray" | "lightgrey" => c(211, 211, 211),
        "orange" => c(255, 165, 0),
        "brown" => c(165, 42, 42),
        "pink" => c(255, 192, 203),
        "gold" => c(255, 215, 0),
        "violet" => c(238, 130, 238),
        "indigo" => c(75, 0, 130),
        "teal" => c(0, 128, 128),
        "beige" => c(245, 245, 220),
        "ivory" => c(255, 255, 240),
        "khaki" => c(240, 230, 140),
        "lavender" => c(230, 230, 250),
        "coral" => c(255, 127, 80),
        "crimson" => c(220, 20, 60),
        "darkblue" => c(0, 0, 139),
        "darkgreen" => c(0, 100, 0),
        "darkred" => c(139, 0, 0),
        "lightblue" => c(173, 216, 230),
        "lightgreen" => c(144, 238, 144),
        "lightyellow" => c(255, 255, 224),
        "skyblue" => c(135, 206, 235),
        "salmon" => c(250, 128, 114),
        "tomato" => c(255, 99, 71),
        "tan" => c(210, 180, 140),
        "turquoise" => c(64, 224, 208),
        "transparent" | "empty" => Color::TRANSPARENT,
        _ => return None,
    })
}

fn clamp_u8(v: i64) -> u8 {
    v.clamp(0, 255) as u8
}

/// Разбирает .NET/DevExpress строку цвета: имя, R,G,B, A,R,G,B или #HEX.
pub fn parse_color(value: Option<&str>, default: Option<Color>) -> Option<Color> {
    let value = match value {
        Some(v) => v,
        None => return default,
    };
    let s = value.trim();
    if s.is_empty() {
        return default;
    }
    let low = s.to_lowercase().replace(' ', "");
    if matches!(low.as_str(), "transparent" | "empty" | "none") {
        return Some(Color::TRANSPARENT);
    }
    if let Some(hex) = s.strip_prefix('#') {
        let parsed = (|| -> Option<Color> {
            let digits: Vec<u32> = hex.chars().map(|c| c.to_digit(16)).collect::<Option<Vec<_>>>()?;
            match digits.len() {
                8 => {
                    let a = digits[0] * 16 + digits[1];
                    let r = digits[2] * 16 + digits[3];
                    let g = digits[4] * 16 + digits[5];
                    let b = digits[6] * 16 + digits[7];
                    Some(Color { r: r as u8, g: g as u8, b: b as u8, a: a as u8 })
                }
                6 => Some(Color {
                    r: (digits[0] * 16 + digits[1]) as u8,
                    g: (digits[2] * 16 + digits[3]) as u8,
                    b: (digits[4] * 16 + digits[5]) as u8,
                    a: 255,
                }),
                3 => Some(Color {
                    r: (digits[0] * 17) as u8,
                    g: (digits[1] * 17) as u8,
                    b: (digits[2] * 17) as u8,
                    a: 255,
                }),
                _ => None,
            }
        })();
        if parsed.is_some() {
            return parsed;
        }
        return default;
    }
    // Имена без пробелов/дефисов/подчёркиваний
    let key: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .collect::<String>()
        .to_lowercase();
    if let Some(c) = named_color(&key) {
        return Some(c);
    }
    // "A, R, G, B" или "R, G, B"
    let nums = number_re().find_iter(s).map(|m| m.as_str().to_string()).collect::<Vec<_>>();
    let vals: Vec<Option<f64>> = nums.iter().map(|x| x.parse::<f64>().ok()).collect();
    if vals.iter().all(|v| v.is_some()) {
        if vals.len() == 4 {
            let v: Vec<f64> = vals.into_iter().map(|x| x.unwrap()).collect();
            let (a, r, g, b) = (
                v[0].round() as i64,
                v[1].round() as i64,
                v[2].round() as i64,
                v[3].round() as i64,
            );
            return Some(Color { r: clamp_u8(r), g: clamp_u8(g), b: clamp_u8(b), a: clamp_u8(a) });
        }
        if vals.len() == 3 {
            let v: Vec<f64> = vals.into_iter().map(|x| x.unwrap()).collect();
            return Some(Color {
                r: clamp_u8(v[0].round() as i64),
                g: clamp_u8(v[1].round() as i64),
                b: clamp_u8(v[2].round() as i64),
                a: 255,
            });
        }
        if vals.len() == 1 {
            let n = (vals[0].unwrap() as i64 as u64) & 0xFFFF_FFFF;
            if n > 0xFF_FFFF {
                return Some(Color {
                    r: ((n >> 16) & 255) as u8,
                    g: ((n >> 8) & 255) as u8,
                    b: (n & 255) as u8,
                    a: ((n >> 24) & 255) as u8,
                });
            }
            return Some(Color {
                r: ((n >> 16) & 255) as u8,
                g: ((n >> 8) & 255) as u8,
                b: (n & 255) as u8,
                a: 255,
            });
        }
    }
    default
}

fn number_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[-+]?\d+(?:\.\d+)?").unwrap())
}

/// RRGGBB (без alpha).
pub fn color_hex(c: Color) -> String {
    format!("{:02X}{:02X}{:02X}", c.r, c.g, c.b)
}

pub fn color_hex_argb(c: Color) -> String {
    format!("{:02X}{:02X}{:02X}{:02X}", c.a, c.r, c.g, c.b)
}

pub fn color_rgb_float(c: Color) -> (f64, f64, f64) {
    (c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0)
}

pub fn color_css(c: Color) -> String {
    if c.a >= 255 {
        format!("#{}", color_hex(c))
    } else {
        format!("rgba({},{},{},{:.3})", c.r, c.g, c.b, c.a as f64 / 255.0)
    }
}

// ---------------------------------------------------------------------------
// Стили
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VAlign {
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Debug)]
pub struct Style {
    pub font_family: String,
    pub font_size: f64,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,

    pub fore: Color,
    pub back: Option<Color>,
    pub border_color: Color,
    pub sides: u8,
    pub border_width_pt: f64,
    pub border_dash: String,

    /// padding в единицах PRNX (1/300 дюйма): left, top, right, bottom
    pub padding: [f64; 4],

    pub h_align: HAlign,
    pub v_align: VAlign,
    pub wrap: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            font_family: "Arial".to_string(),
            font_size: 9.0,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            fore: Color::BLACK,
            back: None,
            border_color: Color::BLACK,
            sides: 0,
            border_width_pt: 0.0,
            border_dash: "Solid".to_string(),
            padding: [0.0; 4],
            h_align: HAlign::Left,
            v_align: VAlign::Top,
            wrap: true,
        }
    }
}

fn font_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^\s*(.*?),\s*([0-9]+(?:[.,][0-9]+)?)\s*pt(.*)$").unwrap())
}

fn pt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)([0-9]+(?:[.,][0-9]+)?)\s*pt").unwrap())
}

/// Возвращает (family, size, bold, italic, underline, strike).
fn parse_font(font_str: &str) -> (String, f64, bool, bool, bool, bool) {
    let mut family = "Arial".to_string();
    let mut size = 9.0f64;
    let rest: String;
    if font_str.is_empty() {
        return (family, size, false, false, false, false);
    }
    if let Some(cap) = font_re().captures(font_str) {
        let fam = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        family = if fam.is_empty() { "Arial".to_string() } else { fam.to_string() };
        size = cap
            .get(2)
            .map(|m| m.as_str().replace(',', ".").parse::<f64>().unwrap_or(9.0))
            .unwrap_or(9.0);
        rest = cap.get(3).map(|m| m.as_str().to_string()).unwrap_or_default();
    } else {
        let first = font_str.split(',').next().unwrap_or("").trim();
        family = if first.is_empty() { "Arial".to_string() } else { first.to_string() };
        rest = font_str.to_string();
        if let Some(cap) = pt_re().captures(font_str) {
            if let Some(m) = cap.get(1) {
                if let Ok(v) = m.as_str().replace(',', ".").parse::<f64>() {
                    size = v;
                }
            }
        }
    }
    let low = rest.to_lowercase();
    let mut bold = false;
    let mut italic = false;
    let mut underline = false;
    let mut strike = false;
    if let Some(pos) = low.find("style=") {
        let styles = &low[pos + "style=".len()..];
        bold = styles.contains("bold");
        italic = styles.contains("italic");
        underline = styles.contains("underline");
        strike = styles.contains("strikeout") || styles.contains("strike");
    }
    (family, size, bold, italic, underline, strike)
}

fn parse_padding(value: Option<&str>) -> [f64; 4] {
    let s = match value {
        Some(v) if !v.is_empty() => v,
        _ => return [0.0; 4],
    };
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).take(4).collect();
    let mut nums: Vec<f64> = Vec::new();
    for p in &parts {
        match p.parse::<f64>() {
            Ok(v) => nums.push(v),
            Err(_) => return [0.0; 4],
        }
    }
    match nums.len() {
        1 => nums = vec![nums[0]; 4],
        2 => nums = vec![nums[0], nums[1], nums[0], nums[1]],
        3 => nums = vec![nums[0], nums[1], nums[2], nums[1]],
        _ => {}
    }
    if nums.len() < 4 {
        return [0.0; 4];
    }
    [
        nums[0] * PADDING_UNITS_PER_VALUE,
        nums[1] * PADDING_UNITS_PER_VALUE,
        nums[2] * PADDING_UNITS_PER_VALUE,
        nums[3] * PADDING_UNITS_PER_VALUE,
    ]
}

fn parse_sides(value: Option<&str>) -> u8 {
    let s = match value {
        Some(v) => v,
        None => return 0,
    };
    let low = s.trim().to_lowercase();
    if low.is_empty() || low == "none" {
        return 0;
    }
    if low == "all" {
        return SIDE_ALL;
    }
    let mut res = 0u8;
    for tok in low.split(|c: char| c == ',' || c == ';' || c == '|' || c.is_whitespace()) {
        let tok = tok.trim();
        match tok {
            "left" => res |= SIDE_LEFT,
            "top" => res |= SIDE_TOP,
            "right" => res |= SIDE_RIGHT,
            "bottom" => res |= SIDE_BOTTOM,
            _ => {}
        }
    }
    res
}

fn parse_alignments(raw: &HashMap<String, String>) -> (HAlign, VAlign, bool) {
    let ta = raw.get("TextAlignment").map(|s| s.as_str()).unwrap_or("");
    let sf = raw.get("StringFormat").map(|s| s.as_str()).unwrap_or("");
    let mut h: Option<HAlign> = None;
    let mut v: Option<VAlign> = None;
    let tal = ta.to_lowercase();
    for (prefix, vv) in [
        ("top", VAlign::Top),
        ("middle", VAlign::Middle),
        ("bottom", VAlign::Bottom),
    ] {
        if let Some(rest) = tal.strip_prefix(prefix) {
            let hv = match rest {
                "left" => Some(HAlign::Left),
                "center" => Some(HAlign::Center),
                "right" => Some(HAlign::Right),
                _ => None,
            };
            if let Some(hv) = hv {
                h = Some(hv);
                v = Some(vv);
            }
            break;
        }
    }
    if (h.is_none() || v.is_none()) && !sf.is_empty() {
        let parts: Vec<&str> = sf.split(';').collect();
        if h.is_none() {
            if let Some(first) = parts.first() {
                h = match first.trim().to_lowercase().as_str() {
                    "near" => Some(HAlign::Left),
                    "center" => Some(HAlign::Center),
                    "far" => Some(HAlign::Right),
                    _ => None,
                };
            }
        }
        if v.is_none() {
            if let Some(second) = parts.get(1) {
                v = match second.trim().to_lowercase().as_str() {
                    "near" => Some(VAlign::Top),
                    "center" => Some(VAlign::Middle),
                    "far" => Some(VAlign::Bottom),
                    _ => None,
                };
            }
        }
    }
    let wrap = !sf.to_lowercase().contains("nowrap");
    (h.unwrap_or(HAlign::Left), v.unwrap_or(VAlign::Top), wrap)
}

/// Создаёт Style из словаря атрибутов XML (Style / SharedStyles).
pub fn make_style(raw: &HashMap<String, String>, base: &Style) -> Style {
    let mut font_family = base.font_family.clone();
    let mut font_size = base.font_size;
    let mut bold = base.bold;
    let mut italic = base.italic;
    let mut underline = base.underline;
    let mut strike = base.strike;
    if let Some(font) = raw.get("Font") {
        if !font.is_empty() {
            let (f, s, b, i, u, st) = parse_font(font);
            font_family = f;
            font_size = s;
            bold = b;
            italic = i;
            underline = u;
            strike = st;
        }
    }
    let fore = if let Some(v) = raw.get("ForeColor") {
        parse_color(Some(v), Some(base.fore)).unwrap_or(base.fore)
    } else {
        base.fore
    };
    let back = if let Some(v) = raw.get("BackColor") {
        match parse_color(Some(v), None) {
            Some(c) if c.a == 0 => None,
            other => other,
        }
    } else {
        base.back
    };
    let border_color = if let Some(v) = raw.get("BorderColor") {
        parse_color(Some(v), Some(base.border_color)).unwrap_or(base.border_color)
    } else {
        base.border_color
    };
    let sides = if let Some(v) = raw.get("Sides") {
        parse_sides(Some(v))
    } else {
        base.sides
    };
    let border_dash = raw
        .get("BorderDashStyle")
        .cloned()
        .unwrap_or_else(|| base.border_dash.clone());
    let border_width = if let Some(v) = raw.get("BorderWidthSerializable") {
        v.replace(',', ".").parse::<f64>().map(|x| x * BORDER_PT_PER_VALUE).unwrap_or(base.border_width_pt)
    } else {
        base.border_width_pt
    };
    let padding = if let Some(v) = raw.get("Padding") {
        parse_padding(Some(v))
    } else {
        base.padding
    };
    let (h_align, v_align, wrap) = if raw.contains_key("TextAlignment") || raw.contains_key("StringFormat") {
        parse_alignments(raw)
    } else {
        (base.h_align, base.v_align, base.wrap)
    };
    Style {
        font_family,
        font_size: font_size.max(1.0),
        bold,
        italic,
        underline,
        strike,
        fore,
        back,
        border_color,
        sides,
        border_width_pt: border_width,
        border_dash,
        padding,
        h_align,
        v_align,
        wrap,
    }
}

pub fn style_has_visual(st: &Style) -> bool {
    if let Some(b) = st.back {
        if b.a > 0 {
            return true;
        }
    }
    st.sides != 0 && st.border_width_pt > 0.0 && st.border_color.a > 0
}

// ---------------------------------------------------------------------------
// Дата/время и .NET-форматирование
// ---------------------------------------------------------------------------

const RU_MONTHS: [&str; 12] = [
    "января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря",
];
const RU_MONTHS_SHORT: [&str; 12] = [
    "янв.", "февр.", "мар.", "апр.", "мая", "июня", "июля", "авг.", "сент.", "окт.", "нояб.", "дек.",
];
const RU_WEEKDAYS: [&str; 7] = [
    "понедельник", "вторник", "среда", "четверг", "пятница", "суббота", "воскресенье",
];
const RU_WEEKDAYS_SHORT: [&str; 7] = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"];

#[derive(Clone, Debug)]
pub struct Now {
    pub naive: NaiveDateTime,
    /// Смещение локального времени от UTC в минутах (для метаданных PDF).
    pub offset_min: i32,
}

impl Now {
    pub fn local() -> Self {
        let l = Local::now();
        let offset_min = l.offset().fix().local_minus_utc() / 60;
        Now { naive: l.naive_local(), offset_min }
    }
}

/// Подмножество .NET DateTime.ToString(format) с русскими месяцами.
pub fn format_net_datetime(dt: &NaiveDateTime, offset_min: i32, fmt: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = fmt.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let starts = |i: usize, pat: &str| -> bool {
        let p: Vec<char> = pat.chars().collect();
        if i + p.len() > n {
            return false;
        }
        chars[i..i + p.len()] == p[..]
    };
    let month = dt.month() as usize;
    let weekday = dt.weekday().num_days_from_monday() as usize;
    let micro = dt.nanosecond() / 1000;
    while i < n {
        let ch = chars[i];
        if ch == '\\' && i + 1 < n {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if ch == '\'' || ch == '"' {
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == ch) {
                let j = i + 1 + rel;
                let lit: String = chars[i + 1..j].iter().collect();
                out.push_str(&lit);
                i = j + 1;
                continue;
            } else {
                out.extend(&chars[i + 1..]);
                break;
            }
        }
        if starts(i, "yyyy") {
            out.push_str(&format!("{:04}", dt.year()));
            i += 4;
        } else if starts(i, "yy") {
            out.push_str(&format!("{:02}", dt.year().rem_euclid(100)));
            i += 2;
        } else if starts(i, "MMMM") {
            out.push_str(RU_MONTHS[month - 1]);
            i += 4;
        } else if starts(i, "MMM") {
            out.push_str(RU_MONTHS_SHORT[month - 1]);
            i += 3;
        } else if starts(i, "MM") {
            out.push_str(&format!("{:02}", month));
            i += 2;
        } else if ch == 'M' {
            out.push_str(&month.to_string());
            i += 1;
        } else if starts(i, "dddd") {
            out.push_str(RU_WEEKDAYS[weekday]);
            i += 4;
        } else if starts(i, "ddd") {
            out.push_str(RU_WEEKDAYS_SHORT[weekday]);
            i += 3;
        } else if starts(i, "dd") {
            out.push_str(&format!("{:02}", dt.day()));
            i += 2;
        } else if ch == 'd' {
            out.push_str(&dt.day().to_string());
            i += 1;
        } else if starts(i, "HH") {
            out.push_str(&format!("{:02}", dt.hour()));
            i += 2;
        } else if ch == 'H' {
            out.push_str(&dt.hour().to_string());
            i += 1;
        } else if starts(i, "hh") {
            let h12 = match dt.hour() % 12 {
                0 => 12,
                x => x,
            };
            out.push_str(&format!("{:02}", h12));
            i += 2;
        } else if ch == 'h' {
            let h12 = match dt.hour() % 12 {
                0 => 12,
                x => x,
            };
            out.push_str(&h12.to_string());
            i += 1;
        } else if starts(i, "mm") {
            out.push_str(&format!("{:02}", dt.minute()));
            i += 2;
        } else if ch == 'm' {
            out.push_str(&dt.minute().to_string());
            i += 1;
        } else if starts(i, "ss") {
            out.push_str(&format!("{:02}", dt.second()));
            i += 2;
        } else if ch == 's' {
            out.push_str(&dt.second().to_string());
            i += 1;
        } else if starts(i, "fff") {
            out.push_str(&format!("{:03}", micro / 1000));
            i += 3;
        } else if starts(i, "ff") {
            out.push_str(&format!("{:02}", micro / 10000));
            i += 2;
        } else if ch == 'f' {
            out.push_str(&(micro / 100000).to_string());
            i += 1;
        } else if starts(i, "tt") {
            out.push_str(if dt.hour() < 12 { "AM" } else { "PM" });
            i += 2;
        } else if ch == 't' {
            out.push(if dt.hour() < 12 { 'A' } else { 'P' });
            i += 1;
        } else if ch == 'z' {
            let sign = if offset_min >= 0 { "+" } else { "-" };
            let tm = offset_min.abs();
            if starts(i, "zzz") {
                out.push_str(&format!("{}{:02}:{:02}", sign, tm / 60, tm % 60));
                i += 3;
            } else if starts(i, "zz") {
                out.push_str(&format!("{}{:02}", sign, tm / 60));
                i += 2;
            } else {
                out.push_str(&format!("{}{}", sign, tm / 60));
                i += 1;
            }
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

/// Подмножество .NET TimeSpan.ToString(format); total_us — микросекунды.
pub fn format_net_timespan(total_us: i64, fmt: &str) -> String {
    let sign = if total_us < 0 { "-" } else { "" };
    let mut rem = total_us.unsigned_abs();
    let day_us = 86_400u64 * 1_000_000;
    let hour_us = 3_600u64 * 1_000_000;
    let min_us = 60u64 * 1_000_000;
    let days = rem / day_us;
    rem %= day_us;
    let hours = rem / hour_us;
    rem %= hour_us;
    let minutes = rem / min_us;
    rem %= min_us;
    let seconds = rem / 1_000_000;
    let micro = rem % 1_000_000;
    let chars: Vec<char> = fmt.chars().collect();
    let n = chars.len();
    let mut out = String::new();
    let mut i = 0usize;
    let starts = |i: usize, pat: &str| -> bool {
        let p: Vec<char> = pat.chars().collect();
        if i + p.len() > n {
            return false;
        }
        chars[i..i + p.len()] == p[..]
    };
    while i < n {
        if chars[i] == '\\' && i + 1 < n {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if starts(i, "dd") {
            out.push_str(&format!("{:02}", days));
            i += 2;
        } else if chars[i] == 'd' {
            out.push_str(&days.to_string());
            i += 1;
        } else if starts(i, "hh") {
            out.push_str(&format!("{:02}", hours));
            i += 2;
        } else if chars[i] == 'h' {
            out.push_str(&hours.to_string());
            i += 1;
        } else if starts(i, "mm") {
            out.push_str(&format!("{:02}", minutes));
            i += 2;
        } else if chars[i] == 'm' {
            out.push_str(&minutes.to_string());
            i += 1;
        } else if starts(i, "ss") {
            out.push_str(&format!("{:02}", seconds));
            i += 2;
        } else if chars[i] == 's' {
            out.push_str(&seconds.to_string());
            i += 1;
        } else if starts(i, "fff") {
            out.push_str(&format!("{:03}", micro / 1000));
            i += 3;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    format!("{}{}", sign, out)
}

/// Значение для форматирования (аналог Python Any в format_net_value).
#[derive(Clone, Debug)]
pub enum Value {
    None,
    Int(i64),
    Float(f64),
    Str(String),
    DateTime(NaiveDateTime, i32),
    TimeSpan(i64),
}

impl Value {
    pub fn plain(&self) -> String {
        match self {
            Value::None => "None".to_string(),
            Value::Int(v) => v.to_string(),
            Value::Float(v) => format!("{:?}", v),
            Value::Str(s) => s.clone(),
            Value::DateTime(dt, _) => {
                if dt.and_utc().timestamp_subsec_micros() == 0 {
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                } else {
                    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
                }
            }
            Value::TimeSpan(us) => {
                let neg = *us < 0;
                let mut rem = us.unsigned_abs();
                let day_us = 86_400u64 * 1_000_000;
                let days = rem / day_us;
                rem %= day_us;
                let h = rem / 3_600_000_000;
                rem %= 3_600_000_000;
                let m = rem / 60_000_000;
                rem %= 60_000_000;
                let s = rem / 1_000_000;
                let mic = rem % 1_000_000;
                let mut st = String::new();
                if neg {
                    st.push('-');
                }
                if days > 0 {
                    st.push_str(&format!("{} day{}, ", days, if days == 1 { "" } else { "s" }));
                }
                st.push_str(&format!("{}:{:02}:{:02}", h, m, s));
                if mic > 0 {
                    st.push_str(&format!(".{:06}", mic));
                }
                st
            }
        }
    }
}

fn group_thousands(s: &str) -> String {
    let (sign, digits) = if let Some(rest) = s.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", s)
    };
    let mut out = String::new();
    let n = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (n - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    format!("{}{}", sign, out)
}

fn format_fixed_grouped(v: f64, decimals: usize, thousands: bool) -> String {
    let s = format!("{:.*}", decimals, v);
    let (int_part, frac_part) = match s.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (s.as_str(), None),
    };
    let int_out = if thousands { group_thousands(int_part) } else { int_part.to_string() };
    match frac_part {
        Some(f) => format!("{},{}", int_out, f),
        None => int_out,
    }
}

fn read_precision_before_suffix(fmt: &str) -> Option<usize> {
    let prefix = &fmt[..fmt.len() - 1];
    prefix.parse::<usize>().ok()
}

/// Мини-версия .NET ToString(format) для значений TextValue.
pub fn format_net_value(value: &Value, fmt: Option<&str>, type_name: Option<&str>) -> String {
    match value {
        Value::None => String::new(),
        Value::DateTime(dt, off) => match fmt {
            Some(f) if !f.is_empty() => format_net_datetime(dt, *off, f),
            _ => dt.format("%d.%m.%Y %H:%M:%S").to_string(),
        },
        Value::TimeSpan(us) => match fmt {
            Some(f) if !f.is_empty() => format_net_timespan(*us, f),
            _ => value.plain(),
        },
        Value::Int(iv) => {
            let fv = *iv as f64;
            let fmt = match fmt {
                Some(f) if !f.is_empty() => f,
                _ => return iv.to_string(),
            };
            let last = fmt.chars().last().unwrap_or(' ');
            match last {
                'f' | 'F' => {
                    if let Some(prec) = read_precision_before_suffix(fmt) {
                        return format!("{:.*}", prec, fv);
                    }
                }
                'n' | 'N' => {
                    if let Some(prec) = read_precision_before_suffix(fmt) {
                        return format_fixed_grouped(fv, prec, true);
                    }
                }
                'p' | 'P' => {
                    if let Some(prec) = read_precision_before_suffix(fmt) {
                        return format!("{:.*} %", prec, fv * 100.0);
                    }
                }
                _ => {}
            }
            if fmt.starts_with('0') || fmt.starts_with('#') {
                let decimals = if let Some((_, after)) = fmt.split_once('.') {
                    after.chars().count()
                } else {
                    0
                };
                let thousands = fmt.contains(',') || fmt.contains(' ');
                return format_fixed_grouped(fv, decimals, thousands);
            }
            iv.to_string()
        }
        Value::Float(fv) => {
            let fmt = match fmt {
                Some(f) if !f.is_empty() => f,
                _ => return format!("{:?}", fv),
            };
            let last = fmt.chars().last().unwrap_or(' ');
            match last {
                'f' | 'F' => {
                    if let Some(prec) = read_precision_before_suffix(fmt) {
                        return format!("{:.*}", prec, fv);
                    }
                }
                'n' | 'N' => {
                    if let Some(prec) = read_precision_before_suffix(fmt) {
                        return format_fixed_grouped(*fv, prec, true);
                    }
                }
                'p' | 'P' => {
                    if let Some(prec) = read_precision_before_suffix(fmt) {
                        return format!("{:.*} %", prec, fv * 100.0);
                    }
                }
                _ => {}
            }
            if fmt.starts_with('0') || fmt.starts_with('#') {
                let decimals = if let Some((_, after)) = fmt.split_once('.') {
                    after.chars().count()
                } else {
                    0
                };
                let thousands = fmt.contains(',') || fmt.contains(' ');
                return format_fixed_grouped(*fv, decimals, thousands);
            }
            format!("{:?}", fv)
        }
        Value::Str(s) => {
            if let Some(tn) = type_name {
                if tn.contains("DateTime") {
                    if let Some((dt, off)) = parse_iso_datetime(s) {
                        return match fmt {
                            Some(f) if !f.is_empty() => format_net_datetime(&dt, off, f),
                            _ => s.clone(),
                        };
                    }
                    return s.clone();
                }
                if tn.contains("TimeSpan") {
                    let parts: Vec<&str> = s.split(':').collect();
                    if parts.len() >= 2 {
                        if let (Ok(h), Ok(m)) = (parts[0].trim().parse::<i64>(), parts[1].trim().parse::<i64>()) {
                            let sec = if parts.len() > 2 {
                                parts[2].trim().parse::<f64>().unwrap_or(0.0)
                            } else {
                                0.0
                            };
                            let total_us = ((h * 3600 + m * 60) as f64 * 1_000_000.0 + sec * 1_000_000.0) as i64;
                            return match fmt {
                                Some(f) if !f.is_empty() => format_net_timespan(total_us, f),
                                _ => s.clone(),
                            };
                        }
                    }
                    return s.clone();
                }
            }
            s.clone()
        }
    }
}

pub fn parse_iso_datetime(s: &str) -> Option<(NaiveDateTime, i32)> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        let off = dt.offset().local_minus_utc() / 60;
        return Some((dt.naive_local(), off));
    }
    let s2 = s.trim();
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s2, fmt) {
            return Some((dt, 0));
        }
    }
    None
}

enum CompositePart {
    Lit(String),
    Field(String),
}

fn split_composite_format(fmt: &str) -> Vec<CompositePart> {
    let chars: Vec<char> = fmt.chars().collect();
    let n = chars.len();
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut i = 0usize;
    while i < n {
        let ch = chars[i];
        if ch == '{' && i + 1 < n && chars[i + 1] == '{' {
            lit.push('{');
            i += 2;
            continue;
        }
        if ch == '}' && i + 1 < n && chars[i + 1] == '}' {
            lit.push('}');
            i += 2;
            continue;
        }
        if ch == '{' {
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == '}') {
                let j = i + 1 + rel;
                if !lit.is_empty() {
                    parts.push(CompositePart::Lit(std::mem::take(&mut lit)));
                }
                let spec: String = chars[i + 1..j].iter().collect();
                parts.push(CompositePart::Field(spec));
                i = j + 1;
                continue;
            } else {
                lit.extend(&chars[i..]);
                break;
            }
        }
        lit.push(ch);
        i += 1;
    }
    if !lit.is_empty() {
        parts.push(CompositePart::Lit(lit));
    }
    parts
}

/// Аналог string.Format с ограниченной поддержкой {index[,align][:format]}.
pub fn format_net_composite(fmt: &str, args: &[Value]) -> String {
    let mut out = String::new();
    for part in split_composite_format(fmt) {
        match part {
            CompositePart::Lit(s) => out.push_str(&s),
            CompositePart::Field(spec0) => {
                let mut spec = spec0.as_str();
                let mut align: Option<i64> = None;
                if let Some((left, right)) = spec.split_once(',') {
                    spec = left;
                    align = right.trim().parse::<i64>().ok();
                }
                let mut fmt_s: Option<&str> = None;
                if let Some((left, right)) = spec.split_once(':') {
                    spec = left;
                    fmt_s = Some(right);
                }
                let arg: Value = match spec.trim().parse::<usize>() {
                    Ok(idx) if idx < args.len() => args[idx].clone(),
                    _ => Value::None,
                };
                let mut s = match fmt_s {
                    Some(f) if !f.is_empty() => format_net_value(&arg, Some(f), None),
                    _ => match &arg {
                        Value::None => String::new(),
                        other => other.plain(),
                    },
                };
                if let Some(a) = align {
                    if a != 0 {
                        let width = a.unsigned_abs() as usize;
                        let cur = s.chars().count();
                        if cur < width {
                            let pad = " ".repeat(width - cur);
                            if a > 0 {
                                s = format!("{}{}", pad, s);
                            } else {
                                s.push_str(&pad);
                            }
                        }
                    }
                }
                out.push_str(&s);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Модель документа PRNX
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Brick {
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub style: Style,
    pub text: Option<String>,
    pub attrs: HashMap<String, String>,
    pub children: Vec<Brick>,
}

#[derive(Clone, Debug)]
pub struct Page {
    pub number: usize,
    pub width: f64,
    pub height: f64,
    pub bricks: Vec<Brick>,
    pub background: Color,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub path: PathBuf,
    pub pages: Vec<Page>,
    pub title: String,
    pub background: Color,
}

#[derive(Clone, Debug)]
pub struct Visual {
    pub kind: String, // "text" | "rect"
    pub brick_type: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub style: Style,
    pub text: Option<String>,
    pub leaf: bool,
}

#[derive(Debug)]
pub struct PrnxError(pub String);

impl std::fmt::Display for PrnxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for PrnxError {}

pub type Result<T> = std::result::Result<T, PrnxError>;

fn parse_rect(value: Option<&str>) -> (f64, f64, f64, f64) {
    let s = match value {
        Some(v) => v,
        None => return (0.0, 0.0, 0.0, 0.0),
    };
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).take(4).collect();
    let mut nums = Vec::new();
    for p in parts {
        match p.parse::<f64>() {
            Ok(v) => nums.push(v),
            Err(_) => return (0.0, 0.0, 0.0, 0.0),
        }
    }
    while nums.len() < 4 {
        nums.push(0.0);
    }
    (nums[0], nums[1], nums[2], nums[3])
}

fn parse_page_indices(value: &str) -> Vec<i64> {
    let mut res = Vec::new();
    for tok in value.trim().split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        if tok.is_empty() {
            continue;
        }
        if let Some((a, b)) = tok.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.parse::<i64>(), b.parse::<i64>()) {
                if a <= b && b - a < 100_000 {
                    res.extend(a..=b);
                }
            }
        } else if let Ok(v) = tok.parse::<i64>() {
            res.push(v);
        }
    }
    res
}

fn decode_utf16(bytes: &[u8]) -> String {
    if bytes.len() < 2 {
        return String::new();
    }
    let le = match (bytes[0], bytes[1]) {
        (0xFF, 0xFE) => true,
        (0xFE, 0xFF) => false,
        _ => true,
    };
    let body = &bytes[2..];
    let units: Vec<u16> = body
        .chunks_exact(2)
        .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
        .collect();
    char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect()
}

struct XmlDoc {
    text: String,
}

fn read_xml(path: &Path) -> Result<XmlDoc> {
    let raw = fs::read(path).map_err(|e| PrnxError(format!("Не удалось прочитать {}: {}", path.display(), e)))?;
    let mut data = if raw.starts_with(&[0x1F, 0x8B]) {
        let mut dec = GzDecoder::new(&raw[..]);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).map_err(|e| {
            PrnxError(format!(
                "Не удалось распаковать gzip в {}: {}",
                path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                e
            ))
        })?;
        out
    } else {
        raw
    };
    let mut text = if data.starts_with(&[0xFF, 0xFE]) || data.starts_with(&[0xFE, 0xFF]) {
        let decoded = decode_utf16(&data);
        // Нормализуем XML-декларацию: после перекодировки в UTF-8 она не должна
        // объявлять другую кодировку.
        if decoded.starts_with("<?xml") {
            if let Some(pos) = decoded.find("?>") {
                format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{}", &decoded[pos + 2..])
            } else {
                decoded
            }
        } else {
            decoded
        }
    } else {
        if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
            data.drain(0..3);
        }
        String::from_utf8(data).map_err(|e| PrnxError(format!("Файл не является корректным XML PRNX: {}", e)))?
    };
    if text.is_empty() {
        text = String::new();
    }
    Ok(XmlDoc { text })
}

fn label_text_from_attrs(attrs: &HashMap<String, String>) -> String {
    if let Some(t) = attrs.get("Text") {
        return t.clone();
    }
    let tv = match attrs.get("TextValue") {
        Some(v) => v.clone(),
        None => return String::new(),
    };
    let tname = attrs.get("TextValue_type").cloned().unwrap_or_default();
    let fmt = attrs.get("TextValueFormatString").or_else(|| attrs.get("XlsxFormatString")).cloned();
    let mut val = Value::Str(tv.clone());
    if tname.contains("DateTime") && !tv.is_empty() {
        if let Some((dt, off)) = parse_iso_datetime(&tv) {
            val = Value::DateTime(dt, off);
        }
    } else if tname.contains("TimeSpan") && !tv.is_empty() {
        let parts: Vec<&str> = tv.split(':').collect();
        if parts.len() >= 2 {
            if let (Ok(h), Ok(m)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
                let s = if parts.len() > 2 { parts[2].parse::<f64>().unwrap_or(0.0) } else { 0.0 };
                val = Value::TimeSpan(((h * 3600 + m * 60) as f64 * 1e6 + s * 1e6) as i64);
            }
        }
    } else if ["Int", "Double", "Single", "Decimal", "Float"].iter().any(|t| tname.contains(t)) && !tv.is_empty() {
        let s = tv.replace(',', ".");
        if s.contains('.') || s.contains('e') || s.contains('E') {
            if let Ok(f) = s.parse::<f64>() {
                val = Value::Float(f);
            } else {
                val = Value::Str(tv.clone());
            }
        } else if let Ok(i) = s.parse::<i64>() {
            val = Value::Int(i);
        } else {
            val = Value::Str(tv.clone());
        }
    }
    format_net_value(&val, fmt.as_deref(), if tname.is_empty() { None } else { Some(&tname) })
}

struct BrickParser {
    shared: HashMap<String, HashMap<String, String>>,
}

impl BrickParser {
    fn parse<'a, 'input>(&self, node: roxmltree::Node<'a, 'input>, parent_style: &Style) -> Brick {
        let attrs: HashMap<String, String> = node
            .attributes()
            .map(|a| (a.name().to_string(), a.value().to_string()))
            .collect();
        let kind = attrs
            .get("BrickType")
            .cloned()
            .unwrap_or_else(|| node.tag_name().name().to_string());
        let (x, y, w, h) = parse_rect(attrs.get("Rect").map(|s| s.as_str()));
        let mut raw: HashMap<String, String> = HashMap::new();
        if let Some(st_ref) = attrs.get("Style") {
            if let Some(shared) = self.shared.get(st_ref.trim()) {
                raw.extend(shared.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
        if let Some(inline) = node.children().find(|c| c.is_element() && c.tag_name().name() == "Style") {
            for a in inline.attributes() {
                raw.insert(a.name().to_string(), a.value().to_string());
            }
        }
        let st = if !raw.is_empty() { make_style(&raw, parent_style) } else { parent_style.clone() };
        let mut children = Vec::new();
        for c in node.children().filter(|c| c.is_element()) {
            let tag = c.tag_name().name();
            if tag == "Bricks" || tag == "InnerBricks" {
                for item in c.children().filter(|n| n.is_element()) {
                    children.push(self.parse(item, &st));
                }
            }
        }
        let non_text_container = matches!(kind.as_str(), "Table" | "Row" | "CompositeBrick" | "Panel");
        let text = if kind == "Label" || (!non_text_container && attrs.contains_key("Text")) {
            Some(label_text_from_attrs(&attrs))
        } else if attrs.contains_key("Text") && !matches!(kind.as_str(), "Table" | "Row" | "CompositeBrick" | "PageInfoText") {
            Some(attrs.get("Text").cloned().unwrap_or_default())
        } else {
            None
        };
        Brick { kind, x, y, w, h, style: st, text, attrs, children }
    }
}

fn first_child<'a, 'input>(node: roxmltree::Node<'a, 'input>, name: &str) -> Option<roxmltree::Node<'a, 'input>> {
    node.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

/// Читает .prnx и возвращает объект Report.
pub fn load_prnx(path: &Path) -> Result<Report> {
    let doc = read_xml(path)?;
    let root = roxmltree::Document::parse(&doc.text)
        .map_err(|e| PrnxError(format!("Файл не является корректным XML PRNX: {}", e)))?;
    let root = root.root_element();
    if root.tag_name().name() != "PreviewSerializer" {
        return Err(PrnxError(format!(
            "Неизвестный формат: корневой элемент <{}>, ожидался <PreviewSerializer>. Это точно файл отчёта DevExpress (.prnx)?",
            root.tag_name().name()
        )));
    }
    let mut shared: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut page_bg = Color::WHITE;
    let fallback_title = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut report_title = fallback_title.clone();
    let mut page_meta: HashMap<i64, (f64, f64)> = HashMap::new();
    if let Some(options) = first_child(root, "Options") {
        if let Some(bg) = parse_color(options.attribute("PageBackColor"), None) {
            if bg.a > 0 {
                page_bg = bg;
            }
        }
        if let Some(name) = options.attribute("Name") {
            if !name.is_empty() {
                report_title = name.to_string();
            }
        }
        if let Some(ss) = first_child(options, "SharedStyles") {
            let mut auto_idx = 0usize;
            for it in ss.children().filter(|c| c.is_element()) {
                let attrs: HashMap<String, String> = it
                    .attributes()
                    .map(|a| (a.name().to_string(), a.value().to_string()))
                    .collect();
                let key = match it.attribute("Index") {
                    Some(v) => v.trim().to_string(),
                    None => {
                        let k = shared.len().max(auto_idx).to_string();
                        auto_idx += 1;
                        k
                    }
                };
                shared.insert(key, attrs);
            }
        }
        if let Some(pd) = first_child(options, "PageData") {
            for it in pd.children().filter(|c| c.is_element()) {
                let idxs = parse_page_indices(it.attribute("PageIndices").unwrap_or(""));
                let mut w_in: Option<f64> = None;
                let mut h_in: Option<f64> = None;
                if let Some(sz) = it.attribute("Size") {
                    let vals: Vec<f64> = sz.split(',').take(2).filter_map(|v| v.trim().parse::<f64>().ok()).collect();
                    if vals.len() == 2 {
                        w_in = Some(vals[0]);
                        h_in = Some(vals[1]);
                    }
                }
                if w_in.is_none() || h_in.is_none() {
                    let kind = it.attribute("PaperKind").unwrap_or("A4");
                    if kind == "Letter" {
                        w_in = Some(850.0);
                        h_in = Some(1100.0);
                    } else {
                        w_in = Some(827.0);
                        h_in = Some(1169.0);
                    }
                }
                let mut w_in = w_in.unwrap();
                let mut h_in = h_in.unwrap();
                let landscape = it.attribute("Landscape").unwrap_or("false").eq_ignore_ascii_case("true");
                if landscape && w_in < h_in {
                    std::mem::swap(&mut w_in, &mut h_in);
                }
                for idx in idxs {
                    page_meta.insert(idx, (w_in * PADDING_UNITS_PER_VALUE, h_in * PADDING_UNITS_PER_VALUE));
                }
            }
        }
    }
    let parser = BrickParser { shared };
    let mut page_els: Vec<(i64, roxmltree::Node<'_, '_>)> = Vec::new();
    for ch in root.children().filter(|c| c.is_element()) {
        let name = ch.tag_name().name();
        if let Some(rest) = name.strip_prefix("Page") {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = rest.parse::<i64>() {
                    page_els.push((n, ch));
                }
            }
        }
    }
    page_els.sort_by_key(|(n, _)| *n);
    if page_els.is_empty() {
        return Err(PrnxError("В файле не найдено ни одной страницы (<Page1> и т.п.).".to_string()));
    }
    let default_style = Style::default();
    let mut pages: Vec<Page> = Vec::new();
    for (seq, (page_tag_no, pel)) in page_els.iter().enumerate() {
        let page_index = if *page_tag_no >= 1 { *page_tag_no - 1 } else { seq as i64 };
        let mut bricks = Vec::new();
        for ch in pel.children().filter(|c| c.is_element()) {
            let tag = ch.tag_name().name();
            if tag == "InnerBricks" || tag == "Bricks" {
                for item in ch.children().filter(|n| n.is_element()) {
                    bricks.push(parser.parse(item, &default_style));
                }
            }
        }
        if bricks.is_empty() {
            for item in pel.children().filter(|n| n.is_element()) {
                if item.attribute("BrickType").is_some() {
                    bricks.push(parser.parse(item, &default_style));
                }
            }
        }
        let mut width: Option<f64> = None;
        let mut height: Option<f64> = None;
        if let Some((w, h)) = page_meta.get(&page_index) {
            width = Some(*w);
            height = Some(*h);
        }
        if width.is_none() {
            let max_x = bricks.iter().map(|b| b.x + b.w).fold(f64::NEG_INFINITY, f64::max);
            let max_y = bricks.iter().map(|b| b.y + b.h).fold(f64::NEG_INFINITY, f64::max);
            let mx = if bricks.is_empty() { 1.0 } else { max_x.max(1.0) };
            let my = if bricks.is_empty() { 1.0 } else { max_y.max(1.0) };
            if bricks.len() == 1 && bricks[0].kind == "CompositeBrick" && bricks[0].x > 0.0 && bricks[0].y > 0.0 {
                width = Some(bricks[0].x + mx);
                height = Some(bricks[0].y + my);
            } else {
                let pref = parse_rect(pel.attribute("Rect"));
                width = Some(mx.max(pref.2));
                height = Some(my.max(pref.3));
            }
        }
        let max_x = bricks.iter().map(|b| b.x + b.w).fold(0.0f64, f64::max);
        let max_y = bricks.iter().map(|b| b.y + b.h).fold(0.0f64, f64::max);
        let mut width = width.unwrap().max(max_x);
        let mut height = height.unwrap().max(max_y);
        if !width.is_finite() {
            width = 0.0;
        }
        if !height.is_finite() {
            height = 0.0;
        }
        let pbg = parse_color(pel.attribute("BackColor"), Some(page_bg)).unwrap_or(page_bg);
        pages.push(Page { number: seq + 1, width, height, bricks, background: pbg });
    }
    Ok(Report { path: path.to_path_buf(), pages, title: report_title, background: page_bg })
}

// ---------------------------------------------------------------------------
// PageInfoText
// ---------------------------------------------------------------------------

fn username() -> String {
    env::var("USERNAME").or_else(|_| env::var("USER")).unwrap_or_default()
}

pub fn page_info_value(info: &str, page_no: usize, total: usize, now: &Now, report: &Report) -> Vec<Value> {
    let key = info.trim().to_lowercase();
    match key.as_str() {
        "numberoftotal" | "numberoftotalpages" => vec![Value::Int(page_no as i64), Value::Int(total as i64)],
        "pagenumber" | "page" | "pageindex" => vec![Value::Int(page_no as i64)],
        "totalpagecount" | "totalpages" | "pagecount" => vec![Value::Int(total as i64)],
        "datetime" | "now" | "printdate" | "printdatetime" | "currentdatetime" => {
            vec![Value::DateTime(now.naive, 0)]
        }
        "username" | "user" | "currentuser" => vec![Value::Str(username())],
        "reporttitle" | "title" => vec![Value::Str(report.title.clone())],
        "reportfilename" | "filename" => vec![Value::Str(
            report.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        )],
        _ => vec![Value::Str(String::new())],
    }
}

pub fn render_page_info(brick: &Brick, page_no: usize, total: usize, now: &Now, report: &Report) -> String {
    let fmt = brick.attrs.get("Format").map(|s| s.as_str()).unwrap_or("");
    let info = brick.attrs.get("PageInfo").map(|s| s.as_str()).unwrap_or("");
    let args = page_info_value(info, page_no, total, now, report);
    format_net_composite(fmt, &args)
}

// ---------------------------------------------------------------------------
// Плоское представление страницы
// ---------------------------------------------------------------------------

fn is_known_container(kind: &str) -> bool {
    matches!(
        kind,
        "Table" | "Row" | "CompositeBrick" | "Panel" | "SubBand" | "Band" | "Container" | "CrossBand" | "VerticalBand" | "ReportSection"
    )
}

fn is_leaf_text_kind(kind: &str) -> bool {
    matches!(kind, "Label" | "PageInfoText" | "CheckBox" | "CheckBoxBrick" | "RichText" | "CharacterComb")
}

/// Обходит дерево Brick и возвращает плоский список Visual в порядке отрисовки.
pub fn flatten_page(page: &Page, report: &Report, now: &Now) -> Vec<Visual> {
    let total = report.pages.len();
    let mut out: Vec<Visual> = Vec::new();

    fn walk(
        b: &Brick,
        ox: f64,
        oy: f64,
        parent_style: &Style,
        page: &Page,
        report: &Report,
        total: usize,
        now: &Now,
        out: &mut Vec<Visual>,
    ) {
        let ax = ox + b.x;
        let ay = oy + b.y;
        let st = &b.style;
        let is_container = is_known_container(&b.kind) || !b.children.is_empty();
        let text: Option<String> = if b.kind == "PageInfoText" {
            Some(render_page_info(b, page.number, total, now, report))
        } else if is_leaf_text_kind(&b.kind) || (!is_container && b.attrs.contains_key("Text")) {
            Some(b.text.clone().unwrap_or_else(|| label_text_from_attrs(&b.attrs)))
        } else {
            None
        };
        if is_container {
            if style_has_visual(st) {
                out.push(Visual {
                    kind: "rect".to_string(),
                    brick_type: b.kind.clone(),
                    x: ax,
                    y: ay,
                    w: b.w,
                    h: b.h,
                    style: st.clone(),
                    text: None,
                    leaf: false,
                });
            }
            for c in &b.children {
                walk(c, ax, ay, st, page, report, total, now, out);
            }
        } else {
            let has_text = text.is_some();
            if has_text || style_has_visual(st) {
                out.push(Visual {
                    kind: if has_text { "text".to_string() } else { "rect".to_string() },
                    brick_type: b.kind.clone(),
                    x: ax,
                    y: ay,
                    w: b.w,
                    h: b.h,
                    style: st.clone(),
                    text,
                    leaf: true,
                });
            }
        }
        let _ = parent_style;
    }

    let default_style = Style::default();
    for b in &page.bricks {
        walk(b, 0.0, 0.0, &default_style, page, report, total, now, &mut out);
    }
    out
}

/// Только листовые визуальные элементы (для XLSX/DOCX/CSV).
pub fn iter_leaf_visuals(page: &Page, report: &Report, now: &Now) -> Vec<Visual> {
    flatten_page(page, report, now).into_iter().filter(|v| v.leaf).collect()
}

// ---------------------------------------------------------------------------
// Шрифты TrueType (для PDF) и текстовые метрики
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct TTFontError(pub String);

impl std::fmt::Display for TTFontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for TTFontError {}

type TResult<T> = std::result::Result<T, TTFontError>;

fn be_u16(d: &[u8], off: usize) -> Option<u16> {
    if off + 2 > d.len() {
        return None;
    }
    Some(u16::from_be_bytes([d[off], d[off + 1]]))
}
fn be_i16(d: &[u8], off: usize) -> Option<i16> {
    if off + 2 > d.len() {
        return None;
    }
    Some(i16::from_be_bytes([d[off], d[off + 1]]))
}
fn be_u32(d: &[u8], off: usize) -> Option<u32> {
    if off + 4 > d.len() {
        return None;
    }
    Some(u32::from_be_bytes([d[off], d[off + 1], d[off + 2], d[off + 3]]))
}
fn be_i32(d: &[u8], off: usize) -> Option<i32> {
    if off + 4 > d.len() {
        return None;
    }
    Some(i32::from_be_bytes([d[off], d[off + 1], d[off + 2], d[off + 3]]))
}

struct Fmt4 {
    end: Vec<u16>,
    start: Vec<u16>,
    delta: Vec<i16>,
    range: Vec<u16>,
    range_base: usize,
}

/// Минимальный парсер TrueType: cmap, hmtx, метрики, name.
pub struct TTFont {
    pub path: String,
    pub data: Vec<u8>,
    tables: HashMap<[u8; 4], (usize, usize)>,
    pub units_per_em: u16,
    pub xmin: i16,
    pub ymin: i16,
    pub xmax: i16,
    pub ymax: i16,
    pub index_to_loc: i16,
    pub num_glyphs: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub num_hmetrics: u16,
    hmtx_off: usize,
    pub weight: u16,
    pub fs_type: u16,
    pub cap_height: i16,
    pub italic_angle: f64,
    fmt4: Option<Fmt4>,
    fmt12: Option<Vec<(u32, u32, u32)>>,
    fmt12_starts: Vec<u32>,
}

impl TTFont {
    pub fn open(path: &Path) -> TResult<TTFont> {
        let data = fs::read(path).map_err(|e| TTFontError(format!("Не удалось прочитать шрифт {}: {}", path.display(), e)))?;
        let path_s = path.to_string_lossy().to_string();
        if data.len() < 12 {
            return Err(TTFontError("Слишком маленький файл шрифта".to_string()));
        }
        let num_tables = be_u16(&data, 4).unwrap_or(0) as usize;
        let mut tables: HashMap<[u8; 4], (usize, usize)> = HashMap::new();
        for i in 0..num_tables {
            let base = 12 + 16 * i;
            if base + 16 > data.len() {
                break;
            }
            let tag = [data[base], data[base + 1], data[base + 2], data[base + 3]];
            let off = be_u32(&data, base + 8).unwrap_or(0) as usize;
            let len = be_u32(&data, base + 12).unwrap_or(0) as usize;
            tables.insert(tag, (off, len));
        }
        for req in [b"head", b"hhea", b"maxp", b"hmtx", b"cmap"] {
            if !tables.contains_key(req) {
                return Err(TTFontError(format!(
                    "В шрифте {} нет таблицы {}",
                    path_s,
                    String::from_utf8_lossy(req)
                )));
            }
        }
        let tbl = |name: &[u8; 4]| -> usize { tables.get(name).map(|x| x.0).unwrap_or(0) };
        let head = tbl(b"head");
        let units_per_em = be_u16(&data, head + 18).filter(|&v| v != 0).unwrap_or(1000);
        let xmin = be_i16(&data, head + 36).unwrap_or(0);
        let ymin = be_i16(&data, head + 38).unwrap_or(0);
        let xmax = be_i16(&data, head + 40).unwrap_or(0);
        let ymax = be_i16(&data, head + 42).unwrap_or(0);
        let index_to_loc = be_i16(&data, head + 50).unwrap_or(0);
        let maxp = tbl(b"maxp");
        let num_glyphs = be_u16(&data, maxp + 4).unwrap_or(0);
        let hhea = tbl(b"hhea");
        let ascender = be_i16(&data, hhea + 4).unwrap_or(0);
        let descender = be_i16(&data, hhea + 6).unwrap_or(0);
        let line_gap = be_i16(&data, hhea + 8).unwrap_or(0);
        let num_hmetrics = be_u16(&data, hhea + 34).unwrap_or(0);
        let hmtx_off = tbl(b"hmtx");
        let mut weight = 400u16;
        let mut fs_type = 0u16;
        let mut cap_height = (ascender as i32 * 7 / 10) as i16;
        if let Some(&(off, ln)) = tables.get(b"OS/2") {
            weight = be_u16(&data, off + 4).unwrap_or(400);
            fs_type = be_u16(&data, off + 8).unwrap_or(0);
            let ver = be_u16(&data, off).unwrap_or(0);
            if ver >= 2 && ln >= 90 {
                if let Some(v) = be_i16(&data, off + 88) {
                    if v != 0 {
                        cap_height = v;
                    }
                }
            }
        }
        let mut italic_angle = 0.0f64;
        if let Some(&(off, _)) = tables.get(b"post") {
            if let Some(raw) = be_i32(&data, off + 4) {
                italic_angle = raw as f64 / 65536.0;
            }
        }
        let mut font = TTFont {
            path: path_s,
            data,
            tables,
            units_per_em,
            xmin,
            ymin,
            xmax,
            ymax,
            index_to_loc,
            num_glyphs,
            ascender,
            descender,
            line_gap,
            num_hmetrics,
            hmtx_off,
            weight,
            fs_type,
            cap_height,
            italic_angle,
            fmt4: None,
            fmt12: None,
            fmt12_starts: Vec::new(),
        };
        font.parse_cmap();
        Ok(font)
    }

    fn parse_cmap(&mut self) {
        let base = match self.tables.get(b"cmap") {
            Some(&(off, _)) => off,
            None => return,
        };
        let n = be_u16(&self.data, base + 2).unwrap_or(0) as usize;
        let mut candidates: Vec<(i32, u16, usize)> = Vec::new();
        for i in 0..n {
            let rec = base + 4 + 8 * i;
            let (plat, enc) = match (be_u16(&self.data, rec), be_u16(&self.data, rec + 2)) {
                (Some(a), Some(b)) => (a, b),
                _ => continue,
            };
            let off = be_u32(&self.data, rec + 4).unwrap_or(0) as usize;
            let sub = base.wrapping_add(off);
            let fmt = match be_u16(&self.data, sub) {
                Some(v) => v,
                None => continue,
            };
            if fmt != 4 && fmt != 12 {
                continue;
            }
            let score: i32 = if plat == 3 && enc == 10 {
                50
            } else if plat == 0 && (enc == 4 || enc == 6) {
                40
            } else if plat == 3 && enc == 1 {
                30
            } else if plat == 0 {
                20
            } else if plat == 3 && enc == 0 {
                5
            } else {
                0
            };
            candidates.push((score, fmt, sub));
        }
        if candidates.is_empty() {
            return;
        }
        candidates.sort_by(|a, b| b.cmp(a));
        for (_score, fmt, sub) in candidates {
            if fmt == 12 && self.fmt12.is_none() {
                self.load_fmt12(sub);
            } else if fmt == 4 && self.fmt4.is_none() {
                self.load_fmt4(sub);
            }
        }
    }

    fn load_fmt4(&mut self, sub: usize) {
        let d = &self.data;
        let seg_count = match be_u16(d, sub + 6) {
            Some(v) => (v / 2) as usize,
            None => return,
        };
        let end_base = sub + 14;
        let start_base = end_base + 2 * seg_count + 2;
        let delta_base = start_base + 2 * seg_count;
        let range_base = delta_base + 2 * seg_count;
        if range_base + 2 * seg_count > d.len() {
            return;
        }
        let mut end = Vec::with_capacity(seg_count);
        let mut start = Vec::with_capacity(seg_count);
        let mut delta = Vec::with_capacity(seg_count);
        let mut range = Vec::with_capacity(seg_count);
        for i in 0..seg_count {
            end.push(be_u16(d, end_base + 2 * i).unwrap_or(0));
            start.push(be_u16(d, start_base + 2 * i).unwrap_or(0));
            delta.push(be_i16(d, delta_base + 2 * i).unwrap_or(0));
            range.push(be_u16(d, range_base + 2 * i).unwrap_or(0));
        }
        self.fmt4 = Some(Fmt4 { end, start, delta, range, range_base });
    }

    fn load_fmt12(&mut self, sub: usize) {
        let d = &self.data;
        let ngroups = be_u32(d, sub + 12).unwrap_or(0) as usize;
        let mut groups = Vec::new();
        for i in 0..ngroups {
            let base = sub + 16 + 12 * i;
            match (be_u32(d, base), be_u32(d, base + 4), be_u32(d, base + 8)) {
                (Some(s), Some(e), Some(g)) => groups.push((s, e, g)),
                _ => break,
            }
        }
        groups.sort_by_key(|g| g.0);
        self.fmt12_starts = groups.iter().map(|g| g.0).collect();
        self.fmt12 = Some(groups);
    }

    pub fn gid(&self, ch: char) -> u16 {
        let cp = ch as u32;
        let mut result: u32 = 0;
        if let Some(groups) = &self.fmt12 {
            let i = self.fmt12_starts.partition_point(|&s| s <= cp);
            if i > 0 {
                let (s, e, g) = groups[i - 1];
                if s <= cp && cp <= e {
                    result = g.wrapping_add(cp - s);
                }
            }
        }
        if result == 0 {
            if let Some(f) = &self.fmt4 {
                let i = f.end.partition_point(|&e| (e as u32) < cp);
                if i < f.end.len() && (f.start[i] as u32) <= cp {
                    if f.range[i] == 0 {
                        result = ((cp as i64 + f.delta[i] as i64) & 0xFFFF) as u32;
                    } else {
                        let off = f.range_base as i64
                            + 2 * i as i64
                            + f.range[i] as i64
                            + 2 * (cp as i64 - f.start[i] as i64);
                        if off >= 0 && (off as usize) + 2 <= self.data.len() {
                            let mut v = u16::from_be_bytes([self.data[off as usize], self.data[off as usize + 1]]) as u32;
                            if v != 0 {
                                v = ((v as i64 + f.delta[i] as i64) & 0xFFFF) as u32;
                            }
                            result = v;
                        }
                    }
                }
            }
        }
        if result >= self.num_glyphs as u32 {
            result = 0;
        }
        result as u16
    }

    pub fn advance_units(&self, gid: u16) -> u16 {
        let g = gid as usize;
        let idx = if g < self.num_hmetrics as usize {
            g
        } else {
            (self.num_hmetrics as usize).saturating_sub(1)
        };
        be_u16(&self.data, self.hmtx_off + 4 * idx).unwrap_or(self.units_per_em / 2)
    }

    pub fn read_name_table(&self) -> HashMap<u16, String> {
        let mut res: HashMap<u16, String> = HashMap::new();
        let base = match self.tables.get(b"name") {
            Some(&(off, _)) => off,
            None => return res,
        };
        let count = match be_u16(&self.data, base + 2) {
            Some(v) => v as usize,
            None => return res,
        };
        let str_off = be_u16(&self.data, base + 4).unwrap_or(0) as usize;
        for i in 0..count {
            let rec = base + 6 + 12 * i;
            if rec + 12 > self.data.len() {
                break;
            }
            let plat = be_u16(&self.data, rec).unwrap_or(0);
            let enc = be_u16(&self.data, rec + 2).unwrap_or(0);
            let lang = be_u16(&self.data, rec + 4).unwrap_or(0);
            let name_id = be_u16(&self.data, rec + 6).unwrap_or(0);
            let length = be_u16(&self.data, rec + 8).unwrap_or(0) as usize;
            let off = be_u16(&self.data, rec + 10).unwrap_or(0) as usize;
            if !matches!(name_id, 1 | 2 | 4 | 6 | 16 | 17) {
                continue;
            }
            let start = base + str_off + off;
            let end = start.saturating_add(length).min(self.data.len());
            if start >= self.data.len() {
                continue;
            }
            let raw = &self.data[start..end];
            let s = if plat == 0 || plat == 3 {
                let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                char::decode_utf16(units).filter_map(|r| r.ok()).collect::<String>()
            } else if plat == 1 && enc == 0 {
                raw.iter().map(|&b| b as char).collect::<String>()
            } else {
                raw.iter().map(|&b| b as char).collect::<String>()
            };
            if s.is_empty() {
                continue;
            }
            let replace = match res.get(&name_id) {
                None => true,
                Some(_) => lang == 0x0409 && plat == 3,
            };
            if replace {
                res.insert(name_id, s);
            }
        }
        res
    }
}

// ---------------------------------------------------------------------------
// FontManager
// ---------------------------------------------------------------------------

fn known_font_file(family: &str, bold: bool, italic: bool) -> Option<&'static str> {
    Some(match (family, bold, italic) {
        ("times new roman", false, false) => "times.ttf",
        ("times new roman", true, false) => "timesbd.ttf",
        ("times new roman", false, true) => "timesi.ttf",
        ("times new roman", true, true) => "timesbi.ttf",
        ("tahoma", false, false) => "tahoma.ttf",
        ("tahoma", true, false) => "tahomabd.ttf",
        ("tahoma", false, true) => "tahoma.ttf",
        ("tahoma", true, true) => "tahomabd.ttf",
        ("microsoft sans serif", false, false)
        | ("microsoft sans serif", true, false)
        | ("microsoft sans serif", false, true)
        | ("microsoft sans serif", true, true) => "micross.ttf",
        ("arial", false, false) => "arial.ttf",
        ("arial", true, false) => "arialbd.ttf",
        ("arial", false, true) => "ariali.ttf",
        ("arial", true, true) => "arialbi.ttf",
        ("calibri", false, false) => "calibri.ttf",
        ("calibri", true, false) => "calibrib.ttf",
        ("calibri", false, true) => "calibrii.ttf",
        ("calibri", true, true) => "calibriz.ttf",
        ("segoe ui", false, false) => "segoeui.ttf",
        ("segoe ui", true, false) => "segoeuib.ttf",
        ("segoe ui", false, true) => "segoeuii.ttf",
        ("segoe ui", true, true) => "segoeuiz.ttf",
        ("courier new", false, false) => "cour.ttf",
        ("courier new", true, false) => "courbd.ttf",
        ("courier new", false, true) => "couri.ttf",
        ("courier new", true, true) => "courbi.ttf",
        ("verdana", false, false) => "verdana.ttf",
        ("verdana", true, false) => "verdanab.ttf",
        ("verdana", false, true) => "verdanai.ttf",
        ("verdana", true, true) => "verdanaz.ttf",
        ("consolas", false, false) => "consola.ttf",
        ("consolas", true, false) => "consolab.ttf",
        ("consolas", false, true) => "consolai.ttf",
        ("consolas", true, true) => "consolaz.ttf",
        ("georgia", false, false) => "georgia.ttf",
        ("georgia", true, false) => "georgiab.ttf",
        ("georgia", false, true) => "georgiai.ttf",
        ("georgia", true, true) => "georgiaz.ttf",
        ("trebuchet ms", false, false) => "trebuc.ttf",
        ("trebuchet ms", true, false) => "trebucbd.ttf",
        ("trebuchet ms", false, true) => "trebucit.ttf",
        ("trebuchet ms", true, true) => "trebucbi.ttf",
        ("cambria", false, false) => "cambria.ttc",
        ("cambria", true, false) => "cambriab.ttf",
        ("cambria", false, true) => "cambriai.ttf",
        ("cambria", true, true) => "cambriaz.ttf",
        ("calibri light", false, false) => "calibril.ttf",
        ("calibri light", true, false) => "calibril.ttf",
        ("calibri light", false, true) => "calibrili.ttf",
        ("calibri light", true, true) => "calibrili.ttf",
        _ => return None,
    })
}

/// Запасные имена файлов для Linux (если Windows-шрифтов нет).
fn linux_fallbacks(family: &str, bold: bool, italic: bool) -> Vec<&'static str> {
    match (family, bold, italic) {
        ("times new roman", false, false) => vec!["LiberationSerif-Regular.ttf", "DejaVuSerif.ttf"],
        ("times new roman", true, false) => vec!["LiberationSerif-Bold.ttf", "DejaVuSerif-Bold.ttf"],
        ("times new roman", false, true) => vec!["LiberationSerif-Italic.ttf", "DejaVuSerif-Italic.ttf"],
        ("times new roman", true, true) => vec!["LiberationSerif-BoldItalic.ttf", "DejaVuSerif-BoldItalic.ttf"],
        ("arial", false, false) => vec!["LiberationSans-Regular.ttf", "DejaVuSans.ttf"],
        ("arial", true, false) => vec!["LiberationSans-Bold.ttf", "DejaVuSans-Bold.ttf"],
        ("arial", false, true) => vec!["LiberationSans-Italic.ttf", "DejaVuSans-Oblique.ttf"],
        ("arial", true, true) => vec!["LiberationSans-BoldItalic.ttf", "DejaVuSans-BoldOblique.ttf"],
        ("courier new", false, false) => vec!["LiberationMono-Regular.ttf", "DejaVuSansMono.ttf"],
        ("courier new", true, false) => vec!["LiberationMono-Bold.ttf", "DejaVuSansMono-Bold.ttf"],
        ("courier new", false, true) => vec!["LiberationMono-Italic.ttf", "DejaVuSansMono-Oblique.ttf"],
        ("courier new", true, true) => vec!["LiberationMono-BoldItalic.ttf", "DejaVuSansMono-BoldOblique.ttf"],
        ("microsoft sans serif", false, false) => vec!["LiberationSans-Regular.ttf", "DejaVuSans.ttf"],
        ("microsoft sans serif", true, false) => vec!["LiberationSans-Bold.ttf", "DejaVuSans-Bold.ttf"],
        ("microsoft sans serif", false, true) => vec!["LiberationSans-Italic.ttf", "DejaVuSans-Oblique.ttf"],
        ("microsoft sans serif", true, true) => vec!["LiberationSans-BoldItalic.ttf", "DejaVuSans-BoldOblique.ttf"],
        _ => Vec::new(),
    }
}

fn default_linux_fallbacks(bold: bool, italic: bool) -> Vec<&'static str> {
    match (bold, italic) {
        (false, false) => vec!["LiberationSans-Regular.ttf", "DejaVuSans.ttf", "FreeSans.ttf"],
        (true, false) => vec!["LiberationSans-Bold.ttf", "DejaVuSans-Bold.ttf", "FreeSansBold.ttf"],
        (false, true) => vec!["LiberationSans-Italic.ttf", "DejaVuSans-Oblique.ttf"],
        (true, true) => vec!["LiberationSans-BoldItalic.ttf", "DejaVuSans-BoldOblique.ttf"],
    }
}

#[derive(Clone, Debug)]
pub struct FontFace {
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub path: String,
    pub synth_bold: bool,
    pub synth_italic: bool,
}

impl FontFace {
    pub fn key(&self) -> (String, bool, bool) {
        (self.family.to_lowercase(), self.bold, self.italic)
    }
}

fn scan_fonts(dir: &Path, files: &mut HashMap<String, PathBuf>) {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            scan_fonts(&p, files);
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            let low = name.to_lowercase();
            if low.ends_with(".ttf") {
                files.entry(low).or_insert(p);
            }
        }
    }
}

pub struct FontManager {
    files: HashMap<String, PathBuf>,
    ttf_cache: HashMap<String, Rc<TTFont>>,
    face_cache: HashMap<(String, bool, bool), FontFace>,
    name_index: Option<HashMap<String, HashMap<String, String>>>,
    fallback: Option<String>,
}

impl FontManager {
    pub fn new() -> FontManager {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(env_fonts) = env::var("PRNX_FONTS") {
            let sep = if cfg!(windows) { ';' } else { ':' };
            for p in env_fonts.split(sep) {
                if !p.is_empty() {
                    dirs.push(PathBuf::from(p));
                }
            }
        }
        if cfg!(windows) {
            let windir = env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
            dirs.push(PathBuf::from(windir).join("Fonts"));
            if let Ok(local) = env::var("LOCALAPPDATA") {
                dirs.push(PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts"));
            }
        } else if cfg!(target_os = "macos") {
            dirs.push(PathBuf::from("/System/Library/Fonts"));
            dirs.push(PathBuf::from("/Library/Fonts"));
            if let Ok(home) = env::var("HOME") {
                dirs.push(PathBuf::from(home).join("Library").join("Fonts"));
            }
        } else {
            dirs.push(PathBuf::from("/usr/share/fonts"));
            dirs.push(PathBuf::from("/usr/local/share/fonts"));
            if let Ok(home) = env::var("HOME") {
                dirs.push(PathBuf::from(&home).join(".fonts"));
                dirs.push(PathBuf::from(home).join(".local").join("share").join("fonts"));
            }
        }
        let mut files: HashMap<String, PathBuf> = HashMap::new();
        for d in dirs {
            if d.is_dir() {
                scan_fonts(&d, &mut files);
            }
        }
        let mut fm = FontManager {
            files,
            ttf_cache: HashMap::new(),
            face_cache: HashMap::new(),
            name_index: None,
            fallback: None,
        };
        fm.fallback = fm.find_simple("arial").or_else(|| fm.find_simple("dejavu sans"));
        fm
    }

    fn find_file(&self, name: &str) -> Option<String> {
        let key = name.to_lowercase();
        self.files.get(&key).filter(|p| p.exists()).map(|p| p.to_string_lossy().to_string())
    }

    fn find_simple(&self, family: &str) -> Option<String> {
        let fl = family.to_lowercase();
        for bold in [false, true] {
            for italic in [false, true] {
                if let Some(fname) = known_font_file(&fl, bold, italic) {
                    if let Some(p) = self.find_file(fname) {
                        return Some(p);
                    }
                }
            }
        }
        for bold in [false, true] {
            for italic in [false, true] {
                for fname in linux_fallbacks(&fl, bold, italic) {
                    if let Some(p) = self.find_file(fname) {
                        return Some(p);
                    }
                }
            }
        }
        if fl == "dejavu sans" {
            for fname in default_linux_fallbacks(false, false) {
                if let Some(p) = self.find_file(fname) {
                    return Some(p);
                }
            }
        }
        None
    }

    fn get_ttf(&mut self, path: &str) -> TResult<Rc<TTFont>> {
        if let Some(t) = self.ttf_cache.get(path) {
            return Ok(t.clone());
        }
        let t = Rc::new(TTFont::open(Path::new(path))?);
        self.ttf_cache.insert(path.to_string(), t.clone());
        Ok(t)
    }

    fn build_name_index(&mut self) -> HashMap<String, HashMap<String, String>> {
        let mut index: HashMap<String, HashMap<String, String>> = HashMap::new();
        let paths: Vec<PathBuf> = self.files.values().cloned().collect();
        for path in paths {
            let ps = path.to_string_lossy().to_string();
            let ttf = match self.get_ttf(&ps) {
                Ok(t) => t,
                Err(_) => continue,
            };
            let names = ttf.read_name_table();
            let fam = names
                .get(&16)
                .or_else(|| names.get(&1))
                .map(|s| s.trim().to_lowercase())
                .unwrap_or_default();
            if fam.is_empty() {
                continue;
            }
            let sub = names
                .get(&17)
                .or_else(|| names.get(&2))
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            let bold = sub.contains("bold");
            let italic = sub.contains("italic") || sub.contains("oblique");
            let slot = if bold && italic {
                "bolditalic"
            } else if bold {
                "bold"
            } else if italic {
                "italic"
            } else {
                "regular"
            };
            index.entry(fam).or_default().entry(slot.to_string()).or_insert(ps);
        }
        index
    }

    pub fn resolve(&mut self, family: &str, bold: bool, italic: bool) -> TResult<FontFace> {
        let fam_key = if family.trim().is_empty() { "Arial".to_string() } else { family.trim().to_string() };
        let cache_key = (fam_key.to_lowercase(), bold, italic);
        if let Some(f) = self.face_cache.get(&cache_key) {
            return Ok(f.clone());
        }
        let fl = cache_key.0.clone();
        let mut path: Option<String> = None;
        let mut synth_b = false;
        let mut synth_i = false;
        // 1) известные Windows-имена
        if let Some(fname) = known_font_file(&fl, bold, italic) {
            path = self.find_file(fname);
        }
        if path.is_none() && bold && !italic {
            if let Some(fname) = known_font_file(&fl, false, false) {
                if let Some(p) = self.find_file(fname) {
                    synth_b = true;
                    path = Some(p);
                }
            }
        }
        if path.is_none() && italic && !bold {
            if let Some(fname) = known_font_file(&fl, false, false) {
                if let Some(p) = self.find_file(fname) {
                    synth_i = true;
                    path = Some(p);
                }
            }
        }
        // 2) Linux-заменители
        if path.is_none() {
            for fname in linux_fallbacks(&fl, bold, italic) {
                if let Some(p) = self.find_file(fname) {
                    path = Some(p);
                    break;
                }
            }
            if path.is_none() {
                for fname in linux_fallbacks(&fl, false, false) {
                    if let Some(p) = self.find_file(fname) {
                        synth_b = bold;
                        synth_i = italic;
                        path = Some(p);
                        break;
                    }
                }
            }
        }
        // 3) поиск по name-таблице среди установленных шрифтов
        if path.is_none() {
            if self.name_index.is_none() {
                let idx = self.build_name_index();
                self.name_index = Some(idx);
            }
            if let Some(entry) = self.name_index.as_ref().and_then(|idx| idx.get(&fl)) {
                let mut slot = String::new();
                if bold {
                    slot.push_str("bold");
                }
                if italic {
                    slot.push_str("italic");
                }
                if slot.is_empty() {
                    slot = "regular".to_string();
                }
                let chosen = entry
                    .get(&slot)
                    .or_else(|| entry.get("regular"))
                    .or_else(|| entry.values().next());
                if let Some(chosen) = chosen {
                    path = Some(chosen.clone());
                    if !entry.contains_key(&slot) {
                        if bold && !slot.contains("bold") {
                            synth_b = true;
                        }
                        if italic && !slot.contains("italic") {
                            synth_i = true;
                        }
                    }
                }
            }
        }
        // 4) глобальный fallback
        if path.is_none() {
            if let Some(fb) = &self.fallback {
                path = Some(fb.clone());
                synth_b = bold;
                synth_i = italic;
            }
        }
        let path = match path {
            Some(p) => p,
            None => {
                return Err(TTFontError(
                    "Не найдено ни одного TrueType-шрифта. Установите шрифты (Arial/Times New Roman) или задайте каталог шрифтов переменной окружения PRNX_FONTS."
                        .to_string(),
                ))
            }
        };
        let face = FontFace { family: fam_key, bold, italic, path, synth_bold: synth_b, synth_italic: synth_i };
        self.face_cache.insert(cache_key, face.clone());
        Ok(face)
    }

    pub fn resolve_style(&mut self, st: &Style) -> TResult<FontFace> {
        self.resolve(&st.font_family, st.bold, st.italic)
    }

    pub fn ttf(&mut self, face: &FontFace) -> TResult<Rc<TTFont>> {
        self.get_ttf(&face.path)
    }

    pub fn metrics(&mut self, face: &FontFace) -> TResult<FaceMetrics> {
        let ttf = self.ttf(face)?;
        Ok(FaceMetrics::new(face.clone(), ttf))
    }
}

#[derive(Clone)]
pub struct FaceMetrics {
    pub face: FontFace,
    pub ttf: Rc<TTFont>,
    pub upem: f64,
    pub asc: f64,
    pub desc: f64,
    pub gap: f64,
}

impl FaceMetrics {
    pub fn new(face: FontFace, ttf: Rc<TTFont>) -> Self {
        let upem = if ttf.units_per_em == 0 { 1000.0 } else { ttf.units_per_em as f64 };
        let asc = ttf.ascender as f64 / upem;
        let desc = ttf.descender as f64 / upem;
        let gap = ttf.line_gap as f64 / upem;
        FaceMetrics { face, ttf, upem, asc, desc, gap }
    }

    pub fn char_width(&self, ch: char, size_pt: f64) -> f64 {
        self.ttf.advance_units(self.ttf.gid(ch)) as f64 / self.upem * size_pt
    }

    pub fn text_width(&self, text: &str, size_pt: f64) -> f64 {
        let mut total: u64 = 0;
        for ch in text.chars() {
            total += self.ttf.advance_units(self.ttf.gid(ch)) as u64;
        }
        total as f64 / self.upem * size_pt
    }

    pub fn line_height(&self, size_pt: f64) -> f64 {
        let lh = (self.asc - self.desc + self.gap) * size_pt;
        lh.max(size_pt * 1.08)
    }
}

/// Переносит текст по словам (аналог DevExpress WordWrap) с учётом метрик шрифта.
pub fn wrap_text(text: &str, metrics: &FaceMetrics, size_pt: f64, max_width_pt: f64, wrap_enabled: bool) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if max_width_pt <= 0.0 {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    for para in normalized.split('\n') {
        if !wrap_enabled || para.is_empty() || metrics.text_width(para, size_pt) <= max_width_pt + 0.01 {
            lines.push(para.to_string());
            continue;
        }
        let words: Vec<&str> = para.split(' ').collect();
        let mut cur = String::new();
        for word in words {
            let candidate = if cur.is_empty() { word.to_string() } else { format!("{} {}", cur, word) };
            if metrics.text_width(&candidate, size_pt) <= max_width_pt + 0.01 {
                cur = candidate;
                continue;
            }
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            if !word.is_empty() && metrics.text_width(word, size_pt) > max_width_pt + 0.01 {
                let mut part = String::new();
                for ch in word.chars() {
                    if !part.is_empty() {
                        let test = format!("{}{}", part, ch);
                        if metrics.text_width(&test, size_pt) > max_width_pt + 0.01 {
                            lines.push(std::mem::take(&mut part));
                            part.push(ch);
                            continue;
                        }
                    }
                    part.push(ch);
                }
                cur = part;
            } else {
                cur = word.to_string();
            }
        }
        if !cur.is_empty() || lines.is_empty() {
            lines.push(cur);
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// Вспомогательные функции для экспортёров
// ---------------------------------------------------------------------------

pub fn safe_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "document".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Убирает символы, недопустимые в XML 1.0.
pub fn xml_clean(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            let cp = c as u32;
            !(cp <= 0x08 || cp == 0x0B || cp == 0x0C || (0x0E..=0x1F).contains(&cp))
        })
        .collect()
}
