//! Localización de herramientas externas, primero junto a la aplicación.

use std::env;
use std::path::{Path, PathBuf};

use crate::error::EngineError;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolPaths {
    pub yt_dlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    /// Reservado para inspección de archivos en versiones futuras.
    pub ffprobe: Option<PathBuf>,
}

impl ToolPaths {
    /// Busca las herramientas en `search_dirs` (en orden) y después en el `PATH`.
    pub fn locate(search_dirs: &[PathBuf]) -> Self {
        Self {
            yt_dlp: find_tool("yt-dlp", search_dirs),
            ffmpeg: find_tool("ffmpeg", search_dirs),
            ffprobe: find_tool("ffprobe", search_dirs),
        }
    }

    pub fn require_yt_dlp(&self) -> Result<&Path, EngineError> {
        self.yt_dlp
            .as_deref()
            .ok_or(EngineError::ToolMissing("yt-dlp"))
    }

    /// Carpeta que contiene FFmpeg, para `--ffmpeg-location`.
    pub fn ffmpeg_dir(&self) -> Option<&Path> {
        self.ffmpeg.as_deref().and_then(Path::parent)
    }
}

/// Busca `<name>[.exe]` en `dirs` y luego en el `PATH`.
pub fn find_tool(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let file = format!("{name}{}", env::consts::EXE_SUFFIX);
    for dir in dirs {
        let candidate = dir.join(&file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(&file))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn prefers_local_tools_folder_over_path() {
        let dir = env::temp_dir().join(format!("umd-tools-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let name = format!("yt-dlp{}", env::consts::EXE_SUFFIX);
        fs::write(dir.join(&name), b"").unwrap();

        let tools = ToolPaths::locate(std::slice::from_ref(&dir));
        assert_eq!(tools.yt_dlp.as_deref(), Some(dir.join(&name).as_path()));
        assert!(tools.require_yt_dlp().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_tool_reports_friendly_error() {
        let tools = ToolPaths::default();
        let err = tools.require_yt_dlp().unwrap_err().to_string();
        assert!(err.contains("yt-dlp") && err.contains("tools"));
        assert!(tools.ffmpeg_dir().is_none());
    }
}
