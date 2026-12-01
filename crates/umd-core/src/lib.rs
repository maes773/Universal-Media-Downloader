//! `umd-core`: lo único con lo que habla la interfaz.
//!
//! Coordina el motor (`umd-engine`), los ajustes (`umd-storage`) y los
//! modelos (`umd-compat`). Todo el trabajo pesado corre en hilos propios;
//! la interfaz recibe los cambios como [`CoreEvent`].

pub mod fmt;
mod service;

pub use service::{
    Analysis, Core, CoreEvent, JobId, JobSnapshot, JobState, ToolStatus,
};
// Reexportados para que la interfaz no dependa directamente de otros crates.
pub use umd_compat::{
    ChoiceList, Choices, DownloadMode, DownloadOption, Level, MediaInfo, OptionKind, Selection,
};
pub use umd_storage::{AppPaths, DefaultMode, Settings, Theme, MAX_CONCURRENT_LIMIT};
