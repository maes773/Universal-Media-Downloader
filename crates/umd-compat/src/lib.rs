//! `umd-compat`: modelos multimedia independientes del proveedor.
//!
//! Este crate no sabe nada de YouTube ni de yt-dlp. Describe qué ofrece una
//! fuente ([`MediaInfo`], [`MediaFormat`]) y calcula, con [`choose`], las listas de
//! opciones en cascada (modo, contenedor, resolución, códecs e idiomas de audio; los FPS siempre son los originales) que son
//! compatibles entre sí y que el motor puede producir ([`DownloadOption`]): sin
//! transcodificar siempre que sea posible y, cuando no lo es, marcando
//! explícitamente que hay que recodificar el vídeo. Cualquier proveedor futuro solo tiene que rellenar
//! `MediaInfo`.

mod choice;
mod codec;
mod filename;
mod language;
mod model;
mod plan;
mod text;

pub use codec::{audio_codec_label, video_codec_label};
pub use model::{MediaFormat, MediaInfo, StreamKind};
pub use choice::{
    choose, container_supports_audio, container_supports_video, playlist_choices, playlist_item_choices, playlist_item_option, ChoiceList,
    Choices, DownloadMode, LanguageChoices, Level, Selection, PLAYLIST_BEST, SOURCE_CODEC,
};
pub use language::{language_label, normalize_language};
pub use filename::{numbered_stem, sanitize_file_stem, FALLBACK_STEM, MAX_STEM_CHARS};
pub use plan::{DownloadOption, OptionKind};
pub use text::{format_bytes, is_valid_format_id, is_valid_selector, sanitize_text, MAX_SELECTOR_PARTS};
