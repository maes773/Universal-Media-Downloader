//! `umd-core`: lo único con lo que habla la interfaz.
//!
//! Coordina el motor (`umd-engine`), los ajustes (`umd-storage`) y los
//! modelos (`umd-compat`). Todo el trabajo pesado corre en hilos propios;
//! la interfaz recibe los cambios como [`CoreEvent`].

pub mod fmt;
mod service;

pub use service::{
    Analysis, Analyzed, Core, CoreEvent, JobId, JobSnapshot, JobState, OutputCheck, PlaylistAnalysis, PlaylistPick, PlaylistProgress,
    ToolStatus,
};
// Reexportados para que la interfaz no dependa directamente de otros crates.
pub use umd_compat::{
    playlist_choices, playlist_item_choices, ChoiceList, Choices, DownloadMode, DownloadOption, LanguageChoices, Level, MediaInfo, OptionKind,
    Selection, PLAYLIST_BEST,
};
pub use umd_engine::{
    Accel, Dependency, HwSupport, InstallPhase, PlaylistEntry, PlaylistInfo, UpdateInfo, MAX_PLAYLIST_ITEMS,
};
pub use umd_storage::{AppPaths, DefaultMode, Settings, Theme, MAX_CONCURRENT_LIMIT};
