//! Análisis de contenido con `yt-dlp --dump-single-json`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use umd_compat::{sanitize_text, MediaFormat, MediaInfo, StreamKind};

use crate::args::{analyze_args, playlist_args, thumbnail_args};
use crate::error::{classify_failure, EngineError};
use crate::process::run_capture;
use crate::tools::ToolPaths;
use crate::url::{NormalizedUrl, UrlKind};

const ANALYZE_TIMEOUT: Duration = Duration::from_secs(120);
const PLAYLIST_TIMEOUT: Duration = Duration::from_secs(180);
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(60);

/// Máximo de vídeos que se leen de una lista (el resto se ignora y se avisa).
pub const MAX_PLAYLIST_ITEMS: u32 = 200;
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

fn stderr_lines(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(String::from)
        .collect()
}

/// Analiza una URL ya validada y devuelve el contenido en el modelo genérico.
/// Bloquea hasta terminar (llamar desde un hilo de trabajo).
pub fn analyze(tools: &ToolPaths, cache_dir: &Path, url: &NormalizedUrl) -> Result<MediaInfo, EngineError> {
    if url.kind() != UrlKind::Video {
        return Err(EngineError::InvalidArgument("se esperaba la URL de un vídeo".to_string()));
    }
    let program = tools.require_yt_dlp()?;
    let args = analyze_args(cache_dir, url.as_str());
    let captured = run_capture(program, &args, ANALYZE_TIMEOUT)?;
    if !captured.success {
        return Err(EngineError::Failed(classify_failure(&stderr_lines(&captured.stderr))));
    }
    parse_info_json(&String::from_utf8_lossy(&captured.stdout), url.as_str(), url.provider().id())
}

/// Un vídeo de una lista de reproducción (solo lo que da la lista, sin formatos).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistEntry {
    /// Identificador de YouTube (11 caracteres, ya validado).
    pub id: String,
    pub title: String,
    pub duration_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistInfo {
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    /// Solo vídeos disponibles, en el orden de la lista.
    pub entries: Vec<PlaylistEntry>,
    /// Vídeos privados, eliminados o no válidos que se han omitido.
    pub unavailable: usize,
    /// La lista tiene más vídeos de los que se leen (`MAX_PLAYLIST_ITEMS`).
    pub truncated: bool,
}

/// Analiza una lista de reproducción de YouTube (solo títulos; cada vídeo se analiza al descargarlo).
pub fn analyze_playlist(tools: &ToolPaths, cache_dir: &Path, url: &NormalizedUrl) -> Result<PlaylistInfo, EngineError> {
    if url.kind() != UrlKind::Playlist {
        return Err(EngineError::InvalidArgument("se esperaba la URL de una lista".to_string()));
    }
    let program = tools.require_yt_dlp()?;
    let args = playlist_args(cache_dir, url.as_str(), MAX_PLAYLIST_ITEMS);
    let captured = run_capture(program, &args, PLAYLIST_TIMEOUT)?;
    if !captured.success {
        return Err(EngineError::Failed(classify_failure(&stderr_lines(&captured.stderr))));
    }
    parse_playlist_json(&String::from_utf8_lossy(&captured.stdout), url.id())
}

/// Convierte la salida de `--flat-playlist --dump-single-json`. Todo texto se sanea.
pub fn parse_playlist_json(json: &str, list_id: &str) -> Result<PlaylistInfo, EngineError> {
    let root: Value = serde_json::from_str(json).map_err(|e| EngineError::Parse(e.to_string()))?;
    let raw = root
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| EngineError::Parse("la respuesta no es una lista de reproducción".to_string()))?;
    let mut entries = Vec::new();
    let mut unavailable = 0usize;
    for e in raw {
        // Las entradas «[Private video]» / «[Deleted video]» no se pueden descargar.
        let id = str_field(e, "id").filter(|id| NormalizedUrl::youtube_video(id).is_some());
        let title = str_field(e, "title").map(|t| sanitize_text(t, 300)).filter(|t| !t.is_empty());
        let hidden = title.as_deref().is_some_and(|t| t == "[Private video]" || t == "[Deleted video]");
        match (id, hidden) {
            (Some(id), false) => entries.push(PlaylistEntry {
                id: id.to_string(),
                title: title.unwrap_or_else(|| "Sin título".to_string()),
                duration_secs: e
                    .get("duration")
                    .and_then(Value::as_f64)
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .map(|d| d as u64),
            }),
            _ => unavailable += 1,
        }
    }
    if entries.is_empty() {
        return Err(EngineError::Parse(
            "la lista no tiene vídeos disponibles (puede ser privada o estar vacía)".to_string(),
        ));
    }
    let total = root.get("playlist_count").and_then(Value::as_u64);
    let truncated = match total {
        Some(t) => t as usize > raw.len(),
        None => raw.len() >= MAX_PLAYLIST_ITEMS as usize,
    };
    let id = str_field(&root, "id")
        .filter(|id| !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(list_id)
        .to_string();
    Ok(PlaylistInfo {
        id,
        title: str_field(&root, "title")
            .map(|t| sanitize_text(t, 150))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Lista de reproducción".to_string()),
        uploader: str_field(&root, "channel")
            .or_else(|| str_field(&root, "uploader"))
            .map(|u| sanitize_text(u, 150))
            .filter(|u| !u.is_empty()),
        entries,
        unavailable,
        truncated,
    })
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// Códec declarado, descartando el valor `none` de yt-dlp.
fn codec_field(v: &Value, key: &str) -> Option<String> {
    str_field(v, key)
        .filter(|s| !s.is_empty() && *s != "none")
        .map(|s| sanitize_text(s, 40))
}

fn u32_field(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn parse_format(f: &Value) -> Option<MediaFormat> {
    let id = str_field(f, "format_id")?.to_string();
    let container = sanitize_text(str_field(f, "ext")?, 10).to_ascii_lowercase();
    // Los «formatos» de tipo storyboard (mhtml) no son vídeo ni audio.
    if container == "mhtml" || str_field(f, "protocol") == Some("mhtml") {
        return None;
    }
    let vcodec = codec_field(f, "vcodec");
    let acodec = codec_field(f, "acodec");
    let kind = match (&vcodec, &acodec) {
        (Some(_), Some(_)) => StreamKind::Muxed,
        (Some(_), None) => StreamKind::Video,
        (None, Some(_)) => StreamKind::Audio,
        // Sin ningún códec declarado (ni siquiera `none`): la fuente no lo informa, como pasa con
        // los `hd`/`sd` de Facebook. Si el contenedor es de vídeo se trata como un combinado opaco;
        // `none` explícito en ambos (storyboards, etc.) sigue descartándose.
        (None, None) => {
            let undeclared = str_field(f, "vcodec").is_none() && str_field(f, "acodec").is_none();
            if undeclared && matches!(container.as_str(), "mp4" | "webm" | "mkv" | "avi" | "mov" | "flv") {
                StreamKind::Muxed
            } else {
                return None;
            }
        }
    };
    let bitrate_kbps = f.get("tbr").and_then(Value::as_f64).or_else(|| {
        let abr = f.get("abr").and_then(Value::as_f64);
        let vbr = f.get("vbr").and_then(Value::as_f64);
        match (abr, vbr) {
            (None, None) => None,
            (a, v) => Some(a.unwrap_or(0.0) + v.unwrap_or(0.0)),
        }
    });
    // Idioma de la pista (solo tiene sentido en audio) y si la fuente la marca como original.
    let language = str_field(f, "language").and_then(umd_compat::normalize_language);
    let audio_default = f.get("language_preference").and_then(Value::as_f64).is_some_and(|p| p > 0.0);
    let exact = f.get("filesize").and_then(Value::as_u64);
    let approx = f.get("filesize_approx").and_then(Value::as_f64).map(|v| v as u64);
    Some(MediaFormat {
        id,
        kind,
        container,
        width: u32_field(f, "width"),
        height: u32_field(f, "height"),
        fps: f.get("fps").and_then(Value::as_f64).map(|v| v as f32),
        vcodec,
        acodec,
        bitrate_kbps: bitrate_kbps.map(|b| b as f32),
        language,
        audio_default,
        filesize: exact.or(approx),
        filesize_is_estimate: exact.is_none() && approx.is_some(),
    })
}

/// Convierte la salida JSON de yt-dlp en el modelo genérico. Todo texto
/// recibido (título, canal...) se sanea porque procede de Internet.
pub fn parse_info_json(json: &str, source_url: &str, provider: &str) -> Result<MediaInfo, EngineError> {
    let root: Value = serde_json::from_str(json).map_err(|e| EngineError::Parse(e.to_string()))?;
    // Publicaciones con varios vídeos: no hay un único vídeo que analizar.
    if str_field(&root, "_type") == Some("playlist") {
        return Err(EngineError::Parse(
            "el enlace contiene varios vídeos; abre uno de ellos y pega su enlace".to_string(),
        ));
    }
    let id = str_field(&root, "id")
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 32
                && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        .ok_or_else(|| EngineError::Parse("identificador de vídeo ausente o no válido".to_string()))?
        .to_string();

    let title = str_field(&root, "title")
        .map(|t| sanitize_text(t, 300))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Sin título".to_string());
    let uploader = str_field(&root, "channel")
        .or_else(|| str_field(&root, "uploader"))
        .map(|u| sanitize_text(u, 150))
        .filter(|u| !u.is_empty());
    let duration_secs = root
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .map(|d| d as u64);
    let thumbnail_url = str_field(&root, "thumbnail").map(String::from);

    let formats: Vec<MediaFormat> = root
        .get("formats")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse_format).collect())
        .unwrap_or_default();

    Ok(MediaInfo {
        provider: provider.to_string(),
        id,
        source_url: source_url.to_string(),
        title,
        uploader,
        duration_secs,
        thumbnail_url,
        formats,
    })
}

/// Descarga la miniatura como JPG en `thumbs_dir`. Es opcional: devuelve
/// `None` si falta FFmpeg (necesario para convertirla) o algo falla.
pub fn fetch_thumbnail(
    tools: &ToolPaths,
    cache_dir: &Path,
    thumbs_dir: &Path,
    url: &NormalizedUrl,
    video_id: &str,
) -> Option<PathBuf> {
    let program = tools.yt_dlp.as_deref()?;
    let ffmpeg_dir = tools.ffmpeg_dir()?;
    std::fs::create_dir_all(thumbs_dir).ok()?;
    let args = thumbnail_args(cache_dir, thumbs_dir, ffmpeg_dir, url.as_str());
    let captured = run_capture(program, &args, THUMBNAIL_TIMEOUT).ok()?;
    if !captured.success {
        return None;
    }
    let path = thumbs_dir.join(format!("{video_id}.jpg"));
    path.is_file().then_some(path)
}

/// Versión de una herramienta (primera línea de `--version`), si responde.
pub fn probe_version(program: &Path, version_flag: &str) -> Option<String> {
    let args = [std::ffi::OsString::from(version_flag)];
    let captured = run_capture(program, &args, VERSION_TIMEOUT).ok()?;
    if !captured.success {
        return None;
    }
    let text = String::from_utf8_lossy(&captured.stdout);
    let line = text.lines().next()?.trim();
    let line = sanitize_text(line, 80);
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "id": "dQw4w9WgXcQ",
        "title": "Un \u202etítulo\u202c\nraro",
        "channel": "Canal Demo",
        "duration": 212.0,
        "thumbnail": "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg",
        "formats": [
          {"format_id":"sb0","ext":"mhtml","protocol":"mhtml","vcodec":"none","acodec":"none"},
          {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","abr":129.5,"tbr":129.5,"filesize":3430000},
          {"format_id":"137","ext":"mp4","width":1920,"height":1080,"fps":30,"vcodec":"avc1.640028","acodec":"none","tbr":4000.1,"filesize_approx":98000000},
          {"format_id":"18","ext":"mp4","width":640,"height":360,"fps":30,"vcodec":"avc1.42001E","acodec":"mp4a.40.2","tbr":500},
          {"format_id":"raro","ext":"x","vcodec":"none","acodec":"none"}
        ]
    }"#;

    #[test]
    fn parses_info_and_classifies_formats() {
        let info = parse_info_json(SAMPLE, "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "youtube").unwrap();
        assert_eq!(info.id, "dQw4w9WgXcQ");
        assert_eq!(info.title, "Un título raro");
        assert_eq!(info.uploader.as_deref(), Some("Canal Demo"));
        assert_eq!(info.duration_secs, Some(212));
        assert_eq!(info.formats.len(), 3); // sin storyboard ni formato vacío
        let by = |id: &str| info.formats.iter().find(|f| f.id == id).unwrap();
        assert_eq!(by("140").kind, StreamKind::Audio);
        assert_eq!(by("137").kind, StreamKind::Video);
        assert_eq!(by("18").kind, StreamKind::Muxed);
        assert_eq!(by("137").height, Some(1080));
        assert!(by("137").filesize_is_estimate);
        assert!(!by("140").filesize_is_estimate);
        assert_eq!(by("140").filesize, Some(3_430_000));
    }

    #[test]
    fn rejects_malformed_or_hostile_json() {
        assert!(matches!(parse_info_json("no es json", "u", "youtube"), Err(EngineError::Parse(_))));
        assert!(matches!(parse_info_json("{}", "u", "youtube"), Err(EngineError::Parse(_))));
        assert!(matches!(
            parse_info_json(r#"{"id":"../../x"}"#, "u", "youtube"),
            Err(EngineError::Parse(_))
        ));
        let info = parse_info_json(r#"{"id":"abc"}"#, "u", "youtube").unwrap();
        assert_eq!(info.title, "Sin título");
        assert!(info.formats.is_empty());
    }

    const FACEBOOK: &str = r#"{
        "id": "1234567890123",
        "title": "Un vídeo público",
        "uploader": "Una página",
        "duration": 61.5,
        "formats": [
          {"format_id":"sd","ext":"mp4","protocol":"https"},
          {"format_id":"hd","ext":"mp4","protocol":"https","height":720,"width":1280},
          {"format_id":"dash_v","ext":"mp4","vcodec":"avc1.4d401f","acodec":"none","height":720},
          {"format_id":"dash_a","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","abr":96},
          {"format_id":"x","ext":"mp4","vcodec":"none","acodec":"none"},
          {"format_id":"raro","ext":"bin"}
        ]
    }"#;

    #[test]
    fn facebook_formats_without_codecs_become_opaque_muxed_formats() {
        let info = parse_info_json(FACEBOOK, "https://www.facebook.com/watch/?v=1234567890123", "facebook").unwrap();
        assert_eq!(info.provider, "facebook");
        assert_eq!(info.uploader.as_deref(), Some("Una página"));
        let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["sd", "hd", "dash_v", "dash_a"]); // `none` explícito y extensión rara se descartan
        let by = |id: &str| info.formats.iter().find(|f| f.id == id).unwrap();
        assert_eq!(by("sd").kind, StreamKind::Muxed);
        assert_eq!((by("sd").vcodec.clone(), by("sd").height), (None, None));
        assert_eq!(by("hd").height, Some(720));
        assert_eq!(by("dash_v").kind, StreamKind::Video);
        assert_eq!(by("dash_a").kind, StreamKind::Audio);
        // Y el modelo genérico ya sabe qué ofrecer con ellos.
        let c = umd_compat::choose(&info, &umd_compat::Selection::default());
        assert!(c.option.is_some());
    }

    #[test]
    fn a_post_with_several_videos_is_not_a_single_video() {
        let json = r#"{"_type":"playlist","id":"123","title":"Publicación","entries":[{"id":"1"},{"id":"2"}]}"#;
        let err = parse_info_json(json, "u", "facebook").unwrap_err();
        assert!(err.to_string().contains("varios vídeos"), "{err}");
    }

    const PLAYLIST: &str = r#"{
        "_type": "playlist",
        "id": "PLabc123",
        "title": "Mi \u202elista\u202c",
        "channel": "Canal Demo",
        "playlist_count": 5,
        "entries": [
          {"id":"dQw4w9WgXcQ","title":"Uno","duration":212.0},
          {"id":"aaaaaaaaaaa","title":"[Private video]"},
          {"id":"bbbbbbbbbbb","title":"[Deleted video]"},
          {"id":"../../etc/pa","title":"Malo"},
          {"id":"ccccccccccc","title":"Tres"}
        ]
    }"#;

    #[test]
    fn playlist_entries_are_filtered_validated_and_sanitized() {
        let p = parse_playlist_json(PLAYLIST, "PLabc123").unwrap();
        assert_eq!((p.id.as_str(), p.title.as_str()), ("PLabc123", "Mi lista"));
        assert_eq!(p.uploader.as_deref(), Some("Canal Demo"));
        let ids: Vec<&str> = p.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["dQw4w9WgXcQ", "ccccccccccc"]);
        assert_eq!(p.entries[0].duration_secs, Some(212));
        assert_eq!(p.entries[1].duration_secs, None);
        assert_eq!(p.unavailable, 3);
        assert!(!p.truncated); // playlist_count (5) == entradas leídas (5)
    }

    #[test]
    fn playlist_truncation_and_empty_lists_are_detected() {
        let big = r#"{"id":"PL1","title":"t","playlist_count":450,"entries":[{"id":"dQw4w9WgXcQ","title":"a"}]}"#;
        assert!(parse_playlist_json(big, "PL1").unwrap().truncated);
        let no_count = format!(
            r#"{{"id":"PL1","entries":[{}]}}"#,
            vec![r#"{"id":"dQw4w9WgXcQ","title":"a"}"#; MAX_PLAYLIST_ITEMS as usize].join(",")
        );
        assert!(parse_playlist_json(&no_count, "PL1").unwrap().truncated);
        let p = parse_playlist_json(r#"{"id":"../x","entries":[{"id":"dQw4w9WgXcQ"}]}"#, "PLfallback").unwrap();
        assert_eq!((p.id.as_str(), p.title.as_str()), ("PLfallback", "Lista de reproducción"));
        assert!(parse_playlist_json(r#"{"id":"PL1","entries":[{"id":"x","title":"[Private video]"}]}"#, "PL1").is_err());
        assert!(parse_playlist_json(r#"{"id":"PL1"}"#, "PL1").is_err());
        assert!(parse_playlist_json("no es json", "PL1").is_err());
    }
}
