//! Idiomas de las pistas de audio.
//!
//! El código de idioma viene de Internet (dato no confiable): solo se acepta
//! con la forma `es`, `es-US`, `es-419`, y se muestra con un nombre en español.

/// Normaliza un código de idioma (`ES-us` → `es-US`). `None` si no tiene una forma válida.
pub fn normalize_language(raw: &str) -> Option<String> {
    let mut parts = raw.trim().split('-');
    let base = parts.next()?;
    if !(2..=3).contains(&base.len()) || !base.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = base.to_ascii_lowercase();
    if let Some(region) = parts.next() {
        if !(2..=4).contains(&region.len()) || !region.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        out.push('-');
        out.push_str(&region.to_ascii_uppercase());
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

fn base_name(base: &str) -> Option<&'static str> {
    Some(match base {
        "en" => "Inglés",
        "es" => "Español",
        "fr" => "Francés",
        "de" => "Alemán",
        "it" => "Italiano",
        "pt" => "Portugués",
        "ru" => "Ruso",
        "ja" => "Japonés",
        "ko" => "Coreano",
        "zh" => "Chino",
        "ar" => "Árabe",
        "hi" => "Hindi",
        "bn" => "Bengalí",
        "tr" => "Turco",
        "pl" => "Polaco",
        "nl" => "Neerlandés",
        "sv" => "Sueco",
        "no" | "nb" => "Noruego",
        "da" => "Danés",
        "fi" => "Finés",
        "cs" => "Checo",
        "sk" => "Eslovaco",
        "el" => "Griego",
        "he" => "Hebreo",
        "id" => "Indonesio",
        "ms" => "Malayo",
        "th" => "Tailandés",
        "vi" => "Vietnamita",
        "uk" => "Ucraniano",
        "ro" => "Rumano",
        "hu" => "Húngaro",
        "bg" => "Búlgaro",
        "hr" => "Croata",
        "sr" => "Serbio",
        "ca" => "Catalán",
        "fa" => "Persa",
        "ta" => "Tamil",
        "te" => "Telugu",
        "ur" => "Urdu",
        "fil" => "Filipino",
        _ => return None,
    })
}

/// Nombre legible: `es-US` → «Español (US)»; un idioma desconocido se muestra con su código.
pub fn language_label(code: &str) -> String {
    let (base, region) = match code.split_once('-') {
        Some((b, r)) => (b, Some(r)),
        None => (code, None),
    };
    let name = base_name(base).map(String::from).unwrap_or_else(|| base.to_uppercase());
    match region {
        Some(r) => format!("{name} ({r})"),
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_normalised_or_rejected() {
        assert_eq!(normalize_language("ES-us").as_deref(), Some("es-US"));
        assert_eq!(normalize_language(" en ").as_deref(), Some("en"));
        assert_eq!(normalize_language("es-419").as_deref(), Some("es-419"));
        for bad in ["", "e", "english", "es_US", "es-US-x", "es-", "<b>", "../x", "e1"] {
            assert_eq!(normalize_language(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn labels_are_spanish_with_region_and_fall_back_to_the_code() {
        assert_eq!(language_label("es-US"), "Español (US)");
        assert_eq!(language_label("en"), "Inglés");
        assert_eq!(language_label("xx"), "XX");
    }
}
