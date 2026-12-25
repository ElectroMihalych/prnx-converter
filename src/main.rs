//! Графический запуск PRNX Конвертера (Windows exe без консольного окна).
//!
//! Можно перетащить на exe файлы `.prnx` — они сразу попадут в список.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::Path;

fn main() {
    let mut prefill: Vec<String> = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg == "--gui" || arg == "-h" || arg == "--help" || arg == "--version" {
            continue;
        }
        if Path::new(&arg).is_file() {
            prefill.push(arg);
        }
    }
    if let Err(e) = prnx_converter::gui::run_gui(prefill) {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("PRNX Конвертер")
            .set_description(format!("Не удалось запустить графический интерфейс: {}", e))
            .show();
        std::process::exit(1);
    }
}
