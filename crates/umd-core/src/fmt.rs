//! Formato de duraciones, velocidades y tiempos para mostrar en la interfaz.

pub use umd_compat::format_bytes;

/// `h:mm:ss` o `m:ss`.
pub fn format_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Velocidad en bytes por segundo, p. ej. `2.1 MiB/s`.
pub fn format_speed(bytes_per_sec: f64) -> String {
    format!("{}/s", format_bytes(bytes_per_sec.max(0.0) as u64))
}

/// Tiempo restante estimado.
pub fn format_eta(secs: u64) -> String {
    format_duration(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(3725), "1:02:05");
    }

    #[test]
    fn speed_and_eta() {
        assert_eq!(format_speed(2.5 * 1024.0 * 1024.0), "2.5 MiB/s");
        assert_eq!(format_speed(-1.0), "0 B/s");
        assert_eq!(format_eta(75), "1:15");
    }
}
