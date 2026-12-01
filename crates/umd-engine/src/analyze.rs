//! Análisis de contenido con `yt-dlp --dump-single-json`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use umd_compat::{sanitize_text, MediaFormat, MediaInfo, StreamKind};

use crate::args::{analyze_args, thumbnail_args};
use crate::error::{classify_failure, EngineError};
use crate::process::run_capture;
use crate::tools::ToolPaths;
use crate::url::NormalizedUrl;

const ANALYZE_TIMEOUT: Duration = Duration::from_secs(120);
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(60);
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
    let program = tools.require_yt_dlp()?;
    let args = analyze_args(cache_dir, url.as_str());
    let captured = run_capture(program, &args, ANALYZE_TIMEOUT)?;
    if !captured.success {
        return Err(EngineError::Failed(classify_failure(&stderr_lines(&captured.stderr))));
    }
    parse_info_json(&String::from_utf8_lossy(&captured.stdout), url.as_str())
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
        (None, None) => return None,
    };
    let bitrate_kbps = f.get("tbr").and_then(Value::as_f64).or_else(|| {
        let abr = f.get("abr").and_then(Value::as_f64);
        let vbr = f.get("vbr").and_then(Value::as_f64);
        match (abr, vbr) {
            (None, None) => None,
            (a, v) => Some(a.unwrap_or(0.0) + v.unwrap_or(0.0)),
        }
    });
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
        filesize: exact.or(approx),
        filesize_is_estimate: exact.is_none() && approx.is_some(),
    })
}

/// Convierte la salida JSON de yt-dlp en el modelo genérico. Todo texto
/// recibido (título, canal...) se sanea porque procede de Internet.
pub fn parse_info_json(json: &str, source_url: &str) -> Result<MediaInfo, EngineError> {
    let root: Value = serde_json::from_str(json).map_err(|e| EngineError::Parse(e.to_string()))?;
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
        provider: "youtube".to_string(),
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
        let info = parse_info_json(SAMPLE, "https://www.youtube.com/watch?v=dQw4w9WgXcQ").unwrap();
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
        assert!(matches!(parse_info_json("no es json", "u"), Err(EngineError::Parse(_))));
        assert!(matches!(parse_info_json("{}", "u"), Err(EngineError::Parse(_))));
        assert!(matches!(
            parse_info_json(r#"{"id":"../../x"}"#, "u"),
            Err(EngineError::Parse(_))
        ));
        let info = parse_info_json(r#"{"id":"abc"}"#, "u").unwrap();
        assert_eq!(info.title, "Sin título");
        assert!(info.formats.is_empty());
    }
}
