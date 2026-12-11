//! Utilidades de texto: saneado de datos no confiables y formato legible.

fn is_invisible_or_bidi(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Sanea un texto procedente de Internet (título, canal...): elimina
/// caracteres de control y de dirección de texto (usados para suplantar),
/// colapsa espacios y limita la longitud a `max_chars` caracteres.
pub fn sanitize_text(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut last_was_space = true;
    let mut truncated = false;
    for ch in input.chars() {
        if is_invisible_or_bidi(ch) {
            continue;
        }
        let ch = if ch.is_control() || ch.is_whitespace() { ' ' } else { ch };
        if ch == ' ' {
            if last_was_space {
                continue;
            }
            last_was_space = true;
        } else {
            last_was_space = false;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    if truncated {
        out.push('…');
    }
    out
}

/// Un identificador de formato es seguro si solo contiene `[A-Za-z0-9._-]`,
/// no empieza por `-` y tiene entre 1 y 64 caracteres. Así no puede contener
/// operadores del selector de yt-dlp (`+`, `/`, `,`, `[`...) ni parecer una opción.
pub fn is_valid_format_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub const MAX_SELECTOR_PARTS: usize = 20;

/// Un selector es válido si son de 1 a [`MAX_SELECTOR_PARTS`] identificadores seguros unidos con `+`
/// (vídeo + una pista de audio por idioma).
pub fn is_valid_selector(selector: &str) -> bool {
    let parts: Vec<&str> = selector.split('+').collect();
    (1..=MAX_SELECTOR_PARTS).contains(&parts.len()) && parts.iter().all(|p| is_valid_format_id(p))
}

/// Tamaño legible con unidades binarias (como yt-dlp).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_control_bidi_and_collapses() {
        assert_eq!(sanitize_text("a\u{202E}b\n\n  c\t", 100), "ab c");
        assert_eq!(sanitize_text("   ", 10), "");
    }

    #[test]
    fn sanitize_truncates_with_ellipsis() {
        assert_eq!(sanitize_text("abcdefgh", 4), "abcd…");
        assert_eq!(sanitize_text("abcd", 4), "abcd");
    }

    #[test]
    fn format_id_rejects_selector_operators() {
        assert!(is_valid_format_id("137"));
        assert!(is_valid_format_id("hls-1080p"));
        assert!(is_valid_format_id("251-drc"));
        assert!(!is_valid_format_id(""));
        assert!(!is_valid_format_id("-f"));
        assert!(!is_valid_format_id("137+140"));
        assert!(!is_valid_format_id("a/b"));
        assert!(!is_valid_format_id("a b"));
    }

    #[test]
    fn selector_accepts_one_or_two_ids() {
        assert!(is_valid_selector("18"));
        assert!(is_valid_selector("137+140"));
        assert!(is_valid_selector("1+2+3"));
        assert!(!is_valid_selector(&vec!["1"; 21].join("+")));
        assert!(!is_valid_selector("137+"));
        assert!(!is_valid_selector("bv*+ba"));
    }

    #[test]
    fn bytes_are_formatted() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
    }
}
