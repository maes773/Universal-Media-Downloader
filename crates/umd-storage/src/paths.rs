//! Rutas de la aplicación, relativas a su propia carpeta (portable).

use std::env;
use std::io;
use std::path::PathBuf;

/// Carpetas que usa UMD. Todo cuelga de `root_dir`, la carpeta del ejecutable
/// (o de la variable de entorno `UMD_HOME`, útil para desarrollo y pruebas).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub root_dir: PathBuf,
    /// `<root>/data`: ajustes y caché.
    pub data_dir: PathBuf,
    /// `<root>/tools`: yt-dlp, ffmpeg y ffprobe.
    pub tools_dir: PathBuf,
    /// `<root>/data/cache`.
    pub cache_dir: PathBuf,
}

impl AppPaths {
    /// Detecta la carpeta raíz: `UMD_HOME` si existe, o la del ejecutable.
    pub fn detect() -> io::Result<Self> {
        let root = match env::var_os("UMD_HOME") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => env::current_exe()?
                .parent()
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other("No se pudo determinar la carpeta de la aplicación"))?,
        };
        Self::from_root(root)
    }

    /// Construye las rutas a partir de una raíz y crea `data/cache`.
    pub fn from_root(root: PathBuf) -> io::Result<Self> {
        let data_dir = root.join("data");
        let cache_dir = data_dir.join("cache");
        std::fs::create_dir_all(&cache_dir)?;
        Ok(Self {
            tools_dir: root.join("tools"),
            root_dir: root,
            data_dir,
            cache_dir,
        })
    }

    pub fn settings_file(&self) -> PathBuf {
        self.data_dir.join("settings.conf")
    }

    pub fn thumbnails_dir(&self) -> PathBuf {
        self.cache_dir.join("thumbnails")
    }

    /// Archivos temporales de las descargas que se recodifican (se vacía al arrancar).
    pub fn jobs_dir(&self) -> PathBuf {
        self.cache_dir.join("jobs")
    }

    /// Caché propia de yt-dlp, para no escribir fuera de la carpeta portable.
    pub fn ytdlp_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("yt-dlp")
    }

    /// Dónde buscar herramientas externas, por orden de prioridad.
    pub fn tool_search_dirs(&self) -> Vec<PathBuf> {
        vec![self.tools_dir.clone(), self.root_dir.clone()]
    }

    /// Carpeta de descargas por defecto: `Descargas` del usuario si existe,
    /// y si no `<root>/downloads`.
    pub fn default_download_dir(&self) -> PathBuf {
        let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"));
        if let Some(home) = home {
            let downloads = PathBuf::from(home).join("Downloads");
            if downloads.is_dir() {
                return downloads;
            }
        }
        self.root_dir.join("downloads")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_cache_and_resolves_relative_to_root() {
        let root = std::env::temp_dir().join(format!("umd-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let p = AppPaths::from_root(root.clone()).unwrap();
        assert!(p.cache_dir.is_dir());
        assert_eq!(p.tools_dir, root.join("tools"));
        assert_eq!(p.settings_file(), root.join("data").join("settings.conf"));
        assert_eq!(p.tool_search_dirs()[0], root.join("tools"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
