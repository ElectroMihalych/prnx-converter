//! Экспорт PRNX в PDF: собственный PDF-writer со встраиванием TrueType-шрифтов
//! (Type0 / CIDFontType2 / Identity-H, ToUnicode CMap, сжатие FlateDecode).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;

use chrono::{Datelike, Timelike};
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::prnx_core::{
    color_rgb_float, flatten_page, wrap_text, Color, FaceMetrics, FontFace, FontManager, Now, Page,
    Report, Style, TTFont, Visual, PT_PER_UNIT, SIDE_BOTTOM, SIDE_LEFT, SIDE_RIGHT, SIDE_TOP,
};

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data).expect("compress into Vec cannot fail");
    enc.finish().expect("compress into Vec cannot fail")
}

fn pdf_escape_name(name: &str) -> String {
    let s: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    if s.is_empty() {
        "Font".to_string()
    } else {
        s
    }
}

fn hex_upper(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02X}", b));
    }
    s
}

/// Строка PDF в UTF-16BE hex с BOM.
fn pdf_unicode_hex(text: &str) -> String {
    let mut bytes: Vec<u8> = Vec::new();
    for u in text.encode_utf16() {
        bytes.extend_from_slice(&u.to_be_bytes());
    }
    format!("FEFF{}", hex_upper(&bytes))
}

fn pdf_date(now: &Now) -> String {
    let dt = &now.naive;
    let sign = if now.offset_min >= 0 { "+" } else { "-" };
    let total = now.offset_min.abs();
    format!(
        "D:{:04}{:02}{:02}{:02}{:02}{:02}{}{:02}'{:02}'",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        sign,
        total / 60,
        total % 60
    )
}

// ---------------------------------------------------------------------------
// PDF-объекты
// ---------------------------------------------------------------------------

struct PdfBuilder {
    objects: Vec<Option<Vec<u8>>>, // 1-based; objects[0] не используется
}

impl PdfBuilder {
    fn new() -> Self {
        PdfBuilder { objects: vec![None] }
    }

    fn reserve(&mut self) -> usize {
        self.objects.push(None);
        self.objects.len() - 1
    }

    fn set_bytes(&mut self, obj_id: usize, data: Vec<u8>) {
        self.objects[obj_id] = Some(data);
    }

    fn set_str(&mut self, obj_id: usize, data: &str) {
        self.set_bytes(obj_id, data.as_bytes().to_vec());
    }

    fn add_bytes(&mut self, data: impl Into<Vec<u8>>) -> usize {
        let oid = self.reserve();
        self.set_bytes(oid, data.into());
        oid
    }

    fn add_str(&mut self, data: &str) -> usize {
        self.add_bytes(data.as_bytes().to_vec())
    }

    fn add_stream(&mut self, data: &[u8], extra_dict: &str) -> usize {
        let comp = zlib_compress(data);
        let mut buf: Vec<u8> = Vec::with_capacity(comp.len() + 128);
        let extra = if extra_dict.is_empty() { String::new() } else { format!(" {}", extra_dict) };
        buf.extend_from_slice(
            format!(
                "<< /Length {} /Filter /FlateDecode{} >>\nstream\n",
                comp.len(),
                extra
            )
            .as_bytes(),
        );
        buf.extend_from_slice(&comp);
        buf.extend_from_slice(b"\nendstream");
        self.add_bytes(buf)
    }

    fn save(&self, path: &Path, root_id: usize, info_id: Option<usize>) -> Result<(), String> {
        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n");
        let mut offsets = vec![0usize; self.objects.len()];
        for i in 1..self.objects.len() {
            offsets[i] = out.len();
            out.extend_from_slice(format!("{} 0 obj\n", i).as_bytes());
            match &self.objects[i] {
                Some(data) => out.extend_from_slice(data),
                None => out.extend_from_slice(b"null"),
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", self.objects.len()).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for i in 1..self.objects.len() {
            out.extend_from_slice(format!("{:010} 00000 n \n", offsets[i]).as_bytes());
        }
        let mut trailer = format!("<< /Size {} /Root {} 0 R", self.objects.len(), root_id);
        if let Some(info) = info_id {
            trailer.push_str(&format!(" /Info {} 0 R", info));
        }
        trailer.push_str(" >>");
        out.extend_from_slice(
            format!("trailer\n{}\nstartxref\n{}\n%%EOF\n", trailer, xref).as_bytes(),
        );
        fs::write(path, &out).map_err(|e| format!("Не удалось записать PDF {}: {}", path.display(), e))
    }
}

struct PdfFont {
    face: FontFace,
    metrics: FaceMetrics,
    ttf: Rc<TTFont>,
    res_name: String,
    used_gids: BTreeSet<u16>,
    used_chars: BTreeMap<u16, char>,
}

impl PdfFont {
    fn new(face: FontFace, metrics: FaceMetrics, res_name: String) -> Self {
        let ttf = metrics.ttf.clone();
        PdfFont {
            face,
            metrics,
            ttf,
            res_name,
            used_gids: BTreeSet::new(),
            used_chars: BTreeMap::new(),
        }
    }

    fn encode(&mut self, text: &str) -> String {
        let ttf = self.ttf.clone();
        let mut out = String::new();
        for ch in text.chars() {
            let gid = ttf.gid(ch);
            self.used_gids.insert(gid);
            self.used_chars.entry(gid).or_insert(ch);
            out.push_str(&format!("{:04X}", gid));
        }
        out
    }
}

fn fill_rect_ops(
    ops: &mut Vec<String>,
    page: &Page,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    color: Color,
    alpha: Option<&str>,
) {
    if w <= 0.0 || h <= 0.0 || color.a == 0 {
        return;
    }
    let (r, g, b) = color_rgb_float(color);
    let x0 = x * PT_PER_UNIT;
    let y0 = page.height * PT_PER_UNIT - (y + h) * PT_PER_UNIT;
    let wpt = w * PT_PER_UNIT;
    let hpt = h * PT_PER_UNIT;
    ops.push("q".to_string());
    if let Some(a) = alpha {
        ops.push(format!("/{} gs", a));
    }
    ops.push(format!("{:.4} {:.4} {:.4} rg", r, g, b));
    ops.push(format!("{:.3} {:.3} {:.3} {:.3} re f", x0, y0, wpt, hpt));
    ops.push("Q".to_string());
}

const DASH_PATTERNS: &[(&str, &[f64])] = &[
    ("dash", &[3.0, 2.0]),
    ("dot", &[1.0, 1.5]),
    ("dashdot", &[3.0, 1.5, 1.0, 1.5]),
    ("dashdotdot", &[3.0, 1.5, 1.0, 1.5, 1.0, 1.5]),
    ("double", &[]),
];

struct PDFRenderer<'a> {
    report: &'a Report,
    now: &'a Now,
    fm: FontManager,
    fonts: HashMap<(String, bool, bool), usize>,
    font_list: Vec<PdfFont>,
    alphas: BTreeSet<u8>,
    counter: usize,
}

impl<'a> PDFRenderer<'a> {
    fn new(report: &'a Report, now: &'a Now) -> Self {
        PDFRenderer {
            report,
            now,
            fm: FontManager::new(),
            fonts: HashMap::new(),
            font_list: Vec::new(),
            alphas: BTreeSet::new(),
            counter: 0,
        }
    }

    fn font_idx(&mut self, st: &Style) -> Result<usize, String> {
        let face = self.fm.resolve_style(st).map_err(|e| e.to_string())?;
        let key = face.key();
        if let Some(&i) = self.fonts.get(&key) {
            return Ok(i);
        }
        let ttf = self.fm.ttf(&face).map_err(|e| e.to_string())?;
        let metrics = FaceMetrics::new(face.clone(), ttf);
        self.counter += 1;
        let res = PdfFont::new(face, metrics, format!("F{}", self.counter));
        let idx = self.font_list.len();
        self.font_list.push(res);
        self.fonts.insert(key, idx);
        Ok(idx)
    }

    fn alpha_name(&mut self, alpha: u8) -> String {
        self.alphas.insert(alpha);
        format!("GS{}", alpha)
    }

    fn draw_style_box(&mut self, ops: &mut Vec<String>, page: &Page, v: &Visual) {
        let st = &v.style;
        if let Some(back) = st.back {
            if back.a > 0 {
                let alpha = if back.a < 255 { Some(self.alpha_name(back.a)) } else { None };
                fill_rect_ops(ops, page, v.x, v.y, v.w, v.h, back, alpha.as_deref());
            }
        }
        if st.sides == 0 || st.border_width_pt <= 0.0 || st.border_color.a == 0 {
            return;
        }
        let bw = st.border_width_pt;
        let t = bw / PT_PER_UNIT;
        let color = st.border_color;
        let alpha = if color.a < 255 { Some(self.alpha_name(color.a)) } else { None };
        let alpha_ref = alpha.as_deref();
        let dash = st.border_dash.trim().to_lowercase().replace(' ', "");
        if dash == "solid" {
            if st.sides & SIDE_TOP != 0 {
                fill_rect_ops(ops, page, v.x, v.y, v.w, t.min(v.h), color, alpha_ref);
            }
            if st.sides & SIDE_BOTTOM != 0 {
                fill_rect_ops(
                    ops,
                    page,
                    v.x,
                    v.y + v.h - t.min(v.h),
                    v.w,
                    t.min(v.h),
                    color,
                    alpha_ref,
                );
            }
            if st.sides & SIDE_LEFT != 0 {
                fill_rect_ops(ops, page, v.x, v.y, t.min(v.w), v.h, color, alpha_ref);
            }
            if st.sides & SIDE_RIGHT != 0 {
                fill_rect_ops(
                    ops,
                    page,
                    v.x + v.w - t.min(v.w),
                    v.y,
                    t.min(v.w),
                    v.h,
                    color,
                    alpha_ref,
                );
            }
        } else {
            let (r, g, b) = color_rgb_float(color);
            let pattern: &[f64] = DASH_PATTERNS
                .iter()
                .find(|(name, _)| *name == dash)
                .map(|(_, p)| *p)
                .unwrap_or(&[3.0, 2.0]);
            let pat = if pattern.is_empty() {
                "[] 0 d".to_string()
            } else {
                let parts: Vec<String> = pattern
                    .iter()
                    .map(|p| format!("{:.2}", p * bw.max(0.5)))
                    .collect();
                format!("[{}] 0 d", parts.join(" "))
            };
            let x0 = v.x * PT_PER_UNIT;
            let x1 = (v.x + v.w) * PT_PER_UNIT;
            let ytop = page.height * PT_PER_UNIT - v.y * PT_PER_UNIT;
            let ybot = page.height * PT_PER_UNIT - (v.y + v.h) * PT_PER_UNIT;
            ops.push("q".to_string());
            if let Some(a) = alpha_ref {
                ops.push(format!("/{} gs", a));
            }
            ops.push(format!(
                "{:.4} {:.4} {:.4} RG {:.3} w {}",
                r, g, b, bw, pat
            ));
            if st.sides & SIDE_TOP != 0 {
                ops.push(format!(
                    "{:.3} {:.3} m {:.3} {:.3} l S",
                    x0,
                    ytop - bw / 2.0,
                    x1,
                    ytop - bw / 2.0
                ));
            }
            if st.sides & SIDE_BOTTOM != 0 {
                ops.push(format!(
                    "{:.3} {:.3} m {:.3} {:.3} l S",
                    x0,
                    ybot + bw / 2.0,
                    x1,
                    ybot + bw / 2.0
                ));
            }
            if st.sides & SIDE_LEFT != 0 {
                ops.push(format!(
                    "{:.3} {:.3} m {:.3} {:.3} l S",
                    x0 + bw / 2.0,
                    ytop,
                    x0 + bw / 2.0,
                    ybot
                ));
            }
            if st.sides & SIDE_RIGHT != 0 {
                ops.push(format!(
                    "{:.3} {:.3} m {:.3} {:.3} l S",
                    x1 - bw / 2.0,
                    ytop,
                    x1 - bw / 2.0,
                    ybot
                ));
            }
            ops.push("Q".to_string());
        }
    }

    /// Рисует текст; возвращает имя ресурса шрифта, если он был зарегистрирован.
    fn draw_text(&mut self, ops: &mut Vec<String>, page: &Page, v: &Visual) -> Result<Option<String>, String> {
        let st = &v.style;
        let text = match v.text.as_deref() {
            Some(t) if !t.is_empty() => t,
            _ => return Ok(None),
        };
        let fi = self.font_idx(st)?;
        let res_name = self.font_list[fi].res_name.clone();
        let metrics = self.font_list[fi].metrics.clone();
        let synth_bold = self.font_list[fi].face.synth_bold;
        let synth_italic = self.font_list[fi].face.synth_italic;

        let size = st.font_size;
        let padl = st.padding[0];
        let padt = st.padding[1];
        let padr = st.padding[2];
        let padb = st.padding[3];
        let ix = v.x + padl;
        let iy = v.y + padt;
        let iw = v.w - padl - padr;
        let ih = v.h - padt - padb;
        if iw <= 0.01 || ih <= 0.01 {
            return Ok(Some(res_name));
        }
        let iw_pt = iw * PT_PER_UNIT;
        let ih_pt = ih * PT_PER_UNIT;
        let asc = metrics.asc * size;
        let desc = metrics.desc * size;
        let line_h = metrics.line_height(size);
        let mut lines = wrap_text(text, &metrics, size, iw_pt, st.wrap);
        if lines.is_empty() {
            return Ok(Some(res_name));
        }
        let max_lines = ((ih_pt / line_h + 1e-6).floor() as isize).max(1) as usize;
        if lines.len() > max_lines {
            lines.truncate(max_lines);
        }
        let block_h = lines.len() as f64 * line_h;
        let top_pt = match st.v_align {
            crate::prnx_core::VAlign::Bottom => iy * PT_PER_UNIT + ih_pt - block_h,
            crate::prnx_core::VAlign::Middle => iy * PT_PER_UNIT + (ih_pt - block_h) / 2.0,
            crate::prnx_core::VAlign::Top => iy * PT_PER_UNIT,
        };
        let page_h_pt = page.height * PT_PER_UNIT;
        let (r, g, b) = color_rgb_float(st.fore);
        let alpha = if st.fore.a < 255 { Some(self.alpha_name(st.fore.a)) } else { None };

        ops.push("q".to_string());
        if let Some(a) = &alpha {
            ops.push(format!("/{} gs", a));
        }
        // клип по внутренней области ячейки
        ops.push(format!(
            "{:.3} {:.3} {:.3} {:.3} re W n",
            ix * PT_PER_UNIT,
            page_h_pt - (iy + ih) * PT_PER_UNIT,
            iw * PT_PER_UNIT,
            ih * PT_PER_UNIT
        ));
        ops.push(format!("{:.4} {:.4} {:.4} rg {:.4} {:.4} {:.4} RG", r, g, b, r, g, b));
        if synth_bold {
            ops.push(format!("{:.3} w 2 Tr", size * 0.03));
        }
        let skew = if synth_italic { 0.21 } else { 0.0 };
        for (i, line) in lines.iter().enumerate() {
            let visible: &str = if matches!(
                st.h_align,
                crate::prnx_core::HAlign::Center | crate::prnx_core::HAlign::Right
            ) {
                line.trim_end_matches(' ')
            } else {
                line.as_str()
            };
            if visible.is_empty() {
                continue;
            }
            let w_pt = metrics.text_width(visible, size);
            let x_pt = match st.h_align {
                crate::prnx_core::HAlign::Center => ix * PT_PER_UNIT + (iw_pt - w_pt) / 2.0,
                crate::prnx_core::HAlign::Right => ix * PT_PER_UNIT + iw_pt - w_pt,
                crate::prnx_core::HAlign::Left => ix * PT_PER_UNIT,
            };
            let baseline_pt = top_pt + i as f64 * line_h + (line_h - (asc - desc)) / 2.0 + asc;
            let y_pdf = page_h_pt - baseline_pt;
            let hexstr = self.font_list[fi].encode(visible);
            if hexstr.is_empty() {
                continue;
            }
            ops.push(format!(
                "BT /{} {:.3} Tf 1 0 {:.3} 1 {:.3} {:.3} Tm <{}> Tj ET",
                res_name, size, skew, x_pt, y_pdf, hexstr
            ));
        }
        ops.push("Q".to_string());
        Ok(Some(res_name))
    }

    fn render_page(&mut self, page: &Page) -> Result<(String, BTreeSet<String>), String> {
        let mut ops: Vec<String> = Vec::new();
        let wpt = page.width * PT_PER_UNIT;
        let hpt = page.height * PT_PER_UNIT;
        let (r, g, b) = color_rgb_float(page.background);
        ops.push(format!(
            "{:.4} {:.4} {:.4} rg 0 0 {:.3} {:.3} re f",
            r, g, b, wpt, hpt
        ));
        let mut used_fonts: BTreeSet<String> = BTreeSet::new();
        let visuals = flatten_page(page, self.report, self.now);
        for v in &visuals {
            self.draw_style_box(&mut ops, page, v);
            if let Some(res_name) = self.draw_text(&mut ops, page, v)? {
                used_fonts.insert(res_name);
            }
        }
        Ok((ops.join("\n"), used_fonts))
    }

    fn build_font(pdf: &mut PdfBuilder, res: &PdfFont, serial: usize) -> Result<usize, String> {
        let ttf = &res.ttf;
        let upem = if ttf.units_per_em == 0 { 1000.0 } else { ttf.units_per_em as f64 };
        // Встроенный файл шрифта
        let comp = zlib_compress(&ttf.data);
        let mut fb: Vec<u8> = Vec::with_capacity(comp.len() + 128);
        fb.extend_from_slice(
            format!(
                "<< /Length {} /Length1 {} /Filter /FlateDecode >>\nstream\n",
                comp.len(),
                ttf.data.len()
            )
            .as_bytes(),
        );
        fb.extend_from_slice(&comp);
        fb.extend_from_slice(b"\nendstream");
        let ff_id = pdf.add_bytes(fb);

        let ps_name = format!(
            "PXR{}{}{}{}",
            pdf_escape_name(&res.face.family),
            if res.face.bold { "B" } else { "" },
            if res.face.italic { "I" } else { "" },
            serial
        );
        let bbox = [
            ttf.xmin as f64 / upem * 1000.0,
            ttf.ymin as f64 / upem * 1000.0,
            ttf.xmax as f64 / upem * 1000.0,
            ttf.ymax as f64 / upem * 1000.0,
        ];
        let mut flags = 32u32;
        if res.face.italic || ttf.italic_angle != 0.0 {
            flags |= 64;
        }
        let desc = format!(
            "<< /Type /FontDescriptor /FontName /{} /Flags {} \
             /FontBBox [{:.1} {:.1} {:.1} {:.1}] \
             /ItalicAngle {:.2} \
             /Ascent {:.1} /Descent {:.1} \
             /CapHeight {:.1} /StemV 80 /FontFile2 {} 0 R >>",
            ps_name,
            flags,
            bbox[0],
            bbox[1],
            bbox[2],
            bbox[3],
            ttf.italic_angle,
            ttf.ascender as f64 / upem * 1000.0,
            ttf.descender as f64 / upem * 1000.0,
            ttf.cap_height as f64 / upem * 1000.0,
            ff_id
        );
        let desc_id = pdf.add_str(&desc);

        // Ширины глифов
        let widths: Vec<u16> = res.used_gids.iter().copied().collect();
        let mut w_parts: Vec<String> = Vec::new();
        let mut i = 0usize;
        while i < widths.len() {
            let start = widths[i];
            let mut vals: Vec<String> = vec![format!(
                "{:.1}",
                ttf.advance_units(start) as f64 / upem * 1000.0
            )];
            let mut j = i + 1;
            while j < widths.len() && widths[j] == widths[j - 1] + 1 {
                vals.push(format!(
                    "{:.1}",
                    ttf.advance_units(widths[j]) as f64 / upem * 1000.0
                ));
                j += 1;
            }
            w_parts.push(format!("{} [{}]", start, vals.join(" ")));
            i = j;
        }
        let w_arr = if w_parts.is_empty() {
            "0 [500]".to_string()
        } else {
            w_parts.join(" ")
        };
        let cid_id = pdf.add_str(&format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{} \
             /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
             /FontDescriptor {} 0 R /DW 1000 /W [{}] /CIDToGIDMap /Identity >>",
            ps_name, desc_id, w_arr
        ));

        // ToUnicode CMap
        let mut entries: Vec<String> = Vec::new();
        for gid in &widths {
            if let Some(&ch) = res.used_chars.get(gid) {
                let mut utf16: Vec<u8> = Vec::new();
                let mut units = [0u16; 2];
                for u in ch.encode_utf16(&mut units) {
                    utf16.extend_from_slice(&u.to_be_bytes());
                }
                entries.push(format!("<{:04X}> <{}>", gid, hex_upper(&utf16)));
            }
        }
        let mut sections: Vec<String> = Vec::new();
        let total = entries.len().max(1);
        let mut k = 0usize;
        while k < total {
            let end = (k + 100).min(entries.len());
            let chunk = &entries[k..end];
            sections.push(format!(
                "{} beginbfchar\n{}\nendbfchar",
                chunk.len(),
                chunk.join("\n")
            ));
            k += 100;
        }
        let tounicode = format!(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n{}\n\
             endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n",
            sections.join("\n")
        );
        let tounicode_id = pdf.add_stream(tounicode.as_bytes(), "");
        let type0 = format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /{} /Encoding /Identity-H \
             /DescendantFonts [{} 0 R] /ToUnicode {} 0 R >>",
            ps_name, cid_id, tounicode_id
        );
        Ok(pdf.add_str(&type0))
    }

    fn render(&mut self, path: &Path) -> Result<(), String> {
        self.fonts.clear();
        self.font_list.clear();
        self.alphas.clear();
        self.counter = 0;

        let mut page_contents: Vec<(&Page, String, BTreeSet<String>)> = Vec::new();
        for page in &self.report.pages {
            let (content, used_fonts) = self.render_page(page)?;
            page_contents.push((page, content, used_fonts));
        }

        let mut pdf = PdfBuilder::new();
        let mut font_objs: HashMap<String, usize> = HashMap::new();
        for (i, res) in self.font_list.iter().enumerate() {
            let oid = Self::build_font(&mut pdf, res, i + 1)?;
            font_objs.insert(res.res_name.clone(), oid);
        }

        let mut alpha_objs: Vec<(String, usize)> = Vec::new();
        for &a in &self.alphas {
            let v = a as f64 / 255.0;
            let oid = pdf.add_str(&format!(
                "<< /Type /ExtGState /ca {:.4} /CA {:.4} >>",
                v, v
            ));
            alpha_objs.push((format!("GS{}", a), oid));
        }

        let pages_id = pdf.reserve();
        let mut page_ids: Vec<usize> = Vec::new();
        for (page, content, used_fonts) in &page_contents {
            let content_bytes = zlib_compress(content.as_bytes());
            let mut cbuf: Vec<u8> =
                format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", content_bytes.len())
                    .into_bytes();
            cbuf.extend_from_slice(&content_bytes);
            cbuf.extend_from_slice(b"\nendstream");
            let content_id = pdf.add_bytes(cbuf);

            let font_res = used_fonts
                .iter()
                .filter_map(|name| font_objs.get(name).map(|oid| format!("/{} {} 0 R", name, oid)))
                .collect::<Vec<_>>()
                .join(" ");
            let gs_res = alpha_objs
                .iter()
                .map(|(name, oid)| format!("/{} {} 0 R", name, oid))
                .collect::<Vec<_>>()
                .join(" ");
            let mut res_parts: Vec<String> = vec!["/ProcSet [/PDF /Text]".to_string()];
            if !font_res.is_empty() {
                res_parts.push(format!("/Font << {} >>", font_res));
            }
            if !gs_res.is_empty() {
                res_parts.push(format!("/ExtGState << {} >>", gs_res));
            }
            let page_obj = format!(
                "<< /Type /Page /Parent {} 0 R /MediaBox [0 0 {:.3} {:.3}] \
                 /Resources << {} >> /Contents {} 0 R >>",
                pages_id,
                page.width * PT_PER_UNIT,
                page.height * PT_PER_UNIT,
                res_parts.join(" "),
                content_id
            );
            page_ids.push(pdf.add_str(&page_obj));
        }
        let kids = page_ids
            .iter()
            .map(|id| format!("{} 0 R", id))
            .collect::<Vec<_>>()
            .join(" ");
        pdf.set_str(
            pages_id,
            &format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids,
                page_ids.len()
            ),
        );
        let catalog_id = pdf.add_str(&format!("<< /Type /Catalog /Pages {} 0 R >>", pages_id));
        let stem = self
            .report
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let date = pdf_date(self.now);
        let info = format!(
            "<< /Producer (PRNX Converter) /Creator (PRNX Converter) \
             /Title <{}> /CreationDate ({}) /ModDate ({}) >>",
            pdf_unicode_hex(&stem),
            date,
            date
        );
        let info_id = pdf.add_str(&info);
        pdf.save(path, catalog_id, Some(info_id))
    }
}

/// Экспортирует отчёт в PDF.
pub fn export_pdf(report: &Report, out_path: &Path, now: &Now) -> Result<(), String> {
    let mut renderer = PDFRenderer::new(report, now);
    renderer.render(out_path)
}
