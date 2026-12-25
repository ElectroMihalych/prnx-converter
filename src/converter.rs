//! Общая логика конвертации: список форматов, разбор `-f`, `convert_file`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::prnx_core::{load_prnx, Now};
use crate::prnx_html::export_html;
use crate::prnx_office::{export_csv, export_docx, export_txt, export_xlsx};
use crate::prnx_pdf::export_pdf;

#[derive(Clone, Copy, Debug)]
pub struct FormatInfo {
    pub key: &'static str,
    pub ext: &'static str,
    pub desc: &'static str,
}

pub const ALL_FORMATS: [&str; 6] = ["pdf", "html", "docx", "xlsx", "csv", "txt"];

pub const FORMATS: [FormatInfo; 6] = [
    FormatInfo {
        key: "pdf",
        ext: ".pdf",
        desc: "PDF (встраиваемые шрифты, точная вёрстка)",
    },
    FormatInfo {
        key: "html",
        ext: ".html",
        desc: "HTML (автономный файл, точная вёрстка)",
    },
    FormatInfo {
        key: "docx",
        ext: ".docx",
        desc: "Word (фиксированная вёрстка на странице)",
    },
    FormatInfo {
        key: "xlsx",
        ext: ".xlsx",
        desc: "Excel (сетка с объединением ячеек и стилями)",
    },
    FormatInfo {
        key: "csv",
        ext: ".csv",
        desc: "CSV (таблицы, разделитель «;», UTF-8 BOM)",
    },
    FormatInfo {
        key: "txt",
        ext: ".txt",
        desc: "TXT (текст в порядке строк)",
    },
];

/// Разбирает строку форматов: `pdf,html`, `all` и т.п.
pub fn parse_formats(value: &str) -> Result<Vec<String>, String> {
    let raw = value.trim();
    let val = if raw.is_empty() { "pdf".to_string() } else { raw.to_lowercase() };
    if matches!(val.as_str(), "all" | "*" | "все") {
        return Ok(ALL_FORMATS.iter().map(|s| s.to_string()).collect());
    }
    let normalized = val.replace(';', ",").replace(' ', ",");
    let mut res: Vec<String> = Vec::new();
    for tok in normalized.split(',') {
        let tok = tok.trim().trim_start_matches('.');
        if tok.is_empty() {
            continue;
        }
        let alias = match tok {
            "word" => "docx",
            "excel" => "xlsx",
            "htm" => "html",
            "text" => "txt",
            other => other,
        };
        if !FORMATS.iter().any(|f| f.key == alias) {
            return Err(format!(
                "Неизвестный формат «{}». Доступны: {} (или all).",
                tok,
                ALL_FORMATS.join(", ")
            ));
        }
        if !res.iter().any(|x| x == alias) {
            res.push(alias.to_string());
        }
    }
    if res.is_empty() {
        return Err("Не указан ни один формат.".to_string());
    }
    Ok(res)
}

fn human_size(size: u64) -> String {
    if size < 1024 * 1024 {
        format!("{:.0} КБ", size as f64 / 1024.0)
    } else {
        format!("{:.2} МБ", size as f64 / 1024.0 / 1024.0)
    }
}

/// Конвертирует один `.prnx` в указанные форматы.
///
/// Возвращает `(список созданных файлов, список ошибок по форматам)`.
/// Ошибки чтения исходного файла и разбора PRNX возвращаются как `Err`.
pub fn convert_file<F: FnMut(&str)>(
    src: &Path,
    formats: &[String],
    out_dir: Option<&Path>,
    now: &Now,
    mut log: F,
) -> Result<(Vec<PathBuf>, Vec<(String, String)>), String> {
    if !src.is_file() {
        return Err(format!("Файл не найден: {}", src.display()));
    }
    for f in formats {
        if !FORMATS.iter().any(|fi| fi.key == f) {
            return Err(format!("Неизвестный формат: {}", f));
        }
    }

    let report = load_prnx(src).map_err(|e| e.to_string())?;
    let target_dir: PathBuf = match out_dir {
        Some(d) => d.to_path_buf(),
        None => src
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("Не удалось создать папку {}: {}", target_dir.display(), e))?;

    let stem = src
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "document".to_string());

    let mut created: Vec<PathBuf> = Vec::new();
    let mut errors: Vec<(String, String)> = Vec::new();

    for fmt in formats {
        let info = match FORMATS.iter().find(|fi| fi.key == fmt.as_str()) {
            Some(i) => i,
            None => continue,
        };
        let out_path = target_dir.join(format!("{}{}", stem, info.ext));
        let res = match fmt.as_str() {
            "pdf" => export_pdf(&report, &out_path, now),
            "html" => export_html(&report, &out_path, now),
            "docx" => export_docx(&report, &out_path, now),
            "xlsx" => export_xlsx(&report, &out_path, now),
            "csv" => export_csv(&report, &out_path, now),
            "txt" => export_txt(&report, &out_path, now),
            _ => Err(format!("Неизвестный формат: {}", fmt)),
        };
        match res {
            Ok(()) => {
                let size_s = match fs::metadata(&out_path) {
                    Ok(m) => human_size(m.len()),
                    Err(_) => String::new(),
                };
                log(&format!(
                    "  [OK] {:4} -> {}{}",
                    fmt.to_uppercase(),
                    out_path.display(),
                    if size_s.is_empty() { String::new() } else { format!(" ({})", size_s) }
                ));
                created.push(out_path);
            }
            Err(msg) => {
                log(&format!("  [ОШИБКА] {}: {}", fmt.to_uppercase(), msg));
                errors.push((fmt.clone(), msg));
            }
        }
    }
    Ok((created, errors))
}
