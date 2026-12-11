//! Mostrar un archivo en el explorador del sistema, con el archivo seleccionado.

use std::path::Path;

use crate::error::EngineError;

/// Argumento `/select,"ruta"` para `explorer.exe` (una sola cadena, como exige
/// el Explorador). Rechaza rutas con comillas o caracteres nulos, que no son
/// válidas en Windows y podrían alterar el argumento.
pub fn explorer_select_arg(path: &Path) -> Result<String, EngineError> {
    let p = path.to_string_lossy().replace('/', "\\");
    if p.contains(['"', '\0']) {
        return Err(EngineError::InvalidArgument("ruta de archivo no válida".to_string()));
    }
    Ok(format!("/select,\"{p}\""))
}

/// Abre el Explorador con `path` seleccionado. No espera a que se cierre.
#[cfg(windows)]
pub fn reveal_file(path: &Path) -> Result<(), EngineError> {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    let arg = explorer_select_arg(path)?;
    let explorer = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("explorer.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("explorer.exe"));
    // `raw_arg`: el Explorador analiza su línea de comandos a su manera y
    // necesita las comillas exactamente alrededor de la ruta.
    // Devuelve un código de salida 1 aunque funcione, así que no se comprueba.
    Command::new(&explorer)
        .raw_arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| EngineError::Spawn(format!("{} ({e})", explorer.display())))
}

/// Fuera de Windows (solo desarrollo): abre la carpeta contenedora.
#[cfg(not(windows))]
pub fn reveal_file(path: &Path) -> Result<(), EngineError> {
    use std::process::{Command, Stdio};

    let dir = path.parent().ok_or_else(|| EngineError::InvalidArgument("ruta de archivo no válida".to_string()))?;
    Command::new("xdg-open")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| EngineError::Spawn(format!("xdg-open ({e})")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_argument_is_one_quoted_windows_path() {
        let arg = explorer_select_arg(Path::new("C:/Users/Ana López/Vídeos/Mi vídeo (1).mp4")).unwrap();
        assert_eq!(arg, "/select,\"C:\\Users\\Ana López\\Vídeos\\Mi vídeo (1).mp4\"");
    }

    #[test]
    fn quotes_and_nul_are_rejected() {
        assert!(explorer_select_arg(Path::new("C:\\a\"b.mp4")).is_err());
        assert!(explorer_select_arg(Path::new("C:\\a\0b.mp4")).is_err());
    }
}
