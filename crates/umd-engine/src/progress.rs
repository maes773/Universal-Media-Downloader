//! Interpretación de las líneas que imprime yt-dlp durante la descarga.

use crate::args::PROGRESS_PREFIX;

#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub status: String,
    pub downloaded: Option<u64>,
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta_secs: Option<u64>,
}

impl Progress {
    /// Fracción completada (0.0 – 1.0) de la pista actual, si se conoce el total.
    pub fn fraction(&self) -> Option<f32> {
        match (self.downloaded, self.total) {
            (Some(d), Some(t)) if t > 0 => Some((d as f64 / t as f64).clamp(0.0, 1.0) as f32),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LineEvent {
    Progress(Progress),
    /// Empieza a descargarse una pista (`[download] Destination: ...`).
    Destination(String),
    /// Postproceso (combinar pistas...). `Some` si indica el archivo final.
    Processing(Option<String>),
    Other,
}

fn number(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() || s == "NA" || s == "None" {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_progress(rest: &str) -> LineEvent {
    let parts: Vec<&str> = rest.split('|').collect();
    if parts.len() != 6 {
        return LineEvent::Other;
    }
    let total = number(parts[2]).or_else(|| number(parts[3]));
    LineEvent::Progress(Progress {
        status: parts[0].trim().to_string(),
        downloaded: number(parts[1]).map(|v| v as u64),
        total: total.map(|v| v as u64),
        speed: number(parts[4]),
        eta_secs: number(parts[5]).map(|v| v as u64),
    })
}

/// Interpreta una línea de salida (sin salto de línea final).
pub fn parse_line(line: &str) -> LineEvent {
    if let Some(rest) = line.strip_prefix(PROGRESS_PREFIX) {
        return parse_progress(rest);
    }
    if let Some(path) = line.strip_prefix("[download] Destination: ") {
        return LineEvent::Destination(path.to_string());
    }
    if let Some(rest) = line.strip_prefix("[download] ") {
        if let Some(path) = rest.strip_suffix(" has already been downloaded") {
            return LineEvent::Destination(path.to_string());
        }
    }
    if let Some(rest) = line.strip_prefix("[Merger] Merging formats into ") {
        let path = rest.trim().trim_matches('"');
        return LineEvent::Processing(Some(path.to_string()));
    }
    // `[VideoRemuxer] Remuxing video from mp4 to mkv; Destination: <ruta>`
    if let Some(rest) = line.strip_prefix("[VideoRemuxer] ") {
        if let Some((_, path)) = rest.rsplit_once("; Destination: ") {
            return LineEvent::Processing(Some(path.trim().to_string()));
        }
    }
    const POSTPROCESSORS: [&str; 5] = ["[Merger]", "[ExtractAudio]", "[VideoRemuxer]", "[Fixup", "[Metadata]"];
    if POSTPROCESSORS.iter().any(|p| line.starts_with(p)) {
        return LineEvent::Processing(None);
    }
    LineEvent::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_with_known_total() {
        let ev = parse_line("UMDP|downloading|5242880|10485760|NA|2097152.5|3");
        let LineEvent::Progress(p) = ev else { panic!("no es progreso") };
        assert_eq!(p.status, "downloading");
        assert_eq!(p.downloaded, Some(5_242_880));
        assert_eq!(p.total, Some(10_485_760));
        assert_eq!(p.speed, Some(2_097_152.5));
        assert_eq!(p.eta_secs, Some(3));
        assert_eq!(p.fraction(), Some(0.5));
    }

    #[test]
    fn falls_back_to_estimate_and_handles_na() {
        let LineEvent::Progress(p) = parse_line("UMDP|downloading|1000|NA|4000|NA|NA") else { panic!() };
        assert_eq!(p.total, Some(4000));
        assert_eq!(p.speed, None);
        assert_eq!(p.eta_secs, None);
        let LineEvent::Progress(p) = parse_line("UMDP|downloading|NA|NA|NA|NA|NA") else { panic!() };
        assert_eq!(p.fraction(), None);
    }

    #[test]
    fn malformed_progress_is_ignored() {
        assert_eq!(parse_line("UMDP|solo|tres"), LineEvent::Other);
        assert_eq!(parse_line("UMDP|a|b|c|d|e|f|g"), LineEvent::Other);
        let LineEvent::Progress(p) = parse_line("UMDP|downloading|-5|abc|NA|inf|NA") else { panic!() };
        assert_eq!(p.downloaded, None);
        assert_eq!(p.speed, None);
    }

    #[test]
    fn recognizes_destinations_and_postprocessing() {
        assert_eq!(
            parse_line("[download] Destination: C:\\v\\Titulo [id].f137.mp4"),
            LineEvent::Destination("C:\\v\\Titulo [id].f137.mp4".to_string())
        );
        assert_eq!(
            parse_line("[download] /x/a [id].mp4 has already been downloaded"),
            LineEvent::Destination("/x/a [id].mp4".to_string())
        );
        assert_eq!(
            parse_line("[Merger] Merging formats into \"/x/a [id].mp4\""),
            LineEvent::Processing(Some("/x/a [id].mp4".to_string()))
        );
        assert_eq!(
            parse_line("[VideoRemuxer] Remuxing video from mp4 to mkv; Destination: C:\\v\\a [id].mkv"),
            LineEvent::Processing(Some("C:\\v\\a [id].mkv".to_string()))
        );
        assert_eq!(parse_line("[ExtractAudio] Destination: x.m4a"), LineEvent::Processing(None));
        assert_eq!(parse_line("[youtube] Extracting URL"), LineEvent::Other);
    }
}
