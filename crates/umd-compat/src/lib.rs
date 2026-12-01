//! `umd-compat`: modelos multimedia independientes del proveedor.
//!
//! Este crate no sabe nada de YouTube ni de yt-dlp. Describe qué ofrece una
//! fuente ([`MediaInfo`], [`MediaFormat`]) y calcula, con [`choose`], las listas de
//! opciones en cascada (modo, contenedor, resolución, FPS, códecs) que son
//! compatibles entre sí y que el motor puede producir sin transcodificar
//! ([`DownloadOption`]). Cualquier proveedor futuro solo tiene que rellenar
//! `MediaInfo`.

mod choice;
mod codec;
mod model;
mod plan;
mod text;

pub use codec::{audio_codec_label, video_codec_label};
pub use model::{MediaFormat, MediaInfo, StreamKind};
pub use choice::{
    choose, container_supports_audio, container_supports_video, ChoiceList, Choices, DownloadMode, Level, Selection,
};
pub use plan::{DownloadOption, OptionKind};
pub use text::{format_bytes, is_valid_format_id, is_valid_selector, sanitize_text};
