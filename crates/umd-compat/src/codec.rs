//! Nombres legibles y prioridad de códecs.

/// Nombre legible de un códec de vídeo. Si no se reconoce se devuelve tal cual.
pub fn video_codec_label(raw: &str) -> String {
    let l = raw.to_ascii_lowercase();
    let name = if l.starts_with("avc1") || l.starts_with("avc3") {
        "H.264"
    } else if l.starts_with("hvc1") || l.starts_with("hev1") || l.starts_with("hevc") {
        "H.265"
    } else if l.starts_with("vp09") || l.starts_with("vp9") {
        "VP9"
    } else if l.starts_with("vp08") || l == "vp8" {
        "VP8"
    } else if l.starts_with("av01") {
        "AV1"
    } else {
        return raw.to_string();
    };
    name.to_string()
}

/// Nombre legible de un códec de audio. Si no se reconoce se devuelve tal cual.
pub fn audio_codec_label(raw: &str) -> String {
    let l = raw.to_ascii_lowercase();
    let name = if l.starts_with("mp4a") {
        "AAC"
    } else if l.starts_with("opus") {
        "Opus"
    } else if l.starts_with("vorbis") {
        "Vorbis"
    } else if l.starts_with("mp3") {
        "MP3"
    } else if l.starts_with("ac-3") {
        "AC-3"
    } else if l.starts_with("ec-3") {
        "E-AC-3"
    } else if l.starts_with("flac") {
        "FLAC"
    } else {
        return raw.to_string();
    };
    name.to_string()
}

/// Orden de presentación de los códecs de vídeo (por etiqueta legible): primero
/// los de compatibilidad más amplia.
pub(crate) fn video_label_rank(label: &str) -> u8 {
    match label {
        "H.264" => 0,
        "H.265" => 1,
        "VP9" => 2,
        "AV1" => 3,
        "VP8" => 4,
        _ => 5,
    }
}

/// Orden de presentación de los códecs de audio (por etiqueta legible).
pub(crate) fn audio_label_rank(label: &str) -> u8 {
    match label {
        "AAC" => 0,
        "Opus" => 1,
        "Vorbis" => 2,
        "MP3" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_known_and_unknown_codecs() {
        assert_eq!(video_codec_label("avc1.640028"), "H.264");
        assert_eq!(video_codec_label("vp09.00.40.08"), "VP9");
        assert_eq!(video_codec_label("av01.0.12M.08"), "AV1");
        assert_eq!(video_codec_label("raro"), "raro");
        assert_eq!(audio_codec_label("mp4a.40.2"), "AAC");
        assert_eq!(audio_codec_label("opus"), "Opus");
    }

    #[test]
    fn compatible_codecs_rank_first() {
        assert!(video_label_rank("H.264") < video_label_rank("VP9"));
        assert!(video_label_rank("VP9") < video_label_rank("AV1"));
        assert!(audio_label_rank("AAC") < audio_label_rank("Opus"));
        assert!(audio_label_rank("Opus") < audio_label_rank("desconocido"));
    }
}
