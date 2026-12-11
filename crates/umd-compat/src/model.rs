//! Modelos de datos multimedia, independientes de la fuente.

/// Tipo de pista que representa un formato.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Solo vídeo (sin audio).
    Video,
    /// Solo audio.
    Audio,
    /// Vídeo y audio ya combinados en un único archivo por la fuente.
    Muxed,
}

/// Un formato concreto que ofrece la fuente.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaFormat {
    /// Identificador del formato dentro de la fuente (dato no confiable).
    pub id: String,
    pub kind: StreamKind,
    /// Contenedor/extensión original (`mp4`, `webm`, `m4a`...).
    pub container: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
    /// Códec de vídeo tal y como lo declara la fuente (`avc1.640028`).
    pub vcodec: Option<String>,
    /// Códec de audio tal y como lo declara la fuente (`mp4a.40.2`).
    pub acodec: Option<String>,
    pub bitrate_kbps: Option<f32>,
    /// Idioma de la pista de audio, normalizado (`es`, `en-US`), si la fuente lo indica.
    pub language: Option<String>,
    /// La fuente marca esta pista como el audio original / por defecto.
    pub audio_default: bool,
    pub filesize: Option<u64>,
    /// `true` si `filesize` es una estimación y no el tamaño exacto.
    pub filesize_is_estimate: bool,
}

/// Información de un contenido analizado.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    /// Nombre del proveedor (`youtube`).
    pub provider: String,
    /// Identificador del contenido dentro del proveedor.
    pub id: String,
    /// URL canónica de origen.
    pub source_url: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration_secs: Option<u64>,
    pub thumbnail_url: Option<String>,
    pub formats: Vec<MediaFormat>,
}
