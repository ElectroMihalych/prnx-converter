//! Экспорт PRNX в XLSX, DOCX, CSV и TXT.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

use chrono::{Datelike, Timelike};
use flate2::write::DeflateEncoder;
use flate2::Compression;
use regex::Regex;

use crate::prnx_core::{
    color_hex, flatten_page, iter_leaf_visuals, render_page_info, style_has_visual, xml_clean, Brick,
    Color, HAlign, Now, Page, Report, Style, VAlign, Visual, PT_PER_UNIT, SIDE_BOTTOM, SIDE_LEFT,
    SIDE_RIGHT, SIDE_TOP, UNITS_PER_INCH,
};

// ===========================================================================
//  ZIP-контейнер (минимальный writer, deflate + CRC32)
// ===========================================================================

struct ZipEntry {
    name: String,
    crc: u32,
    csize: u32,
    usize_: u32,
    offset: u32,
    method: u16,
    time: u16,
    date: u16,
}

struct ZipWriter {
    buf: Vec<u8>,
    entries: Vec<ZipEntry>,
    time: u16,
    date: u16,
}

fn put_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

impl ZipWriter {
    fn new(now: &Now) -> Self {
        let dt = &now.naive;
        let year = dt.year().clamp(1980, 2107) as u16;
        let date = ((year - 1980) << 9) | ((dt.month() as u16) << 5) | (dt.day() as u16);
        let time = ((dt.hour() as u16) << 11) | ((dt.minute() as u16) << 5) | ((dt.second() as u16) / 2);
        ZipWriter { buf: Vec::new(), entries: Vec::new(), time, date }
    }

    fn add(&mut self, name: &str, data: &[u8]) {
        let crc = crc32fast::hash(data);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).expect("deflate into Vec cannot fail");
        let comp = enc.finish().expect("deflate into Vec cannot fail");
        let offset = self.buf.len() as u32;
        let name_bytes = name.as_bytes();
        let csize = comp.len() as u32;
        let usize_ = data.len() as u32;
        let mut hdr: Vec<u8> = Vec::with_capacity(30 + name_bytes.len());
        put_u32(&mut hdr, 0x0403_4b50);
        put_u16(&mut hdr, 20); // version needed
        put_u16(&mut hdr, 0); // flags
        put_u16(&mut hdr, 8); // deflate
        put_u16(&mut hdr, self.time);
        put_u16(&mut hdr, self.date);
        put_u32(&mut hdr, crc);
        put_u32(&mut hdr, csize);
        put_u32(&mut hdr, usize_);
        put_u16(&mut hdr, name_bytes.len() as u16);
        put_u16(&mut hdr, 0); // extra len
        hdr.extend_from_slice(name_bytes);
        self.buf.extend_from_slice(&hdr);
        self.buf.extend_from_slice(&comp);
        self.entries.push(ZipEntry {
            name: name.to_string(),
            crc,
            csize,
            usize_,
            offset,
            method: 8,
            time: self.time,
            date: self.date,
        });
    }

    fn finish(mut self, path: &Path) -> Result<(), String> {
        let cd_start = self.buf.len() as u32;
        for e in &self.entries {
            let name_bytes = e.name.as_bytes();
            let mut hdr: Vec<u8> = Vec::with_capacity(46 + name_bytes.len());
            put_u32(&mut hdr, 0x0201_4b50);
            put_u16(&mut hdr, 20); // version made by
            put_u16(&mut hdr, 20); // version needed
            put_u16(&mut hdr, 0); // flags
            put_u16(&mut hdr, e.method);
            put_u16(&mut hdr, e.time);
            put_u16(&mut hdr, e.date);
            put_u32(&mut hdr, e.crc);
            put_u32(&mut hdr, e.csize);
            put_u32(&mut hdr, e.usize_);
            put_u16(&mut hdr, name_bytes.len() as u16);
            put_u16(&mut hdr, 0); // extra
            put_u16(&mut hdr, 0); // comment
            put_u16(&mut hdr, 0); // disk number
            put_u16(&mut hdr, 0); // internal attrs
            put_u32(&mut hdr, 0); // external attrs
            put_u32(&mut hdr, e.offset);
            hdr.extend_from_slice(name_bytes);
            self.buf.extend_from_slice(&hdr);
        }
        let cd_size = self.buf.len() as u32 - cd_start;
        let count = self.entries.len() as u16;
        put_u32(&mut self.buf, 0x0605_4b50);
        put_u16(&mut self.buf, 0);
        put_u16(&mut self.buf, 0);
        put_u16(&mut self.buf, count);
        put_u16(&mut self.buf, count);
        put_u32(&mut self.buf, cd_size);
        put_u32(&mut self.buf, cd_start);
        put_u16(&mut self.buf, 0);
        fs::write(path, &self.buf)
            .map_err(|e| format!("Не удалось записать файл {}: {}", path.display(), e))
    }
}

// ===========================================================================
//  XLSX
// ===========================================================================

const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const NS_MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const NS_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_PKG_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

fn xml_escape(s: &str) -> String {
    xml_clean(s)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn col_letter(n: usize) -> String {
    let mut s = String::new();
    let mut n = n as i64 + 1;
    while n > 0 {
        let r = (n - 1) % 26;
        s.insert(0, (b'A' + r as u8) as char);
        n = (n - 1) / 26;
    }
    s
}

fn argb(c: Color) -> String {
    format!("FF{}", color_hex(c))
}

fn py_round(x: f64) -> f64 {
    // Банковское округление, как в Python round().
    let f = x.floor();
    let diff = x - f;
    if (diff - 0.5).abs() < 1e-12 {
        if (f as i64) % 2 == 0 {
            f
        } else {
            f + 1.0
        }
    } else {
        x.round()
    }
}

fn round_to(x: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    py_round(x * f) / f
}

struct XlsxStyles {
    fonts: Vec<String>,
    fills: Vec<String>,
    borders: Vec<String>,
    xfs: Vec<String>,
    font_map: HashMap<String, usize>,
    fill_map: HashMap<String, usize>,
    border_map: HashMap<String, usize>,
    xf_map: HashMap<String, usize>,
}

impl XlsxStyles {
    fn new() -> Self {
        let mut xf_map = HashMap::new();
        xf_map.insert("default".to_string(), 0usize);
        XlsxStyles {
            fonts: vec![
                "<font><sz val=\"10\"/><color rgb=\"FF000000\"/><name val=\"Arial\"/><family val=\"0\"/></font>".to_string(),
            ],
            fills: vec![
                "<fill><patternFill patternType=\"none\"/></fill>".to_string(),
                "<fill><patternFill patternType=\"gray125\"/></fill>".to_string(),
            ],
            borders: vec!["<border><left/><right/><top/><bottom/><diagonal/></border>".to_string()],
            xfs: vec!["<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>".to_string()],
            font_map: HashMap::new(),
            fill_map: HashMap::new(),
            border_map: HashMap::new(),
            xf_map,
        }
    }

    fn font_id(&mut self, st: &Style) -> usize {
        let key = format!(
            "{}\u{1}{:.2}\u{1}{}{}{}{}\u{1}{}",
            st.font_family,
            st.font_size,
            st.bold as u8,
            st.italic as u8,
            st.underline as u8,
            st.strike as u8,
            argb(st.fore)
        );
        if let Some(&id) = self.font_map.get(&key) {
            return id;
        }
        let mut bits: Vec<String> = Vec::new();
        if st.bold {
            bits.push("<b/>".to_string());
        }
        if st.italic {
            bits.push("<i/>".to_string());
        }
        if st.strike {
            bits.push("<strike/>".to_string());
        }
        if st.underline {
            bits.push("<u/>".to_string());
        }
        bits.push(format!("<sz val=\"{}\"/>", st.font_size));
        bits.push(format!("<color rgb=\"{}\"/>", argb(st.fore)));
        bits.push(format!("<name val=\"{}\"/>", xml_escape(&st.font_family)));
        bits.push("<family val=\"0\"/>".to_string());
        let idx = self.fonts.len();
        self.fonts.push(format!("<font>{}</font>", bits.join("")));
        self.font_map.insert(key, idx);
        idx
    }

    fn fill_id(&mut self, st: &Style) -> usize {
        let back = match st.back {
            Some(b) if b.a != 0 => b,
            _ => return 0,
        };
        let key = argb(back);
        if let Some(&id) = self.fill_map.get(&key) {
            return id;
        }
        let idx = self.fills.len();
        self.fills.push(format!(
            "<fill><patternFill patternType=\"solid\"><fgColor rgb=\"{}\"/><bgColor indexed=\"64\"/></patternFill></fill>",
            key
        ));
        self.fill_map.insert(key, idx);
        idx
    }

    fn border_id(&mut self, st: &Style) -> usize {
        if st.sides == 0 || st.border_width_pt <= 0.0 || st.border_color.a == 0 {
            return 0;
        }
        let dash = if st.border_dash.trim().is_empty() {
            "solid".to_string()
        } else {
            st.border_dash.trim().to_lowercase()
        };
        let bstyle = if dash.contains("double") {
            "double"
        } else if dash.contains("dashdot") {
            "dashDot"
        } else if dash.contains("dash") {
            "dashed"
        } else if dash.contains("dot") {
            "dotted"
        } else if st.border_width_pt <= 1.0 {
            "thin"
        } else if st.border_width_pt <= 2.0 {
            "medium"
        } else {
            "thick"
        };
        let color = argb(st.border_color);
        let key = format!("{}|{}|{}", st.sides, bstyle, color);
        if let Some(&id) = self.border_map.get(&key) {
            return id;
        }
        let mut parts: Vec<String> = vec!["<border>".to_string()];
        let sides: [(u8, &str); 4] = [
            (SIDE_LEFT, "left"),
            (SIDE_RIGHT, "right"),
            (SIDE_TOP, "top"),
            (SIDE_BOTTOM, "bottom"),
        ];
        for (bit, side) in sides {
            if st.sides & bit != 0 {
                parts.push(format!(
                    "<{side} style=\"{bstyle}\"><color rgb=\"{color}\"/></{side}>",
                    side = side,
                    bstyle = bstyle,
                    color = color
                ));
            } else {
                parts.push(format!("<{}/>", side));
            }
        }
        parts.push("<diagonal/></border>".to_string());
        let idx = self.borders.len();
        self.borders.push(parts.join(""));
        self.border_map.insert(key, idx);
        idx
    }

    fn xf_id(&mut self, st: &Style, allow_wrap: Option<bool>) -> usize {
        let fid = self.font_id(st);
        let fill = self.fill_id(st);
        let bid = self.border_id(st);
        let h = match st.h_align {
            HAlign::Left => "left",
            HAlign::Center => "center",
            HAlign::Right => "right",
        };
        let v = match st.v_align {
            VAlign::Top => "top",
            VAlign::Middle => "center",
            VAlign::Bottom => "bottom",
        };
        let wrap = allow_wrap.unwrap_or(st.wrap);
        let key = format!("{}|{}|{}|{}|{}|{}", fid, fill, bid, h, v, wrap as u8);
        if let Some(&id) = self.xf_map.get(&key) {
            return id;
        }
        let idx = self.xfs.len();
        let wrap_s = if wrap { "1" } else { "0" };
        self.xfs.push(format!(
            "<xf numFmtId=\"0\" fontId=\"{}\" fillId=\"{}\" borderId=\"{}\" xfId=\"0\" applyFont=\"1\" applyFill=\"1\" applyBorder=\"1\" applyAlignment=\"1\"><alignment horizontal=\"{}\" vertical=\"{}\" wrapText=\"{}\"/></xf>",
            fid, fill, bid, h, v, wrap_s
        ));
        self.xf_map.insert(key, idx);
        idx
    }

    fn to_xml(&self) -> String {
        format!(
            "{}<styleSheet xmlns=\"{}\"><fonts count=\"{}\">{}</fonts><fills count=\"{}\">{}</fills><borders count=\"{}\">{}</borders><cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs><cellXfs count=\"{}\">{}</cellXfs><cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles><dxfs count=\"0\"/></styleSheet>",
            XML_HEADER,
            NS_MAIN,
            self.fonts.len(),
            self.fonts.join(""),
            self.fills.len(),
            self.fills.join(""),
            self.borders.len(),
            self.borders.join(""),
            self.xfs.len(),
            self.xfs.join("")
        )
    }
}

#[derive(Clone, Default)]
struct XCell {
    value: Option<String>,
    style: Option<Style>,
}

fn cluster_edges(values: &[f64], tol: f64) -> Vec<f64> {
    let mut set: BTreeSet<i64> = BTreeSet::new();
    for &v in values {
        // round(v, 1): работаем в десятых долях, чтобы избежать проблем с плавающей точкой
        set.insert((v * 10.0).round() as i64);
    }
    let vals: Vec<f64> = set.into_iter().map(|k| k as f64 / 10.0).collect();
    let mut clusters: Vec<(f64, f64)> = Vec::new(); // (sum, count)
    for v in vals {
        if let Some(last) = clusters.last_mut() {
            let avg = last.0 / last.1;
            if v - avg <= tol {
                last.0 += v;
                last.1 += 1.0;
                continue;
            }
        }
        clusters.push((v, 1.0));
    }
    clusters.into_iter().map(|(s, c)| s / c).collect()
}

fn edge_idx(centers: &[f64], v: f64) -> usize {
    // аналог bisect_left
    let i = centers.partition_point(|&c| c < v);
    if i == 0 {
        0
    } else if i >= centers.len() {
        centers.len() - 1
    } else if (centers[i] - v) < (v - centers[i - 1]) {
        i
    } else {
        i - 1
    }
}

fn rects_overlap(a: (usize, usize, usize, usize), b: (usize, usize, usize, usize)) -> bool {
    !(a.2 < b.0 || b.2 < a.0 || a.3 < b.1 || b.3 < a.1)
}

fn build_xlsx_sheet(
    page: &Page,
    report: &Report,
    styles: &mut XlsxStyles,
    now: &Now,
) -> (String, Vec<f64>, Vec<f64>, bool) {
    let landscape = page.width >= page.height;
    let visuals: Vec<Visual> = iter_leaf_visuals(page, report, now)
        .into_iter()
        .filter(|v| v.text.is_some() || style_has_visual(&v.style))
        .collect();
    let mut xs: Vec<f64> = Vec::new();
    let mut ys: Vec<f64> = Vec::new();
    for v in &visuals {
        xs.push(v.x);
        xs.push(v.x + v.w);
        ys.push(v.y);
        ys.push(v.y + v.h);
    }
    if xs.len() < 2 || ys.len() < 2 {
        return (String::new(), Vec::new(), Vec::new(), landscape);
    }
    let xc = cluster_edges(&xs, 8.0);
    let yc = cluster_edges(&ys, 8.0);
    let ncols = xc.len().saturating_sub(1);
    let nrows = yc.len().saturating_sub(1);
    if ncols == 0 || nrows == 0 {
        return (String::new(), Vec::new(), Vec::new(), landscape);
    }
    let mut cells: HashMap<(usize, usize), XCell> = HashMap::new();
    let mut merges: Vec<(usize, usize, usize, usize)> = Vec::new();
    for v in &visuals {
        let mut c1 = edge_idx(&xc, v.x);
        let mut c2 = edge_idx(&xc, v.x + v.w);
        let mut r1 = edge_idx(&yc, v.y);
        let mut r2 = edge_idx(&yc, v.y + v.h);
        if c2 <= c1 {
            c2 = (c1 + 1).min(ncols);
            c1 = c1.min(ncols - 1);
        }
        if r2 <= r1 {
            r2 = (r1 + 1).min(nrows);
            r1 = r1.min(nrows - 1);
        }
        if c2 > ncols || r2 > nrows {
            continue;
        }
        let st = &v.style;
        let is_text = v.text.as_deref().map_or(false, |t| !t.is_empty());
        for r in r1..r2 {
            for c in c1..c2 {
                let cell = cells.entry((r, c)).or_default();
                if cell.style.is_none() || is_text {
                    cell.style = Some(st.clone());
                }
                if is_text && r == r1 && c == c1 && cell.value.is_none() {
                    cell.value = v.text.clone();
                }
            }
        }
        if c2 - c1 > 1 || r2 - r1 > 1 {
            let mr = (r1, c1, r2 - 1, c2 - 1);
            if !merges.iter().any(|old| rects_overlap(mr, *old)) {
                merges.push(mr);
            }
        }
    }

    // Ширины столбцов и высоты строк
    let mut col_widths: Vec<f64> = Vec::with_capacity(ncols);
    for c in 0..ncols {
        let du = xc[c + 1] - xc[c];
        let px = du / UNITS_PER_INCH * 96.0;
        let width = ((px - 5.0) / 7.0).max(1.0);
        col_widths.push(round_to(width, 2).min(250.0));
    }
    let mut row_heights: Vec<f64> = Vec::with_capacity(nrows);
    for r in 0..nrows {
        let height = round_to((yc[r + 1] - yc[r]) * PT_PER_UNIT, 2).max(1.0);
        let mut need = 0.0f64;
        for c in 0..ncols {
            if let Some(cell) = cells.get(&(r, c)) {
                if let Some(val) = &cell.value {
                    if val.contains('\n') {
                        let n_lines = val.matches('\n').count() as f64 + 1.0;
                        let fsize = cell.style.as_ref().map(|s| s.font_size).unwrap_or(10.0);
                        need = need.max(round_to(n_lines * fsize * 1.35 + 3.0, 2));
                    }
                }
            }
        }
        row_heights.push(height.max(need).min(409.0));
    }

    let used_rows: BTreeSet<usize> = cells.keys().map(|(r, _)| *r).collect();
    let used_cols: BTreeSet<usize> = cells.keys().map(|(_, c)| *c).collect();
    let dim = if let (Some(&max_r), Some(&max_c)) = (used_rows.iter().next_back(), used_cols.iter().next_back()) {
        format!("A1:{}{}", col_letter(max_c), max_r + 1)
    } else {
        "A1".to_string()
    };

    // XML листа
    let mut rows_xml: Vec<String> = Vec::new();
    for &r in &used_rows {
        let mut row_cells: Vec<String> = Vec::new();
        for &c in &used_cols {
            let cell = match cells.get(&(r, c)) {
                Some(x) => x,
                None => continue,
            };
            let sid = match &cell.style {
                Some(st) => {
                    let allow_wrap = cell.value.as_deref().map_or(false, |v| v.contains('\n'));
                    styles.xf_id(st, Some(allow_wrap))
                }
                None => 0,
            };
            let reference = format!("{}{}", col_letter(c), r + 1);
            match &cell.value {
                Some(val) if !val.is_empty() => row_cells.push(format!(
                    "<c r=\"{}\" s=\"{}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                    reference,
                    sid,
                    xml_escape(val)
                )),
                _ => row_cells.push(format!("<c r=\"{}\" s=\"{}\"/>", reference, sid)),
            }
        }
        if !row_cells.is_empty() {
            rows_xml.push(format!(
                "<row r=\"{}\" ht=\"{:.2}\" customHeight=\"1\">{}</row>",
                r + 1,
                row_heights[r],
                row_cells.join("")
            ));
        }
    }
    merges.sort();
    let merges_xml = if merges.is_empty() {
        String::new()
    } else {
        let mrefs: Vec<String> = merges
            .iter()
            .map(|(r1, c1, r2, c2)| {
                format!(
                    "<mergeCell ref=\"{}{}:{}{}\"/>",
                    col_letter(*c1),
                    r1 + 1,
                    col_letter(*c2),
                    r2 + 1
                )
            })
            .collect();
        format!(
            "<mergeCells count=\"{}\">{}</mergeCells>",
            mrefs.len(),
            mrefs.join("")
        )
    };

    let cols_xml = if col_widths.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> = col_widths
            .iter()
            .enumerate()
            .map(|(i, w)| {
                format!(
                    "<col min=\"{}\" max=\"{}\" width=\"{:.2}\" customWidth=\"1\"/>",
                    i + 1,
                    i + 1,
                    w
                )
            })
            .collect();
        format!("<cols>{}</cols>", parts.join(""))
    };
    let orientation = if landscape { "landscape" } else { "portrait" };
    let sheet_xml = format!(
        "{}<worksheet xmlns=\"{}\"><sheetPr><pageSetUpPr fitToPage=\"1\"/></sheetPr><dimension ref=\"{}\"/><sheetViews><sheetView showGridLines=\"0\" workbookViewId=\"0\"/></sheetViews><sheetFormatPr defaultRowHeight=\"15\"/>{}{}<sheetData>{}</sheetData>{}<pageMargins left=\"0\" right=\"0\" top=\"0\" bottom=\"0\" header=\"0\" footer=\"0\"/><pageSetup orientation=\"{}\" paperSize=\"9\" fitToWidth=\"1\" fitToHeight=\"0\"/></worksheet>",
        XML_HEADER,
        NS_MAIN,
        dim,
        cols_xml,
        "",
        rows_xml.join(""),
        merges_xml,
        orientation
    );
    (sheet_xml, col_widths, row_heights, landscape)
}

fn empty_xlsx_sheet() -> String {
    format!(
        "{}<worksheet xmlns=\"{}\"><dimension ref=\"A1\"/><sheetViews><sheetView showGridLines=\"0\" workbookViewId=\"0\"/></sheetViews><sheetFormatPr defaultRowHeight=\"15\"/><sheetData/></worksheet>",
        XML_HEADER, NS_MAIN
    )
}

/// Экспортирует отчёт в книгу XLSX (один лист на страницу).
pub fn export_xlsx(report: &Report, out_path: &Path, now: &Now) -> Result<(), String> {
    let mut styles = XlsxStyles::new();
    let mut sheets: Vec<(String, String)> = Vec::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for (i, page) in report.pages.iter().enumerate() {
        let (mut xml, _cw, _rh, _land) = build_xlsx_sheet(page, report, &mut styles, now);
        if xml.is_empty() {
            xml = empty_xlsx_sheet();
        }
        let base = format!("Страница {}", i + 1);
        let mut name = base.clone();
        let mut k = 2usize;
        while used_names.contains(&name) {
            name = format!("{} ({})", base, k);
            k += 1;
        }
        used_names.insert(name.clone());
        let truncated: String = name.chars().take(31).collect();
        sheets.push((truncated, xml));
    }

    let content_types = format!(
        "{}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>{}<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/><Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/></Types>",
        XML_HEADER,
        sheets
            .iter()
            .enumerate()
            .map(|(i, _)| format!(
                "<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>",
                i + 1
            ))
            .collect::<Vec<_>>()
            .join("")
    );
    let root_rels = format!(
        "{}<Relationships xmlns=\"{}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/><Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/></Relationships>",
        XML_HEADER, NS_PKG_REL
    );
    let wb_sheets = sheets
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            format!(
                "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                xml_escape(name),
                i + 1,
                i + 1
            )
        })
        .collect::<Vec<_>>()
        .join("");
    let workbook = format!(
        "{}<workbook xmlns=\"{}\" xmlns:r=\"{}\"><bookViews><workbookView xWindow=\"0\" yWindow=\"0\" windowWidth=\"24000\" windowHeight=\"12000\"/></bookViews><sheets>{}</sheets></workbook>",
        XML_HEADER, NS_MAIN, NS_REL, wb_sheets
    );
    let mut wb_rels_items: Vec<String> = sheets
        .iter()
        .enumerate()
        .map(|(i, _)| {
            format!(
                "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
                i + 1,
                i + 1
            )
        })
        .collect();
    wb_rels_items.push(format!(
        "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
        sheets.len() + 1
    ));
    let wb_rels = format!(
        "{}<Relationships xmlns=\"{}\">{}</Relationships>",
        XML_HEADER,
        NS_PKG_REL,
        wb_rels_items.join("")
    );
    let title = xml_escape(
        &report
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
    );
    let iso = now.naive.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let core = format!(
        "{}<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"><dc:title>{}</dc:title><dc:creator>PRNX Converter</dc:creator><dcterms:created xsi:type=\"dcterms:W3CDTF\">{}</dcterms:created><dcterms:modified xsi:type=\"dcterms:W3CDTF\">{}</dcterms:modified></cp:coreProperties>",
        XML_HEADER, title, iso, iso
    );
    let app = format!(
        "{}<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\"><Application>PRNX Converter</Application></Properties>",
        XML_HEADER
    );

    let mut zf = ZipWriter::new(now);
    zf.add("[Content_Types].xml", content_types.as_bytes());
    zf.add("_rels/.rels", root_rels.as_bytes());
    zf.add("xl/workbook.xml", workbook.as_bytes());
    zf.add("xl/_rels/workbook.xml.rels", wb_rels.as_bytes());
    zf.add("xl/styles.xml", styles.to_xml().as_bytes());
    for (i, (_name, xml)) in sheets.iter().enumerate() {
        zf.add(&format!("xl/worksheets/sheet{}.xml", i + 1), xml.as_bytes());
    }
    zf.add("docProps/core.xml", core.as_bytes());
    zf.add("docProps/app.xml", app.as_bytes());
    zf.finish(out_path)
}

// ===========================================================================
//  DOCX (фиксированная вёрстка через VML-shape'ы, якорь — страница)
// ===========================================================================

const _NS_W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";

const DOCX_EXTRA: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:v=\"urn:schemas-microsoft-com:vml\" xmlns:o=\"urn:schemas-microsoft-com:office:office\" xmlns:w10=\"urn:schemas-microsoft-com:office:word\" xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\" mc:Ignorable=\"w14 wp14\" xmlns:w14=\"http://schemas.microsoft.com/office/word/2010/wordml\" xmlns:wp14=\"http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing\" xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"";

fn docx_pt(u: f64) -> f64 {
    u * PT_PER_UNIT
}

fn rpr_xml(st: &Style, tag: &str) -> String {
    let family = xml_escape(if st.font_family.is_empty() { "Arial" } else { &st.font_family });
    let mut bits: Vec<String> = vec![format!(
        "<w:rFonts w:ascii=\"{}\" w:hAnsi=\"{}\" w:cs=\"{}\" w:eastAsia=\"{}\"/>",
        family, family, family, family
    )];
    if st.bold {
        bits.push("<w:b/><w:bCs/>".to_string());
    }
    if st.italic {
        bits.push("<w:i/><w:iCs/>".to_string());
    }
    if st.strike {
        bits.push("<w:strike/>".to_string());
    }
    if st.underline {
        bits.push("<w:u w:val=\"single\"/>".to_string());
    }
    bits.push(format!("<w:color w:val=\"{}\"/>", color_hex(st.fore)));
    let half = (py_round(st.font_size * 2.0) as i64).max(2);
    bits.push(format!("<w:sz w:val=\"{}\"/><w:szCs w:val=\"{}\"/>", half, half));
    bits.push("<w:lang w:val=\"ru-RU\" w:eastAsia=\"ru-RU\" w:bidi=\"ar-SA\"/>".to_string());
    format!("<{}>{}</{}>", tag, bits.join(""), tag)
}

struct DocxWriter<'a> {
    report: &'a Report,
    now: &'a Now,
    shape_id: i64,
    spid: i64,
    z: i64,
    pict_count: usize,
}

impl<'a> DocxWriter<'a> {
    fn new(report: &'a Report, now: &'a Now) -> Self {
        DocxWriter { report, now, shape_id: 0, spid: 1025, z: 1, pict_count: 0 }
    }

    fn next_ids(&mut self) -> (i64, i64, i64) {
        self.shape_id += 1;
        self.spid += 1;
        self.z += 1;
        (self.shape_id, self.spid, self.z)
    }

    fn style_attr(x: f64, y: f64, w: f64, h: f64, z: i64) -> String {
        format!(
            "position:absolute;margin-left:{:.3}pt;margin-top:{:.3}pt;width:{:.3}pt;height:{:.3}pt;z-index:{};mso-position-horizontal:absolute;mso-position-horizontal-relative:page;mso-position-vertical:absolute;mso-position-vertical-relative:page;mso-wrap-style:none",
            docx_pt(x),
            docx_pt(y),
            docx_pt(w).max(0.3),
            docx_pt(h).max(0.3),
            z
        )
    }

    fn pict_open(&mut self) -> String {
        let mut s = String::new();
        if self.pict_count == 0 {
            s.push_str("<v:shapetype id=\"_x0000_t202\" coordsize=\"21600,21600\" o:spt=\"202\" path=\"m,l,21600r21600,l21600,xe\"><v:stroke joinstyle=\"miter\"/><v:path gradientshapeok=\"t\" o:connecttype=\"rect\"/></v:shapetype>");
        }
        self.pict_count += 1;
        s
    }

    fn rect_shape(&mut self, x: f64, y: f64, w: f64, h: f64, color: Color) -> String {
        if w <= 0.0 || h <= 0.0 || color.a == 0 {
            return String::new();
        }
        let (sid, spid, z) = self.next_ids();
        let open = self.pict_open();
        let st = Self::style_attr(x, y, w, h, z);
        format!(
            "<w:r><w:pict>{}<v:shape id=\"Shp{}\" o:spid=\"_x0000_s{}\" type=\"#_x0000_t202\" style=\"{}\" filled=\"t\" fillcolor=\"#{}\" stroked=\"f\"/></w:pict></w:r>",
            open,
            sid,
            spid,
            st,
            color_hex(color)
        )
    }

    fn border_shapes(&mut self, v: &Visual) -> String {
        let st = &v.style;
        if st.sides == 0 || st.border_width_pt <= 0.0 || st.border_color.a == 0 {
            return String::new();
        }
        let t = (st.border_width_pt / PT_PER_UNIT).max(0.5);
        let mut out = String::new();
        if st.sides & SIDE_TOP != 0 {
            out.push_str(&self.rect_shape(v.x, v.y, v.w, t.min(v.h), st.border_color));
        }
        if st.sides & SIDE_BOTTOM != 0 {
            out.push_str(&self.rect_shape(
                v.x,
                v.y + v.h - t.min(v.h),
                v.w,
                t.min(v.h),
                st.border_color,
            ));
        }
        if st.sides & SIDE_LEFT != 0 {
            out.push_str(&self.rect_shape(v.x, v.y, t.min(v.w), v.h, st.border_color));
        }
        if st.sides & SIDE_RIGHT != 0 {
            out.push_str(&self.rect_shape(
                v.x + v.w - t.min(v.w),
                v.y,
                t.min(v.w),
                v.h,
                st.border_color,
            ));
        }
        out
    }

    fn textbox_shape(&mut self, v: &Visual) -> String {
        let st = &v.style;
        let text = match v.text.as_deref() {
            Some(t) if !t.is_empty() => t,
            _ => return String::new(),
        };
        let padl = st.padding[0];
        let padt = st.padding[1];
        let padr = st.padding[2];
        let padb = st.padding[3];
        let ix = v.x + padl;
        let iy = v.y + padt;
        let iw = v.w - padl - padr;
        let ih = v.h - padt - padb;
        if iw <= 0.01 || ih <= 0.01 {
            return String::new();
        }
        let (sid, spid, z) = self.next_ids();
        let open = self.pict_open();
        let va = match st.v_align {
            VAlign::Top => "top",
            VAlign::Middle => "middle",
            VAlign::Bottom => "bottom",
        };
        let jc = match st.h_align {
            HAlign::Left => "left",
            HAlign::Center => "center",
            HAlign::Right => "right",
        };
        let rpr = rpr_xml(st, "w:rPr");
        let line = (py_round(st.font_size * 1.16 * 20.0) as i64).max(20);
        let ppr = format!(
            "<w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"{}\" w:lineRule=\"exact\"/><w:jc w:val=\"{}\"/>{}</w:pPr>",
            line, jc, rpr
        );
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut runs: Vec<String> = Vec::new();
        for (i, seg) in normalized.split('\n').enumerate() {
            if i > 0 {
                runs.push(format!("<w:r>{}<w:br/></w:r>", rpr));
            }
            if !seg.is_empty() {
                runs.push(format!(
                    "<w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                    rpr,
                    xml_escape(seg)
                ));
            }
        }
        let para = format!("<w:p>{}{}</w:p>", ppr, runs.join(""));
        let st_attr = Self::style_attr(ix, iy, iw, ih, z);
        format!(
            "<w:r><w:pict>{}<v:shape id=\"Shp{}\" o:spid=\"_x0000_s{}\" type=\"#_x0000_t202\" style=\"{}\" filled=\"f\" stroked=\"f\"><v:textbox inset=\"0,0,0,0\" style=\"mso-fit-shape-to-text:f;v-text-anchor:{}\"><w:txbxContent>{}</w:txbxContent></v:textbox><w10:wrap type=\"none\"/></v:shape></w:pict></w:r>",
            open, sid, spid, st_attr, va, para
        )
    }

    fn anchor_paragraph(content: &str) -> String {
        format!(
            "<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/><w:rPr><w:sz w:val=\"2\"/><w:szCs w:val=\"2\"/></w:rPr></w:pPr>{}</w:p>",
            content
        )
    }

    fn page_break_paragraph() -> String {
        "<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/><w:rPr><w:sz w:val=\"2\"/><w:szCs w:val=\"2\"/></w:rPr></w:pPr><w:r><w:rPr><w:sz w:val=\"2\"/><w:szCs w:val=\"2\"/></w:rPr><w:br w:type=\"page\"/></w:r></w:p>".to_string()
    }

    fn build_document(&mut self) -> String {
        let mut body_parts: Vec<String> = Vec::new();
        let total_pages = self.report.pages.len();
        for (pi, page) in self.report.pages.iter().enumerate() {
            let visuals = flatten_page(page, self.report, self.now);
            let mut shapes: Vec<String> = Vec::new();
            // фон страницы, если он не белый
            if !(page.background.r == 255
                && page.background.g == 255
                && page.background.b == 255
                && page.background.a == 255)
            {
                shapes.push(self.rect_shape(0.0, 0.0, page.width, page.height, page.background));
            }
            for v in &visuals {
                if let Some(back) = v.style.back {
                    if back.a > 0 {
                        shapes.push(self.rect_shape(v.x, v.y, v.w, v.h, back));
                    }
                }
                shapes.push(self.border_shapes(v));
                if v.text.as_deref().map_or(false, |t| !t.is_empty()) {
                    shapes.push(self.textbox_shape(v));
                }
            }
            body_parts.push(Self::anchor_paragraph(&shapes.join("")));
            if pi + 1 < total_pages {
                body_parts.push(Self::page_break_paragraph());
            }
        }
        let first = &self.report.pages[0];
        let w_tw = py_round(first.width * PT_PER_UNIT * 20.0) as i64;
        let h_tw = py_round(first.height * PT_PER_UNIT * 20.0) as i64;
        let orient = if first.width > first.height { " w:orient=\"landscape\"" } else { "" };
        let sect = format!(
            "<w:sectPr><w:pgSz w:w=\"{}\" w:h=\"{}\"{}/><w:pgMar w:top=\"0\" w:right=\"0\" w:bottom=\"0\" w:left=\"0\" w:header=\"0\" w:footer=\"0\" w:gutter=\"0\"/><w:cols w:space=\"720\"/><w:docGrid w:linePitch=\"360\"/></w:sectPr>",
            w_tw, h_tw, orient
        );
        format!(
            "{}<w:document {}><w:body>{}{}</w:body></w:document>",
            XML_HEADER,
            DOCX_EXTRA,
            body_parts.join(""),
            sect
        )
    }
}

/// Экспортирует отчёт в DOCX (VML-текстовые поля с привязкой к странице).
pub fn export_docx(report: &Report, out_path: &Path, now: &Now) -> Result<(), String> {
    let mut writer = DocxWriter::new(report, now);
    let document_xml = writer.build_document();
    let content_types = format!(
        "{}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/><Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/><Override PartName=\"/word/settings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml\"/><Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/><Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/></Types>",
        XML_HEADER
    );
    let root_rels = format!(
        "{}<Relationships xmlns=\"{}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/><Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/></Relationships>",
        XML_HEADER, NS_PKG_REL
    );
    let doc_rels = format!(
        "{}<Relationships xmlns=\"{}\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings\" Target=\"settings.xml\"/></Relationships>",
        XML_HEADER, NS_PKG_REL
    );
    let styles = format!(
        "{}<w:styles xmlns:w=\"{}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Arial\" w:hAnsi=\"Arial\" w:cs=\"Arial\"/><w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style></w:styles>",
        XML_HEADER, _NS_W
    );
    let settings = format!(
        "{}<w:settings xmlns:w=\"{}\"><w:zoom w:percent=\"100\"/><w:compat><w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/></w:compat></w:settings>",
        XML_HEADER, _NS_W
    );
    let title = xml_escape(
        &report
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
    );
    let iso = now.naive.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let core = format!(
        "{}<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"><dc:title>{}</dc:title><dc:creator>PRNX Converter</dc:creator><dcterms:created xsi:type=\"dcterms:W3CDTF\">{}</dcterms:created><dcterms:modified xsi:type=\"dcterms:W3CDTF\">{}</dcterms:modified></cp:coreProperties>",
        XML_HEADER, title, iso, iso
    );
    let app = format!(
        "{}<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\"><Application>PRNX Converter</Application></Properties>",
        XML_HEADER
    );

    let mut zf = ZipWriter::new(now);
    zf.add("[Content_Types].xml", content_types.as_bytes());
    zf.add("_rels/.rels", root_rels.as_bytes());
    zf.add("word/document.xml", document_xml.as_bytes());
    zf.add("word/_rels/document.xml.rels", doc_rels.as_bytes());
    zf.add("word/styles.xml", styles.as_bytes());
    zf.add("word/settings.xml", settings.as_bytes());
    zf.add("docProps/core.xml", core.as_bytes());
    zf.add("docProps/app.xml", app.as_bytes());
    zf.finish(out_path)
}

// ===========================================================================
//  CSV / TXT
// ===========================================================================

fn brick_plain_text(b: &Brick, page: &Page, total: usize, now: &Now, report: &Report) -> String {
    if b.kind == "PageInfoText" {
        return render_page_info(b, page.number, total, now, report);
    }
    if b.kind == "Label" {
        return b.text.clone().unwrap_or_default();
    }
    String::new()
}

fn collect_text(b: &Brick, page: &Page, total: usize, now: &Now, report: &Report) -> String {
    let mut parts: Vec<String> = Vec::new();
    if b.kind == "Label" || b.kind == "PageInfoText" {
        let t = brick_plain_text(b, page, total, now, report);
        if !t.is_empty() {
            parts.push(t);
        }
    }
    for c in &b.children {
        let t = collect_text(c, page, total, now, report);
        if !t.is_empty() {
            parts.push(t);
        }
    }
    parts.join(" ")
}

fn walk_tables(
    b: &Brick,
    tables: &mut Vec<Vec<Vec<String>>>,
    page: &Page,
    total: usize,
    now: &Now,
    report: &Report,
) {
    if b.kind == "Table" {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut row_bricks: Vec<&Brick> = b.children.iter().filter(|c| c.kind == "Row").collect();
        if row_bricks.is_empty() {
            row_bricks = b.children.iter().collect();
        }
        for rb in row_bricks {
            if rb.kind == "Row" {
                let cells: Vec<String> = rb
                    .children
                    .iter()
                    .map(|cell| collect_text(cell, page, total, now, report).trim().to_string())
                    .collect();
                rows.push(cells);
            } else {
                rows.push(vec![collect_text(rb, page, total, now, report).trim().to_string()]);
            }
        }
        if !rows.is_empty() {
            tables.push(rows);
        }
        return;
    }
    for c in &b.children {
        walk_tables(c, tables, page, total, now, report);
    }
}

fn iter_tables(page: &Page, report: &Report, now: &Now) -> Vec<Vec<Vec<String>>> {
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
    let total = report.pages.len();
    for b in &page.bricks {
        walk_tables(b, &mut tables, page, total, now, report);
    }
    tables
}

fn csv_field(s: &str) -> String {
    if s.contains(';') || s.contains('"') || s.contains('\r') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn csv_row(buf: &mut String, fields: &[String]) {
    let line = fields.iter().map(|f| csv_field(f)).collect::<Vec<_>>().join(";");
    buf.push_str(&line);
    buf.push_str("\r\n");
}

fn csv_empty_row(buf: &mut String) {
    buf.push_str("\r\n");
}

fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// Экспортирует таблицы отчёта в CSV (разделитель `;`, UTF-8 BOM).
pub fn export_csv(report: &Report, out_path: &Path, now: &Now) -> Result<(), String> {
    let mut buf = String::new();
    let mut any_rows = false;
    for page in &report.pages {
        let tables = iter_tables(page, report, now);
        if !tables.is_empty() {
            if any_rows {
                csv_empty_row(&mut buf);
            }
            for (ti, rows) in tables.iter().enumerate() {
                if ti > 0 {
                    csv_empty_row(&mut buf);
                }
                let max_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
                for r in rows {
                    let mut row = r.clone();
                    while row.len() < max_cols {
                        row.push(String::new());
                    }
                    csv_row(&mut buf, &row);
                    any_rows = true;
                }
            }
        } else {
            // Нет таблиц — выгружаем текст в один столбец
            let mut visuals: Vec<Visual> = iter_leaf_visuals(page, report, now)
                .into_iter()
                .filter(|v| v.text.as_deref().map_or(false, |t| !t.is_empty()))
                .collect();
            visuals.sort_by(|a, b| {
                let ka = py_round((a.y + a.h / 2.0) / 12.0) as i64;
                let kb = py_round((b.y + b.h / 2.0) / 12.0) as i64;
                ka.cmp(&kb).then_with(|| cmp_f64(a.x, b.x))
            });
            if any_rows && !visuals.is_empty() {
                csv_empty_row(&mut buf);
            }
            for v in &visuals {
                csv_row(&mut buf, &[v.text.clone().unwrap_or_default()]);
                any_rows = true;
            }
        }
    }
    let mut data: Vec<u8> = Vec::with_capacity(buf.len() + 3);
    data.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    data.extend_from_slice(buf.as_bytes());
    fs::write(out_path, &data)
        .map_err(|e| format!("Не удалось записать CSV {}: {}", out_path.display(), e))
}

fn whitespace_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

/// Экспортирует текст отчёта в TXT (строки по визуальным рядам, табуляция между колонками).
pub fn export_txt(report: &Report, out_path: &Path, now: &Now) -> Result<(), String> {
    let mut lines_out: Vec<String> = Vec::new();
    for (pi, page) in report.pages.iter().enumerate() {
        if pi > 0 {
            lines_out.push("\x0c".to_string());
        }
        let mut items: Vec<Visual> = iter_leaf_visuals(page, report, now)
            .into_iter()
            .filter(|v| v.text.as_deref().map_or(false, |t| !t.is_empty()))
            .collect();
        items.sort_by(|a, b| {
            cmp_f64(a.y + a.h / 2.0, b.y + b.h / 2.0).then_with(|| cmp_f64(a.x, b.x))
        });
        // Группируем элементы в строки по вертикальному центру
        let mut rows: Vec<Vec<Visual>> = Vec::new();
        let mut row_centers: Vec<f64> = Vec::new();
        for v in items {
            let yc = v.y + v.h / 2.0;
            let nrows = rows.len();
            if nrows > 0 {
                let last_center = row_centers[nrows - 1];
                if (yc - last_center).abs() <= 18.0f64.max(v.h * 0.45) {
                    rows[nrows - 1].push(v);
                    let len = rows[nrows - 1].len() as f64;
                    row_centers[nrows - 1] = (last_center * (len - 1.0) + yc) / len;
                    continue;
                }
            }
            rows.push(vec![v]);
            row_centers.push(yc);
        }
        for mut row in rows {
            row.sort_by(|a, b| cmp_f64(a.x, b.x));
            // Пустые ячейки пропускаем
            let cells: Vec<String> = row
                .iter()
                .map(|v| {
                    whitespace_re()
                        .replace_all(v.text.as_deref().unwrap_or(""), " ")
                        .trim()
                        .to_string()
                })
                .filter(|c| !c.is_empty())
                .collect();
            if !cells.is_empty() {
                lines_out.push(cells.join("\t"));
            }
        }
    }
    let mut text = lines_out.join("\r\n");
    text.push_str("\r\n");
    let mut data: Vec<u8> = Vec::with_capacity(text.len() + 3);
    data.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    data.extend_from_slice(text.as_bytes());
    fs::write(out_path, &data)
        .map_err(|e| format!("Не удалось записать TXT {}: {}", out_path.display(), e))
}
