//! Descripción de una descarga concreta y ayudantes de presentación.
//!
//! Regla de la v0.0.1: solo se produce lo que yt-dlp puede entregar sin
//! recodificar: un formato original, o pistas originales combinadas o
//! remuxadas a otro contenedor con FFmpeg. Nada de conversión de códecs.

use crate::model::{MediaFormat, StreamKind};
use crate::text::format_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionKind {
    /// Vídeo con audio (combinado por la fuente o por nosotros).
    VideoWithAudio,
    /// Solo vídeo: la fuente no ofrece ninguna pista de audio.
    VideoOnly,
    /// Solo audio.
    AudioOnly,
}

/// Una opción de descarga que el motor puede producir realmente.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadOption {
    pub kind: OptionKind,
    /// Resumen en una línea: resolución, FPS, códecs y contenedor.
    pub label: String,
    /// Detalle técnico: formatos de origen, bitrate, tamaño y proceso.
    pub detail: String,
    /// Advertencia que el usuario debe ver, si la hay.
    pub warning: Option<String>,
    pub video_format_id: Option<String>,
    pub audio_format_id: Option<String>,
    /// Selector que se pasa al motor (`137+140`, `18`, `251`).
    pub format_selector: String,
    /// Contenedor del archivo final.
    pub output_container: String,
    /// `true` si hay que combinar dos pistas con FFmpeg.
    pub needs_merge: bool,
    /// `true` si un único archivo original se pasa a otro contenedor con FFmpeg (sin recodificar).
    pub needs_remux: bool,
    /// Códec de vídeo de destino (`H.264`, `H.265`) si hay que **recodificar** el vídeo con FFmpeg.
    /// En ese caso las pistas se descargan y combinan en un archivo temporal que se recodifica después.
    pub recode_video: Option<String>,
    /// Se combinan varias pistas de audio (varios idiomas): yt-dlp necesita `--audio-multistreams`.
    pub multi_audio: bool,
    pub height: Option<u32>,
    pub estimated_size: Option<u64>,
}

pub(crate) fn bitrate_key(f: &MediaFormat) -> u32 {
    f.bitrate_kbps.map(|b| (b * 10.0) as u32).unwrap_or(0)
}

pub(crate) fn fps_key(f: &MediaFormat) -> u32 {
    f.fps.map(|v| v.round() as u32).unwrap_or(0)
}

pub(crate) fn resolution_label(f: &MediaFormat) -> String {
    match f.height {
        Some(h) if h > 0 => format!("{h}p"),
        Some(_) => "Calidad estándar".to_string(),
        None if f.kind == StreamKind::Muxed => "Calidad estándar".to_string(),
        None => "Vídeo".to_string(),
    }
}

pub(crate) fn fps_label(f: &MediaFormat) -> Option<String> {
    f.fps.map(|v| {
        if (v - v.round()).abs() < 0.05 {
            format!("{} fps", v.round() as u32)
        } else {
            format!("{v:.2} fps")
        }
    })
}

pub(crate) fn kbps_label(f: &MediaFormat) -> Option<String> {
    f.bitrate_kbps.map(|b| {
        if b >= 1000.0 {
            format!("{:.1} Mbps", b / 1000.0)
        } else {
            format!("{} kbps", b.round() as u32)
        }
    })
}

pub(crate) fn size_label(size: Option<u64>, estimate: bool) -> Option<String> {
    size.map(|s| {
        if estimate {
            format!("≈ {}", format_bytes(s))
        } else {
            format_bytes(s)
        }
    })
}

pub(crate) fn join(parts: Vec<Option<String>>, sep: &str) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(sep)
}

/// Descripción corta de un formato de origen para el detalle técnico.
pub(crate) fn source_label(f: &MediaFormat, what: &str) -> String {
    let codec = match f.kind {
        StreamKind::Audio => f.acodec.clone(),
        _ => f.vcodec.clone(),
    };
    let inner = join(
        vec![Some(f.container.clone()), codec, kbps_label(f)],
        ", ",
    );
    format!("{what} {} ({inner})", f.id)
}

impl DownloadOption {
    /// `true` si la opción necesita FFmpeg (combinar pistas, cambiar de contenedor o recodificar).
    pub fn needs_ffmpeg(&self) -> bool {
        self.needs_merge || self.needs_remux || self.recode_video.is_some()
    }
}
