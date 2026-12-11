//! Ajustes de usuario en un archivo `clave=valor`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const MAX_CONCURRENT_LIMIT: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

impl Theme {
    fn as_str(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            _ => None,
        }
    }
}

/// Qué opción se recomienda tras analizar un contenido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultMode {
    VideoAudio,
    AudioOnly,
}

impl DefaultMode {
    fn as_str(self) -> &'static str {
        match self {
            DefaultMode::VideoAudio => "video",
            DefaultMode::AudioOnly => "audio",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "video" => Some(DefaultMode::VideoAudio),
            "audio" => Some(DefaultMode::AudioOnly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    /// `None` = usar la carpeta por defecto.
    pub download_dir: Option<PathBuf>,
    pub default_mode: DefaultMode,
    /// Descargas simultáneas, entre 1 y [`MAX_CONCURRENT_LIMIT`].
    pub max_concurrent: u8,
    /// `true` cuando el usuario ya pasó por el asistente de dependencias del primer arranque.
    pub setup_done: bool,
    /// La detección de GPU ya se hizo (una sola vez; se puede repetir desde Ajustes).
    pub hw_probed: bool,
    /// Usar la GPU al recodificar cuando se detectó una que funciona.
    pub hw_enabled: bool,
    /// Familia de GPU que funciona para H.264 / H.265 (`nvenc`, `qsv`, `amf`), si hay.
    pub hw_h264: Option<String>,
    pub hw_h265: Option<String>,
    /// Buscar versiones nuevas de las dependencias al abrir (solo consulta GitHub).
    pub check_updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Light,
            download_dir: None,
            default_mode: DefaultMode::VideoAudio,
            max_concurrent: 1,
            setup_done: false,
            hw_probed: false,
            hw_enabled: true,
            hw_h264: None,
            hw_h265: None,
            check_updates: true,
        }
    }
}

/// Resultado de cargar ajustes: siempre hay unos ajustes utilizables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSettings {
    pub settings: Settings,
    /// Aviso para el usuario si el archivo no se pudo leer.
    pub warning: Option<String>,
}

impl Settings {
    /// Interpreta el texto de un archivo de ajustes. Las claves desconocidas
    /// y los valores inválidos se ignoran y conservan el valor por defecto.
    pub fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            match key {
                "theme" => {
                    if let Some(t) = Theme::parse(value) {
                        s.theme = t;
                    }
                }
                "download_dir" => {
                    s.download_dir = if value.is_empty() { None } else { Some(PathBuf::from(value)) };
                }
                "default_mode" => {
                    if let Some(m) = DefaultMode::parse(value) {
                        s.default_mode = m;
                    }
                }
                "max_concurrent" => {
                    if let Ok(n) = value.parse::<u8>() {
                        s.max_concurrent = n.clamp(1, MAX_CONCURRENT_LIMIT);
                    }
                }
                "setup_done" => s.setup_done = value == "true",
                "hw_probed" => s.hw_probed = value == "true",
                "hw_enabled" => s.hw_enabled = value != "false",
                "hw_h264" => s.hw_h264 = Some(value.to_string()).filter(|v| !v.is_empty()),
                "hw_h265" => s.hw_h265 = Some(value.to_string()).filter(|v| !v.is_empty()),
                "check_updates" => s.check_updates = value != "false",
                _ => {}
            }
        }
        s
    }

    pub fn serialize(&self) -> String {
        let mut out = String::from("# Ajustes de Universal Media Downloader\n");
        out.push_str(&format!("theme={}\n", self.theme.as_str()));
        if let Some(dir) = &self.download_dir {
            let dir = dir.to_string_lossy();
            // Un salto de línea rompería el formato; nunca se escribe.
            if !dir.contains(['\n', '\r']) {
                out.push_str(&format!("download_dir={dir}\n"));
            }
        }
        out.push_str(&format!("default_mode={}\n", self.default_mode.as_str()));
        out.push_str(&format!("max_concurrent={}\n", self.max_concurrent));
        out.push_str(&format!("setup_done={}\n", self.setup_done));
        out.push_str(&format!("hw_probed={}\n", self.hw_probed));
        out.push_str(&format!("hw_enabled={}\n", self.hw_enabled));
        out.push_str(&format!("hw_h264={}\n", self.hw_h264.as_deref().unwrap_or("")));
        out.push_str(&format!("hw_h265={}\n", self.hw_h265.as_deref().unwrap_or("")));
        out.push_str(&format!("check_updates={}\n", self.check_updates));
        out
    }

    /// Carga los ajustes. Si el archivo no existe, usa los valores por defecto sin avisar.
    pub fn load(path: &Path) -> LoadedSettings {
        match fs::read_to_string(path) {
            Ok(text) => LoadedSettings {
                settings: Settings::parse(&text),
                warning: None,
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => LoadedSettings {
                settings: Settings::default(),
                warning: None,
            },
            Err(e) => LoadedSettings {
                settings: Settings::default(),
                warning: Some(format!("No se pudieron leer los ajustes ({e}); se usan los valores por defecto.")),
            },
        }
    }

    /// Guarda de forma atómica (archivo temporal + renombrado) para que un
    /// corte no deje el archivo a medias.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("conf.tmp");
        fs::write(&tmp, self.serialize())?;
        fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_values() {
        let s = Settings {
            theme: Theme::Dark,
            download_dir: Some(PathBuf::from("/tmp/mis descargas")),
            default_mode: DefaultMode::AudioOnly,
            max_concurrent: 2,
            setup_done: true,
            hw_probed: true,
            hw_enabled: false,
            hw_h264: Some("nvenc".into()),
            hw_h265: None,
            check_updates: false,
        };
        assert_eq!(Settings::parse(&s.serialize()), s);
    }

    #[test]
    fn invalid_values_keep_defaults_and_clamp() {
        let s = Settings::parse("theme=neon\nmax_concurrent=99\ndefault_mode=x\nbasura\n# c\n");
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.max_concurrent, MAX_CONCURRENT_LIMIT);
        assert_eq!(s.default_mode, DefaultMode::VideoAudio);
        assert_eq!(Settings::parse("max_concurrent=0").max_concurrent, 1);
    }

    #[test]
    fn newline_in_path_is_never_written() {
        let s = Settings {
            download_dir: Some(PathBuf::from("/a\nb")),
            ..Settings::default()
        };
        assert!(!s.serialize().contains("download_dir"));
    }

    #[test]
    fn save_and_load_from_disk() {
        let dir = std::env::temp_dir().join(format!("umd-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.conf");
        let missing = Settings::load(&file);
        assert_eq!(missing.settings, Settings::default());
        assert!(missing.warning.is_none());
        let s = Settings { theme: Theme::Dark, ..Settings::default() };
        s.save(&file).unwrap();
        assert_eq!(Settings::load(&file).settings, s);
        s.save(&file).unwrap(); // sobrescribir también funciona
        let _ = fs::remove_dir_all(&dir);
    }
}
