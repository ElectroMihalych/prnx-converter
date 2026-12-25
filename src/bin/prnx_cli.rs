//! Командная строка PRNX Конвертера.
//!
//! Примеры:
//!   prnx-cli report.prnx
//!   prnx-cli report.prnx -f pdf,html,docx,xlsx
//!   prnx-cli *.prnx -f all -o out
//!   prnx-cli --gui

use std::path::PathBuf;
use std::time::Instant;

use prnx_converter::converter::{convert_file, parse_formats, ALL_FORMATS, FORMATS};
use prnx_converter::prnx_core::Now;
use prnx_converter::APP_VERSION;

fn print_help() {
    print!(
        "Конвертер отчётов DevExpress PRNX (.prnx) в PDF, HTML, DOCX, XLSX, CSV, TXT.\n\
\n\
Использование:\n\
  prnx-cli [параметры] файлы.prnx ...\n\
\n\
Параметры:\n\
  -f, --formats ФОРМАТЫ   Форматы через запятую: pdf,html,docx,xlsx,csv,txt или all\n\
                          (по умолчанию pdf)\n\
  -o, --outdir ПАПКА      Каталог для результатов (по умолчанию — рядом с исходным файлом)\n\
  -q, --quiet             Не выводить подробности\n\
  --gui                   Открыть графический интерфейс\n\
  --list-formats          Показать доступные форматы и выйти\n\
  --version               Показать версию и выйти\n\
  -h, --help              Показать эту справку и выйти\n\
\n\
Примеры:\n\
  prnx-cli report.prnx\n\
  prnx-cli report.prnx -f pdf,html,docx,xlsx\n\
  prnx-cli *.prnx -f all -o converted\n\
  prnx-cli --gui\n"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut inputs: Vec<String> = Vec::new();
    let mut formats_arg: Option<String> = None;
    let mut outdir_arg: Option<String> = None;
    let mut quiet = false;
    let mut gui = false;
    let mut list_formats = false;
    let mut show_version = false;
    let mut show_help = false;
    let mut end_opts = false;

    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if end_opts || !a.starts_with('-') || a == "-" {
            inputs.push(a.clone());
            i += 1;
            continue;
        }
        match a.as_str() {
            "--" => {
                end_opts = true;
                i += 1;
            }
            "-h" | "--help" => {
                show_help = true;
                i += 1;
            }
            "--version" => {
                show_version = true;
                i += 1;
            }
            "--list-formats" => {
                list_formats = true;
                i += 1;
            }
            "-q" | "--quiet" => {
                quiet = true;
                i += 1;
            }
            "--gui" => {
                gui = true;
                i += 1;
            }
            "-f" | "--formats" => {
                if i + 1 >= args.len() {
                    eprintln!("Ошибка: параметру {} требуется значение.", a);
                    std::process::exit(2);
                }
                formats_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "-o" | "--outdir" => {
                if i + 1 >= args.len() {
                    eprintln!("Ошибка: параметру {} требуется значение.", a);
                    std::process::exit(2);
                }
                outdir_arg = Some(args[i + 1].clone());
                i += 2;
            }
            _ => {
                if let Some(v) = a.strip_prefix("--formats=") {
                    formats_arg = Some(v.to_string());
                    i += 1;
                } else if let Some(v) = a.strip_prefix("--outdir=") {
                    outdir_arg = Some(v.to_string());
                    i += 1;
                } else if let Some(v) = a.strip_prefix("-f") {
                    if !v.is_empty() {
                        formats_arg = Some(v.to_string());
                        i += 1;
                    } else {
                        eprintln!("Ошибка: неизвестный параметр {}. Используйте --help.", a);
                        std::process::exit(2);
                    }
                } else if let Some(v) = a.strip_prefix("-o") {
                    if !v.is_empty() {
                        outdir_arg = Some(v.to_string());
                        i += 1;
                    } else {
                        eprintln!("Ошибка: неизвестный параметр {}. Используйте --help.", a);
                        std::process::exit(2);
                    }
                } else {
                    eprintln!("Ошибка: неизвестный параметр {}. Используйте --help.", a);
                    std::process::exit(2);
                }
            }
        }
    }

    if show_help {
        print_help();
        return;
    }
    if show_version {
        println!("PRNX Converter {}", APP_VERSION);
        return;
    }
    if list_formats {
        for f in FORMATS.iter() {
            println!("  {:5} — {}", f.key, f.desc);
        }
        return;
    }
    if gui || (inputs.is_empty() && args.is_empty()) {
        if let Err(e) = prnx_converter::gui::run_gui(inputs) {
            eprintln!("Не удалось запустить графический интерфейс: {}", e);
            eprintln!("Запустите с параметрами, например: prnx-cli file.prnx -f pdf");
            std::process::exit(1);
        }
        return;
    }
    if inputs.is_empty() {
        print_help();
        std::process::exit(2);
    }

    let formats = match parse_formats(formats_arg.as_deref().unwrap_or("pdf")) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("Ошибка: {}", e);
            std::process::exit(2);
        }
    };
    let out_dir: Option<PathBuf> = outdir_arg.map(PathBuf::from);
    let mut total_ok = 0usize;
    let mut total_err = 0usize;
    let t0 = Instant::now();

    for inp in &inputs {
        let p = PathBuf::from(inp);
        if !quiet {
            println!("\nФайл: {}", p.display());
        }
        let mut log = |msg: &str| {
            if !quiet {
                println!("{}", msg);
            }
        };
        match convert_file(&p, &formats, out_dir.as_deref(), &Now::local(), &mut log) {
            Ok((created, errors)) => {
                total_ok += created.len();
                total_err += errors.len();
            }
            Err(e) => {
                total_err += 1;
                let name = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| p.to_string_lossy().to_string());
                eprintln!("  [ОШИБКА] {}: {}", name, e);
            }
        }
    }
    if !quiet {
        println!(
            "\nГотово за {:.2} с. Создано файлов: {}. Ошибок: {}.",
            t0.elapsed().as_secs_f64(),
            total_ok,
            total_err
        );
    }
    if total_err > 0 {
        std::process::exit(1);
    }
    let _ = ALL_FORMATS;
}
