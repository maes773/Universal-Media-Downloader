//! `umd-storage`: dónde viven los datos de UMD y cómo se guardan los ajustes.
//!
//! Para la v0.0.1 los ajustes son un archivo de texto `clave=valor`
//! (no hace falta una base de datos todavía). Todo vive junto al
//! ejecutable para que la carpeta sea portable.

mod paths;
mod settings;

pub use paths::AppPaths;
pub use settings::{DefaultMode, LoadedSettings, Settings, Theme, MAX_CONCURRENT_LIMIT};
