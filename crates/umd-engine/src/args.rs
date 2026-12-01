//! Construcción de argumentos para yt-dlp.
//!
//! Siempre se devuelven argumentos *separados* (`Vec<OsString>`); nada se
//! concatena en una cadena de comando ni pasa por un shell. La URL va tras
//! `--` para que nunca pueda interpretarse como una opción.

use std::ffi::OsString;
use std::path::Path;

use umd_compat::is_valid_selector;

use crate::error::EngineError;

/// Prefijo de las líneas de progreso que genera nuestra plantilla.
pub const PROGRESS_PREFIX: &str = "UMDP|";

fn os(s: &str) -> OsString {
    OsString::from(s)
}

/// Opciones comunes: sin configuración externa, sin listas de reproducción y
/// con la caché dentro de la carpeta portable.
fn common(cache_dir: &Path) -> Vec<OsString> {
    vec![
        os("--ignore-config"),
        os("--no-playlist"),
        os("--no-warnings"),
        os("--socket-timeout"),
        os("30"),
        os("--cache-dir"),
        cache_dir.as_os_str().to_os_string(),
    ]
}

pub fn analyze_args(cache_dir: &Path, url: &str) -> Vec<OsString> {
    let mut a = common(cache_dir);
    a.push(os("--dump-single-json"));
    a.push(os("--skip-download"));
    a.push(os("--"));
    a.push(os(url));
    a
}

pub fn thumbnail_args(cache_dir: &Path, thumbs_dir: &Path, ffmpeg_dir: &Path, url: &str) -> Vec<OsString> {
    let mut a = common(cache_dir);
    a.push(os("--skip-download"));
    a.push(os("--write-thumbnail"));
    a.push(os("--convert-thumbnails"));
    a.push(os("jpg"));
    a.push(os("--ffmpeg-location"));
    a.push(ffmpeg_dir.as_os_str().to_os_string());
    a.push(os("-P"));
    let mut p = OsString::from("thumbnail:");
    p.push(thumbs_dir.as_os_str());
    a.push(p);
    a.push(os("-o"));
    a.push(os("thumbnail:%(id)s"));
    a.push(os("--"));
    a.push(os(url));
    a
}

/// Qué descargar y dónde.
pub struct DownloadSpec<'a> {
    pub url: &'a str,
    /// Selector ya validado (`137+140`, `18`...).
    pub format_selector: &'a str,
    /// Contenedor de salida al combinar pistas (`mp4`, `webm`, `mkv`, `avi`).
    pub merge_container: Option<&'a str>,
    /// Contenedor al que pasar un único archivo ya descargado, sin recodificar.
    pub remux_container: Option<&'a str>,
    pub dest_dir: &'a Path,
    pub ffmpeg_dir: Option<&'a Path>,
    pub cache_dir: &'a Path,
}

/// Contenedores de vídeo que UMD sabe producir con FFmpeg.
fn is_allowed_container(c: &str) -> bool {
    matches!(c, "mp4" | "webm" | "mkv" | "avi")
}

pub fn download_args(spec: &DownloadSpec<'_>) -> Result<Vec<OsString>, EngineError> {
    if !is_valid_selector(spec.format_selector) {
        return Err(EngineError::InvalidArgument(
            "selector de formato no válido".to_string(),
        ));
    }
    for c in [spec.merge_container, spec.remux_container].into_iter().flatten() {
        if !is_allowed_container(c) {
            return Err(EngineError::InvalidArgument(
                "contenedor de salida no válido".to_string(),
            ));
        }
    }
    if spec.merge_container.is_some() && spec.remux_container.is_some() {
        return Err(EngineError::InvalidArgument(
            "no se puede combinar y remuxar a la vez".to_string(),
        ));
    }

    let mut a = common(spec.cache_dir);
    a.push(os("--newline"));
    a.push(os("--progress"));
    a.push(os("--progress-template"));
    a.push(os(&format!(
        "download:{PROGRESS_PREFIX}%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s"
    )));
    a.push(os("-f"));
    a.push(os(spec.format_selector));
    if let Some(c) = spec.merge_container {
        a.push(os("--merge-output-format"));
        a.push(os(c));
    }
    if let Some(c) = spec.remux_container {
        a.push(os("--remux-video"));
        a.push(os(c));
    }
    if let Some(dir) = spec.ffmpeg_dir {
        a.push(os("--ffmpeg-location"));
        a.push(dir.as_os_str().to_os_string());
    }
    a.push(os("-P"));
    a.push(spec.dest_dir.as_os_str().to_os_string());
    a.push(os("-o"));
    a.push(os("%(title)s [%(id)s].%(ext)s"));
    a.push(os("--windows-filenames"));
    a.push(os("--trim-filenames"));
    a.push(os("150"));
    a.push(os("--"));
    a.push(os(spec.url));
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn url_is_last_and_after_double_dash() {
        let a = strings(&analyze_args(Path::new("/c"), "https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        let n = a.len();
        assert_eq!(a[n - 2], "--");
        assert_eq!(a[n - 1], "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert!(a.contains(&"--ignore-config".to_string()));
        assert!(a.contains(&"--dump-single-json".to_string()));
    }

    #[test]
    fn download_args_are_separate_and_complete() {
        let dest = PathBuf::from("/tmp/mis descargas (1)");
        let spec = DownloadSpec {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            format_selector: "137+140",
            merge_container: Some("mp4"),
            remux_container: None,
            dest_dir: &dest,
            ffmpeg_dir: Some(Path::new("/opt/tools")),
            cache_dir: Path::new("/c"),
        };
        let a = strings(&download_args(&spec).unwrap());
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(a[pos("-f") + 1], "137+140");
        assert_eq!(a[pos("--merge-output-format") + 1], "mp4");
        assert_eq!(a[pos("-P") + 1], "/tmp/mis descargas (1)"); // un solo argumento, con espacios
        assert_eq!(a[pos("--ffmpeg-location") + 1], "/opt/tools");
        assert_eq!(a[a.len() - 2], "--");
    }

    #[test]
    fn invalid_selector_or_container_is_rejected() {
        let dest = PathBuf::from("/d");
        let mut spec = DownloadSpec {
            url: "u",
            format_selector: "137+140; calc",
            merge_container: None,
            remux_container: None,
            dest_dir: &dest,
            ffmpeg_dir: None,
            cache_dir: Path::new("/c"),
        };
        assert!(download_args(&spec).is_err());
        spec.format_selector = "18";
        spec.merge_container = Some("exe");
        assert!(download_args(&spec).is_err());
        spec.merge_container = None;
        spec.remux_container = Some("mkv; calc");
        assert!(download_args(&spec).is_err());
        spec.remux_container = None;
        assert!(download_args(&spec).is_ok());
    }

    #[test]
    fn avi_is_accepted_for_merge_and_remux_but_not_both() {
        let dest = PathBuf::from("/d");
        let mut spec = DownloadSpec {
            url: "u",
            format_selector: "137+140",
            merge_container: Some("avi"),
            remux_container: None,
            dest_dir: &dest,
            ffmpeg_dir: None,
            cache_dir: Path::new("/c"),
        };
        let a = strings(&download_args(&spec).unwrap());
        assert_eq!(a[a.iter().position(|x| x == "--merge-output-format").unwrap() + 1], "avi");
        spec.format_selector = "18";
        spec.merge_container = None;
        spec.remux_container = Some("mkv");
        let a = strings(&download_args(&spec).unwrap());
        assert_eq!(a[a.iter().position(|x| x == "--remux-video").unwrap() + 1], "mkv");
        assert!(!a.contains(&"--merge-output-format".to_string()));
        spec.merge_container = Some("mkv");
        assert!(download_args(&spec).is_err());
    }

    #[test]
    fn thumbnail_args_scope_output_to_thumbnail_type() {
        let a = strings(&thumbnail_args(Path::new("/c"), Path::new("/t"), Path::new("/f"), "u"));
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(a[pos("-P") + 1], "thumbnail:/t");
        assert_eq!(a[pos("-o") + 1], "thumbnail:%(id)s");
    }
}
