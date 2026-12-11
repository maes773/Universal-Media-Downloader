//! Nombres de archivo seguros.
//!
//! El título de un vídeo viene de Internet y el usuario puede editarlo: antes
//! de usarlo como nombre de archivo se sanea para que sea válido en Windows
//! (y no pueda escapar de la carpeta de destino).

use crate::text::sanitize_text;

/// Longitud máxima del nombre (sin extensión), en caracteres. Deja margen
/// dentro del límite de 260 caracteres de una ruta de Windows.
pub const MAX_STEM_CHARS: usize = 120;

/// Nombre usado cuando el título queda vacío tras sanearlo.
pub const FALLBACK_STEM: &str = "Sin título";

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_forbidden(ch: char) -> bool {
    matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// Convierte un texto cualquiera en un nombre de archivo (sin extensión)
/// válido: sin caracteres prohibidos ni de control, sin puntos ni espacios al
/// final, sin nombres reservados de Windows y con longitud acotada.
pub fn sanitize_file_stem(input: &str) -> String {
    let cleaned = sanitize_text(input, usize::MAX);
    let replaced: String = cleaned.chars().map(|c| if is_forbidden(c) { '_' } else { c }).collect();
    let mut stem: String = replaced.chars().take(MAX_STEM_CHARS).collect();
    stem = stem.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    if stem.is_empty() {
        return FALLBACK_STEM.to_string();
    }
    // Los nombres reservados lo son también con extensión («con.txt»).
    let head = stem.split('.').next().unwrap_or("").trim_end().to_uppercase();
    if RESERVED.contains(&head.as_str()) {
        stem.insert(0, '_');
    }
    stem
}

/// «nombre» + 1 → «nombre (1)». Siempre cabe en el límite de longitud.
pub fn numbered_stem(stem: &str, n: u32) -> String {
    let suffix = format!(" ({n})");
    let keep = MAX_STEM_CHARS.saturating_sub(suffix.chars().count());
    let base: String = stem.chars().take(keep).collect();
    format!("{}{suffix}", base.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_characters_cannot_escape_the_folder() {
        let evil = sanitize_file_stem(r"..\..\Windows\evil");
        assert_eq!(evil, "_.._Windows_evil");
        assert!(!evil.contains(['/', '\\']));
        let s = sanitize_file_stem("a/b\\c:d*e?f\"g<h>i|j");
        assert!(!s.chars().any(is_forbidden), "{s}");
        assert_eq!(s, "a_b_c_d_e_f_g_h_i_j");
    }

    #[test]
    fn controls_bidi_and_edges_are_removed() {
        assert_eq!(sanitize_file_stem("  Un \u{202E}título\u{202C}\nraro. . "), "Un título raro");
        assert_eq!(sanitize_file_stem("..."), FALLBACK_STEM);
        assert_eq!(sanitize_file_stem(""), FALLBACK_STEM);
        assert_eq!(sanitize_file_stem("\u{202E}\u{0}"), FALLBACK_STEM);
    }

    #[test]
    fn windows_reserved_names_are_neutralised() {
        assert_eq!(sanitize_file_stem("CON"), "_CON");
        assert_eq!(sanitize_file_stem("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_stem("Console"), "Console");
    }

    #[test]
    fn length_is_bounded_and_unicode_safe() {
        let long = "á".repeat(500);
        let s = sanitize_file_stem(&long);
        assert_eq!(s.chars().count(), MAX_STEM_CHARS);
        let n = numbered_stem(&s, 12);
        assert!(n.chars().count() <= MAX_STEM_CHARS && n.ends_with(" (12)"));
    }

    #[test]
    fn numbering_appends_a_counter() {
        assert_eq!(numbered_stem("Mi vídeo", 1), "Mi vídeo (1)");
        assert_eq!(numbered_stem("Mi vídeo ", 2), "Mi vídeo (2)");
    }
}
