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

/// Opciones base: sin configuración externa y con la caché dentro de la carpeta portable.
fn base(cache_dir: &Path) -> Vec<OsString> {
    vec![
        os("--ignore-config"),
        os("--no-warnings"),
        os("--socket-timeout"),
        os("30"),
        os("--cache-dir"),
        cache_dir.as_os_str().to_os_string(),
    ]
}

/// Opciones comunes de un vídeo suelto: nunca se expande una lista, aunque el enlace la mencione.
fn common(cache_dir: &Path) -> Vec<OsString> {
    let mut a = base(cache_dir);
    a.push(os("--no-playlist"));
    a
}

/// Lista de reproducción: solo sus entradas (título, id, duración), sin analizar cada vídeo,
/// y como máximo `limit` elementos.
pub fn playlist_args(cache_dir: &Path, url: &str, limit: u32) -> Vec<OsString> {
    let mut a = base(cache_dir);
    a.push(os("--yes-playlist"));
    a.push(os("--flat-playlist"));
    a.push(os("--playlist-end"));
    a.push(OsString::from(limit.to_string()));
    a.push(os("--dump-single-json"));
    a.push(os("--skip-download"));
    a.push(os("--"));
    a.push(os(url));
    a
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
    /// Nombre del archivo final **sin extensión** (ya saneado, ver `umd_compat::sanitize_file_stem`).
    pub file_stem: &'a str,
    /// Sobrescribir si el archivo ya existe. Si es `false`, yt-dlp no machaca nada.
    pub overwrite: bool,
    /// Varias pistas de audio (idiomas) en el selector: `--audio-multistreams`.
    pub multi_audio: bool,
    /// Se reanuda una descarga pausada: se continúan los `.part` aunque haya que sobrescribir.
    pub resume: bool,
    pub ffmpeg_dir: Option<&'a Path>,
    pub cache_dir: &'a Path,
}

/// ¿Es `stem` un nombre de archivo (sin extensión) que se puede usar sin riesgo?
pub fn is_valid_file_stem(stem: &str) -> bool {
    !stem.is_empty()
        && stem.chars().count() <= 150
        && !stem.ends_with(['.', ' '])
        && !stem.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
}

/// Plantilla de salida de yt-dlp con el nombre literal: `%` se escapa para que
/// un título como «100%(title)s» no se interprete como campo de la plantilla.
fn output_template(stem: &str) -> String {
    format!("{}.%(ext)s", stem.replace('%', "%%"))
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
    if !is_valid_file_stem(spec.file_stem) {
        return Err(EngineError::InvalidArgument("nombre de archivo no válido".to_string()));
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
    a.push(os(&output_template(spec.file_stem)));
    if spec.multi_audio {
        a.push(os("--audio-multistreams"));
    }
    a.push(os(if spec.overwrite { "--force-overwrites" } else { "--no-overwrites" }));
    if spec.resume {
        // `--force-overwrites` desactiva la reanudación; `--continue` después la vuelve a activar.
        a.push(os("--continue"));
    }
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
    fn playlist_args_expand_only_a_flat_limited_list_and_single_videos_never_do() {
        let a = strings(&playlist_args(Path::new("/c"), "https://www.youtube.com/playlist?list=PL1", 200));
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert!(a.contains(&"--flat-playlist".to_string()) && a.contains(&"--yes-playlist".to_string()));
        assert!(!a.contains(&"--no-playlist".to_string()));
        assert_eq!(a[pos("--playlist-end") + 1], "200");
        assert_eq!(a[a.len() - 2], "--");
        let v = strings(&analyze_args(Path::new("/c"), "u"));
        assert!(v.contains(&"--no-playlist".to_string()));
    }

    #[test]
    fn download_args_are_separate_and_complete() {
        let dest = PathBuf::from("/tmp/mis descargas (1)");
        let spec = DownloadSpec {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            format_selector: "137+140",
            merge_container: Some("mp4"),
            remux_container: None,
            file_stem: "Mi vídeo",
            overwrite: false,
            multi_audio: false,
            resume: false,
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
        assert_eq!(a[pos("-o") + 1], "Mi vídeo.%(ext)s");
        assert!(a.contains(&"--no-overwrites".to_string()));
        assert!(!a.contains(&"--force-overwrites".to_string()));
    }

    #[test]
    fn file_stem_is_validated_and_percent_is_escaped() {
        assert!(is_valid_file_stem("Mi vídeo (1)"));
        for bad in ["", "a/b", "a\\b", "con:algo", "a?b", "fin.", "fin ", "a\nb", &"x".repeat(151)] {
            assert!(!is_valid_file_stem(bad), "{bad:?}");
        }
        assert_eq!(output_template("100%(title)s"), "100%%(title)s.%(ext)s");

        let dest = PathBuf::from("/d");
        let mut spec = DownloadSpec {
            url: "u",
            format_selector: "18",
            merge_container: None,
            remux_container: None,
            file_stem: "../evil",
            overwrite: true,
            multi_audio: false,
            resume: false,
            dest_dir: &dest,
            ffmpeg_dir: None,
            cache_dir: Path::new("/c"),
        };
        assert!(download_args(&spec).is_err());
        spec.file_stem = "ok";
        let a = strings(&download_args(&spec).unwrap());
        assert!(a.contains(&"--force-overwrites".to_string()));
    }

    #[test]
    fn invalid_selector_or_container_is_rejected() {
        let dest = PathBuf::from("/d");
        let mut spec = DownloadSpec {
            url: "u",
            format_selector: "137+140; calc",
            merge_container: None,
            remux_container: None,
            file_stem: "Mi vídeo",
            overwrite: false,
            multi_audio: false,
            resume: false,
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
            file_stem: "Mi vídeo",
            overwrite: false,
            multi_audio: false,
            resume: false,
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
    fn multi_audio_and_resume_add_their_flags_after_the_overwrite_flag() {
        let dest = PathBuf::from("/d");
        let spec = DownloadSpec {
            url: "u",
            format_selector: "137+140+141",
            merge_container: Some("mkv"),
            remux_container: None,
            file_stem: "x",
            overwrite: true,
            multi_audio: true,
            resume: true,
            dest_dir: &dest,
            ffmpeg_dir: None,
            cache_dir: Path::new("/c"),
        };
        let a = strings(&download_args(&spec).unwrap());
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert!(a.contains(&"--audio-multistreams".to_string()));
        assert!(pos("--continue") > pos("--force-overwrites"));
    }

    #[test]
    fn thumbnail_args_scope_output_to_thumbnail_type() {
        let a = strings(&thumbnail_args(Path::new("/c"), Path::new("/t"), Path::new("/f"), "u"));
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(a[pos("-P") + 1], "thumbnail:/t");
        assert_eq!(a[pos("-o") + 1], "thumbnail:%(id)s");
    }
}
