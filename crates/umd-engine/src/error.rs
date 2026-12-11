//! Errores del motor, con mensajes comprensibles para el usuario.

use std::fmt;

use umd_compat::sanitize_text;

use crate::url::UrlError;

#[derive(Debug)]
pub enum EngineError {
    /// Falta una herramienta externa.
    ToolMissing(&'static str),
    InvalidUrl(UrlError),
    /// Argumento rechazado antes de lanzar ningún proceso.
    InvalidArgument(String),
    /// No se pudo iniciar el proceso.
    Spawn(String),
    /// El proceso tardó demasiado y se terminó.
    Timeout,
    /// El proceso terminó con error; el texto ya está listo para mostrarse.
    Failed(String),
    /// La salida de la herramienta no tiene el formato esperado.
    Parse(String),
    /// El usuario canceló la operación.
    Cancelled,
    /// La descarga se detuvo a petición del usuario y puede reanudarse.
    Paused,
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::ToolMissing(name) => write!(
                f,
                "No se encontró «{name}». Copia {name}.exe en la carpeta «tools» junto a la aplicación y vuelve a intentarlo."
            ),
            EngineError::InvalidUrl(e) => write!(f, "{e}"),
            EngineError::InvalidArgument(m) => write!(f, "Valor no válido: {m}"),
            EngineError::Spawn(m) => write!(f, "No se pudo iniciar la herramienta externa: {m}"),
            EngineError::Timeout => f.write_str(
                "La herramienta tardó demasiado en responder y se canceló. Comprueba tu conexión e inténtalo de nuevo.",
            ),
            EngineError::Failed(m) => f.write_str(m),
            EngineError::Parse(m) => write!(f, "Respuesta inesperada de yt-dlp: {m}"),
            EngineError::Cancelled => f.write_str("Operación cancelada."),
            EngineError::Paused => f.write_str("Descarga en pausa."),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<UrlError> for EngineError {
    fn from(e: UrlError) -> Self {
        EngineError::InvalidUrl(e)
    }
}

/// Convierte la salida de error de yt-dlp en un mensaje comprensible.
/// El texto de yt-dlp se trata como dato no confiable: se sanea y se limita.
pub fn classify_failure(stderr_lines: &[String]) -> String {
    let all = stderr_lines.join("\n");
    let has = |needle: &str| all.contains(needle);
    let has_ci = |needle: &str| all.to_ascii_lowercase().contains(needle);

    let known = if has("Sign in to confirm your age") || has_ci("age-restricted") {
        Some("El vídeo tiene restricción de edad y requiere iniciar sesión, algo que la v0.0.1 no soporta.")
    } else if has("Sign in to confirm") {
        Some("YouTube pide verificar que no eres un robot para este vídeo. Inténtalo más tarde o actualiza yt-dlp.")
    } else if has("Private video") {
        Some("El vídeo es privado.")
    } else if has_ci("log in") || has_ci("login required") || has_ci("registered users") {
        Some("El vídeo no es público: requiere iniciar sesión, algo que UMD no soporta. Solo se pueden descargar vídeos públicos.")
    } else if has("members-only") || has("Join this channel") {
        Some("El vídeo es solo para miembros del canal.")
    } else if has("Video unavailable") || has("video is not available") {
        Some("El vídeo no está disponible (eliminado, privado o bloqueado).")
    } else if has_ci("not available in your country") || has_ci("blocked it in your country") {
        Some("El vídeo no está disponible en tu país.")
    } else if has("HTTP Error 429") {
        Some("El servidor está limitando las peticiones (error 429). Espera unos minutos e inténtalo de nuevo.")
    } else if has("Requested format is not available") {
        Some("El formato elegido ya no está disponible. Vuelve a analizar la URL y elige otro.")
    } else if has("No space left") || has("[Errno 28]") {
        Some("No queda espacio en el disco de destino.")
    } else if has("Permission denied") || has("[Errno 13]") {
        Some("No hay permiso para escribir en la carpeta de destino.")
    } else if has_ci("ffmpeg") && (has_ci("not found") || has_ci("not installed") || has_ci("could not find")) {
        Some("FFmpeg no está disponible: copia ffmpeg.exe y ffprobe.exe en la carpeta «tools».")
    } else if has("getaddrinfo failed")
        || has("Temporary failure in name resolution")
        || has("Unable to download")
        || has("urlopen error")
        || has_ci("timed out")
    {
        Some("No se pudo conectar con el servidor del vídeo. Comprueba tu conexión a Internet.")
    } else {
        None
    };
    if let Some(msg) = known {
        return msg.to_string();
    }

    let last_error = stderr_lines
        .iter()
        .rev()
        .find(|l| l.trim_start().starts_with("ERROR"))
        .or_else(|| stderr_lines.iter().rev().find(|l| !l.trim().is_empty()));
    match last_error {
        Some(line) => format!("yt-dlp terminó con un error: {}", sanitize_text(line, 300)),
        None => "yt-dlp terminó con un error sin detalles.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    #[test]
    fn classifies_known_failures() {
        assert!(classify_failure(&lines("ERROR: [youtube] x: Private video. Sign in if you've been granted access"))
            .contains("privado"));
        assert!(classify_failure(&lines("ERROR: Sign in to confirm your age")).contains("edad"));
        assert!(classify_failure(&lines("ERROR: [facebook] 1: You must log in to continue")).contains("iniciar sesión"));
        assert!(classify_failure(&lines("ERROR: [facebook] 1: This video is only available for registered users"))
            .contains("público"));
        assert!(classify_failure(&lines("ERROR: unable to download: HTTP Error 429: Too Many Requests"))
            .contains("429"));
        assert!(classify_failure(&lines("OSError: [Errno 28] No space left on device")).contains("espacio"));
    }

    #[test]
    fn unknown_failure_is_sanitized_and_bounded() {
        let msg = classify_failure(&lines(&format!("ERROR: algo raro \u{202E}{}", "x".repeat(1000))));
        assert!(msg.starts_with("yt-dlp terminó con un error:"));
        assert!(!msg.contains('\u{202E}'));
        assert!(msg.chars().count() < 400);
        assert_eq!(classify_failure(&[]), "yt-dlp terminó con un error sin detalles.");
    }
}
