//! Экспорт PRNX в автономный HTML (точное абсолютное позиционирование в pt).

use std::fs;
use std::path::Path;

use crate::prnx_core::{
    color_css, flatten_page, Color, HAlign, Now, Report, Style, VAlign, Visual, PT_PER_UNIT,
    SIDE_BOTTOM, SIDE_LEFT, SIDE_RIGHT, SIDE_TOP,
};

fn pt(units: f64) -> String {
    format!("{:.3}pt", units * PT_PER_UNIT)
}

fn font_stack(family: &str) -> String {
    let fam = if family.trim().is_empty() { "Arial" } else { family.trim() };
    match fam.to_lowercase().as_str() {
        "times new roman" => "'Times New Roman', 'Liberation Serif', 'DejaVu Serif', Times, serif".to_string(),
        "tahoma" => "Tahoma, 'DejaVu Sans', Arial, sans-serif".to_string(),
        "microsoft sans serif" => "'Microsoft Sans Serif', 'Liberation Sans', 'DejaVu Sans', Arial, sans-serif".to_string(),
        "arial" => "Arial, 'Liberation Sans', 'DejaVu Sans', Helvetica, sans-serif".to_string(),
        "calibri" => "Calibri, Carlito, 'Liberation Sans', Arial, sans-serif".to_string(),
        "segoe ui" => "'Segoe UI', 'DejaVu Sans', Arial, sans-serif".to_string(),
        "courier new" => "'Courier New', 'Liberation Mono', 'DejaVu Sans Mono', monospace".to_string(),
        "consolas" => "Consolas, 'DejaVu Sans Mono', 'Courier New', monospace".to_string(),
        "georgia" => "Georgia, 'DejaVu Serif', serif".to_string(),
        "verdana" => "Verdana, 'DejaVu Sans', sans-serif".to_string(),
        "trebuchet ms" => "'Trebuchet MS', 'DejaVu Sans', sans-serif".to_string(),
        _ => format!("'{}', Arial, 'DejaVu Sans', sans-serif", fam),
    }
}

fn css_border_props(st: &Style) -> String {
    let mut parts: Vec<String> = Vec::new();
    if st.sides != 0 && st.border_width_pt > 0.0 && st.border_color.a > 0 {
        let dash = st.border_dash.trim().to_lowercase();
        let line_style = if dash.contains("dashdot") || dash.contains("dash") {
            "dashed"
        } else if dash.contains("dot") {
            "dotted"
        } else if dash.contains("double") {
            "double"
        } else {
            "solid"
        };
        let col = color_css(st.border_color);
        let sides: [(u8, &str); 4] = [
            (SIDE_TOP, "top"),
            (SIDE_RIGHT, "right"),
            (SIDE_BOTTOM, "bottom"),
            (SIDE_LEFT, "left"),
        ];
        for (bit, side) in sides {
            if st.sides & bit != 0 {
                parts.push(format!(
                    "border-{}:{:.3}pt {} {}",
                    side, st.border_width_pt, line_style, col
                ));
            }
        }
    }
    parts.join(";")
}

fn visual_css(v: &Visual) -> String {
    let st = &v.style;
    let mut parts: Vec<String> = vec![
        "position:absolute".to_string(),
        format!("left:{}", pt(v.x)),
        format!("top:{}", pt(v.y)),
        format!("width:{}", pt(v.w)),
        format!("height:{}", pt(v.h)),
        "box-sizing:border-box".to_string(),
    ];
    if let Some(back) = st.back {
        if back.a > 0 {
            parts.push(format!("background-color:{}", color_css(back)));
        }
    }
    let b = css_border_props(st);
    if !b.is_empty() {
        parts.push(b);
    }
    if v.text.is_some() {
        let padl = st.padding[0];
        let padt = st.padding[1];
        let padr = st.padding[2];
        let padb = st.padding[3];
        parts.push(format!(
            "padding:{} {} {} {}",
            pt(padt),
            pt(padr),
            pt(padb),
            pt(padl)
        ));
        parts.push(format!("font-family:{}", font_stack(&st.font_family)));
        parts.push(format!("font-size:{:.3}pt", st.font_size));
        if st.bold {
            parts.push("font-weight:700".to_string());
        }
        if st.italic {
            parts.push("font-style:italic".to_string());
        }
        let mut deco: Vec<&str> = Vec::new();
        if st.underline {
            deco.push("underline");
        }
        if st.strike {
            deco.push("line-through");
        }
        if !deco.is_empty() {
            parts.push(format!("text-decoration:{}", deco.join(" ")));
        }
        parts.push(format!("color:{}", color_css(st.fore)));
        parts.push("display:flex".to_string());
        parts.push("overflow:hidden".to_string());
        let va = match st.v_align {
            VAlign::Top => "flex-start",
            VAlign::Middle => "center",
            VAlign::Bottom => "flex-end",
        };
        parts.push(format!("align-items:{}", va));
        parts.push("line-height:1.16".to_string());
    }
    parts.join(";")
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn visual_html(v: &Visual) -> String {
    let css = visual_css(v);
    let text = match &v.text {
        None => return format!("<div class=\"r\" style=\"{}\"></div>", css),
        Some(t) => t,
    };
    let escaped = html_escape(text);
    let align = match v.style.h_align {
        HAlign::Left => "left",
        HAlign::Center => "center",
        HAlign::Right => "right",
    };
    let ws = if v.style.wrap { "pre-wrap" } else { "pre" };
    let inner = format!(
        "<span style=\"display:block;width:100%;text-align:{};white-space:{};overflow-wrap:break-word;word-break:normal\">{}</span>",
        align, ws, escaped
    );
    format!("<div class=\"t\" style=\"{}\">{}</div>", css, inner)
}

const CSS_TEMPLATE: &str = r#"  html, body { margin:0; padding:0; }
  body { background:#4b4f56; font-family:Arial, sans-serif; }
  .toolbar { position:sticky; top:0; z-index:1000; display:flex; gap:12px; align-items:center;
             justify-content:center; padding:10px 16px; background:#2f3338; color:#dfe3e8;
             box-shadow:0 2px 8px rgba(0,0,0,.35); }
  .toolbar button { background:#2f7de1; color:#fff; border:0; border-radius:5px; padding:8px 16px;
                    font-size:14px; cursor:pointer; }
  .toolbar button:hover { background:#4a93ee; }
  .toolbar span { font-size:13px; color:#aeb5bd; }
  .pages { padding:20px 12px 40px; }
  .page { position:relative; overflow:hidden; margin:0 auto 20px; background:#fff;
          box-shadow:0 3px 16px rgba(0,0,0,.45); }
  .t, .r { position:absolute; box-sizing:border-box; }
  @media print {
    @page { size:%PAGE_SIZE%; margin:0; }
    html, body { background:#fff !important; -webkit-print-color-adjust:exact; print-color-adjust:exact; }
    .toolbar { display:none !important; }
    .pages { padding:0 !important; }
    .page { margin:0 !important; box-shadow:none !important; page-break-after:always; break-after:page; }
    .page:last-child { page-break-after:auto; break-after:auto; }
  }
"#;

/// Экспортирует отчёт в автономный HTML-файл.
pub fn export_html(report: &Report, out_path: &Path, now: &Now) -> Result<(), String> {
    let mut pages_html: Vec<String> = Vec::new();
    for page in &report.pages {
        let visuals = flatten_page(page, report, now);
        let items = visuals.iter().map(visual_html).collect::<Vec<_>>().join("\n");
        pages_html.push(format!(
            "<div class=\"page\" style=\"width:{};height:{};background-color:{}\">\n{}\n</div>",
            pt(page.width),
            pt(page.height),
            color_css(page.background),
            items
        ));
    }
    let first = &report.pages[0];
    let page_size_css = format!("{} {}", pt(first.width), pt(first.height));
    let style = CSS_TEMPLATE.replace("%PAGE_SIZE%", &page_size_css);
    let title = html_escape(
        &report
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
    );
    let doc = format!(
        "<!DOCTYPE html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>\n{style}</style>\n</head>\n<body>\n<div class=\"toolbar\">\n  <button onclick=\"window.print()\">Печать / Сохранить как PDF</button>\n  <span>Страниц: {pages}</span>\n</div>\n<div class=\"pages\">\n{pages_html}\n</div>\n</body>\n</html>\n",
        title = title,
        style = style,
        pages = report.pages.len(),
        pages_html = pages_html.join("\n"),
    );
    fs::write(out_path, doc.as_bytes())
        .map_err(|e| format!("Не удалось записать HTML {}: {}", out_path.display(), e))
}

/// Не используется, но полезно для тестов/экспорта палитры.
#[allow(dead_code)]
pub fn _color_css(c: Color) -> String {
    color_css(c)
}
