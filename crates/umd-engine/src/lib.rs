//! `umd-engine`: único punto de contacto con yt-dlp (y, en el futuro, FFmpeg/FFprobe).
//!
//! Todas las herramientas se ejecutan como procesos hijos, solo cuando se
//! necesitan, con argumentos separados (nunca a través de un shell) y con
//! posibilidad de cancelarlos terminando todo el árbol de procesos.

pub mod analyze;
pub mod args;
pub mod error;
pub mod hwaccel;
pub mod install;
pub mod process;
pub mod progress;
pub mod reveal;
pub mod tools;
pub mod transcode;
pub mod update;
pub mod url;

pub use analyze::{
    analyze, analyze_playlist, fetch_thumbnail, parse_info_json, parse_playlist_json, probe_version, PlaylistEntry,
    PlaylistInfo, MAX_PLAYLIST_ITEMS,
};
pub use args::DownloadSpec;
pub use error::EngineError;
pub use hwaccel::{detect as detect_hardware, Accel, HwSupport};
pub use update::{check_ffmpeg, check_ytdlp, is_newer, UpdateInfo};
pub use install::{default_package, install, Dependency, InstallPhase, Package, SystemTools};
pub use process::{run_download, DownloadControl, DownloadEvent, DownloadOutcome};
pub use progress::Progress;
pub use reveal::reveal_file;
pub use tools::ToolPaths;
pub use transcode::{run_transcode, TranscodeProgress, TranscodeSpec, VideoEncoder};
pub use url::{normalize_url, NormalizedUrl, Provider, UrlError, UrlKind};
