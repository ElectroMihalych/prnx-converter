//! PRNX Converter — библиотека конвертера отчётов DevExpress PRNX.
//!
//! Модули:
//! - [`prnx_core`] — разбор PRNX, стили, шрифты, текстовые метрики;
//! - [`prnx_pdf`] — экспорт PDF (встраиваемые TrueType-шрифты);
//! - [`prnx_html`] — экспорт автономного HTML;
//! - [`prnx_office`] — экспорт XLSX, DOCX, CSV, TXT;
//! - [`converter`] — общая логика конвертации файлов и разбора форматов;
//! - [`gui`] — графический интерфейс (egui/eframe).

pub mod converter;
pub mod gui;
pub mod prnx_core;
pub mod prnx_html;
pub mod prnx_office;
pub mod prnx_pdf;

pub const APP_VERSION: &str = "1.0";
