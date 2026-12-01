//! `umd-engine`: único punto de contacto con yt-dlp (y, en el futuro, FFmpeg/FFprobe).
//!
//! Todas las herramientas se ejecutan como procesos hijos, solo cuando se
//! necesitan, con argumentos separados (nunca a través de un shell) y con
//! posibilidad de cancelarlos terminando todo el árbol de procesos.

pub mod analyze;
pub mod args;
pub mod error;
pub mod process;
pub mod progress;
pub mod tools;
pub mod url;

pub use analyze::{analyze, fetch_thumbnail, parse_info_json, probe_version};
pub use args::DownloadSpec;
pub use error::EngineError;
pub use process::{run_download, DownloadControl, DownloadEvent, DownloadOutcome};
pub use progress::Progress;
pub use tools::ToolPaths;
pub use url::{normalize_youtube_url, NormalizedUrl, UrlError};
