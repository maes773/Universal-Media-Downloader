//! Detección de actualizaciones de las dependencias.
//!
//! - **yt-dlp**: se compara la versión instalada (`--version`) con la etiqueta de la última
//!   publicación de GitHub (se sigue la redirección de `/releases/latest`; sin API ni JSON).
//! - **FFmpeg**: las compilaciones de BtbN son «rodantes» y no llevan un número comparable,
//!   así que se compara el SHA-256 del paquete que UMD instaló con el que figura ahora en la
//!   lista oficial. Si FFmpeg no lo instaló UMD, no se puede saber y no se dice nada.
//!
//! Solo se contacta con GitHub y no se envía ningún dato del usuario.

use std::fs;
use std::path::Path;
use std::process::Stdio;

use crate::error::EngineError;
use crate::install::{default_package, fetch_checksum, read_record, Dependency, Package, SystemTools};
use crate::process::{command, spawn_error, DownloadControl};

/// Una actualización disponible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub dep: Dependency,
    /// Versión instalada, si se conoce.
    pub installed: Option<String>,
    /// Versión nueva, si se conoce (FFmpeg no tiene número comparable).
    pub latest: Option<String>,
}

pub const YTDLP_LATEST_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest";

/// Partes numéricas de una versión «2025.01.15[.123456]». `None` si no tiene esa forma.
fn version_parts(v: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = v.trim().split('.').map(|p| p.parse::<u64>().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// ¿Es `latest` estrictamente más nueva que `installed`? Una nightly («…15.123456») no se
/// considera anterior a la estable de ese mismo día.
pub fn is_newer(latest: &str, installed: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (version_parts(latest), version_parts(installed)) else {
        return false;
    };
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

/// Etiqueta (`2025.01.15`) a la que redirige `url` («…/releases/latest» → «…/releases/tag/<etiqueta>»).
fn latest_tag(
    tools: &SystemTools,
    url: &str,
    proto: &str,
    work_dir: &Path,
    control: &DownloadControl,
) -> Result<String, EngineError> {
    fs::create_dir_all(work_dir).map_err(|e| EngineError::Failed(format!("No se pudo crear la carpeta temporal: {e}")))?;
    let sink = work_dir.join("latest.html");
    let child = command(&tools.curl)
        .args(["--silent", "--show-error", "--location", "--max-redirs", "5", "--proto", proto])
        .args(["--connect-timeout", "15", "--max-time", "30", "--write-out", "%{url_effective}"])
        .arg("--output")
        .arg(&sink)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| spawn_error(&tools.curl, e))?;
    control.set_pid(Some(child.id()));
    let out = child.wait_with_output();
    control.set_pid(None);
    let _ = fs::remove_file(&sink);
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let out = out.map_err(|e| spawn_error(&tools.curl, e))?;
    if !out.status.success() {
        return Err(EngineError::Failed("No se pudo consultar la última versión (¿sin conexión?).".to_string()));
    }
    let effective = String::from_utf8_lossy(&out.stdout);
    let tag = effective.trim().rsplit_once("/tag/").map(|(_, t)| t).unwrap_or("");
    let valid = !tag.is_empty() && tag.len() <= 40 && tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if valid {
        Ok(tag.to_string())
    } else {
        Err(EngineError::Failed("La respuesta de GitHub no tiene el formato esperado.".to_string()))
    }
}

/// ¿Hay un yt-dlp más nuevo que `installed`? Devuelve la versión nueva.
pub fn check_ytdlp(
    tools: &SystemTools,
    installed: &str,
    work_dir: &Path,
    control: &DownloadControl,
) -> Result<Option<String>, EngineError> {
    check_ytdlp_at(tools, YTDLP_LATEST_URL, "=https", installed, work_dir, control)
}

fn check_ytdlp_at(
    tools: &SystemTools,
    url: &str,
    proto: &str,
    installed: &str,
    work_dir: &Path,
    control: &DownloadControl,
) -> Result<Option<String>, EngineError> {
    let tag = latest_tag(tools, url, proto, work_dir, control)?;
    Ok(is_newer(&tag, installed).then_some(tag))
}

/// ¿Ha cambiado el paquete de FFmpeg desde que UMD lo instaló?
pub fn check_ffmpeg(
    tools: &SystemTools,
    tools_dir: &Path,
    work_dir: &Path,
    control: &DownloadControl,
) -> Result<bool, EngineError> {
    check_package(tools, &default_package(Dependency::Ffmpeg), tools_dir, work_dir, control)
}

fn check_package(
    tools: &SystemTools,
    pkg: &Package,
    tools_dir: &Path,
    work_dir: &Path,
    control: &DownloadControl,
) -> Result<bool, EngineError> {
    let Some(installed) = read_record(tools_dir, "ffmpeg") else {
        return Ok(false);
    };
    fs::create_dir_all(work_dir).map_err(|e| EngineError::Failed(format!("No se pudo crear la carpeta temporal: {e}")))?;
    let latest = fetch_checksum(tools, pkg, work_dir, control)?;
    Ok(latest != installed)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::install::sha256_file;

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("umd-upd-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn version_comparison_handles_dates_and_nightlies() {
        assert!(is_newer("2025.02.01", "2025.01.15"));
        assert!(!is_newer("2025.01.15", "2025.01.15"));
        assert!(!is_newer("2025.01.15", "2025.02.01"));
        // Nightly del mismo día o posterior no se considera desactualizada.
        assert!(!is_newer("2025.01.15", "2025.01.15.223411"));
        assert!(is_newer("2025.01.16", "2025.01.15.223411"));
        assert!(is_newer("2025.10.1", "2025.9.30"));
        // Formatos raros: no se afirma nada.
        assert!(!is_newer("abc", "2025.01.15"));
        assert!(!is_newer("2025.01.15", ""));
    }

    #[test]
    fn latest_tag_follows_the_final_url() {
        let Ok(tools) = SystemTools::locate() else { return };
        let (dir, work) = (temp("tag"), temp("tagw"));
        fs::create_dir_all(dir.join("releases/tag")).unwrap();
        fs::write(dir.join("releases/tag/2026.12.01"), "x").unwrap();
        let url = format!("file://{}", dir.join("releases/tag/2026.12.01").display());
        let c = DownloadControl::new();
        assert_eq!(latest_tag(&tools, &url, "=file", &work, &c).unwrap(), "2026.12.01");
        assert_eq!(check_ytdlp_at(&tools, &url, "=file", "2026.01.01", &work, &c).unwrap().as_deref(), Some("2026.12.01"));
        assert_eq!(check_ytdlp_at(&tools, &url, "=file", "2026.12.01", &work, &c).unwrap(), None);
        // Sin «/tag/» en la URL final: formato inesperado.
        fs::write(dir.join("plain"), "x").unwrap();
        let plain = format!("file://{}", dir.join("plain").display());
        assert!(latest_tag(&tools, &plain, "=file", &work, &c).is_err());
        // Origen inexistente: error amable, no pánico.
        let missing = format!("file://{}", dir.join("nada").display());
        assert!(latest_tag(&tools, &missing, "=file", &work, &c).is_err());
        for d in [dir, work] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn ffmpeg_update_is_detected_from_the_recorded_checksum() {
        let Ok(tools) = SystemTools::locate() else { return };
        let (src, tools_dir, work) = (temp("ffs"), temp("fft"), temp("ffw"));
        fs::write(src.join("ffmpeg.zip"), b"version 1").unwrap();
        let h1 = sha256_file(&src.join("ffmpeg.zip")).unwrap();
        let pkg = Package {
            url: String::new(),
            sums_url: format!("file://{}", src.join("sums.txt").display()),
            asset: "ffmpeg.zip".into(),
            proto: "=file",
        };
        let c = DownloadControl::new();
        fs::write(src.join("sums.txt"), format!("{h1}  ffmpeg.zip\n")).unwrap();
        // Sin registro de instalación (FFmpeg puesto a mano): no se afirma nada.
        assert!(!check_package(&tools, &pkg, &tools_dir, &work, &c).unwrap());
        fs::write(tools_dir.join("umd-installed.txt"), format!("ffmpeg={h1}\n")).unwrap();
        assert!(!check_package(&tools, &pkg, &tools_dir, &work, &c).unwrap(), "mismo paquete");
        fs::write(src.join("sums.txt"), format!("{}  ffmpeg.zip\n", "e".repeat(64))).unwrap();
        assert!(check_package(&tools, &pkg, &tools_dir, &work, &c).unwrap(), "paquete distinto");
        for d in [src, tools_dir, work] {
            let _ = fs::remove_dir_all(d);
        }
    }
}
