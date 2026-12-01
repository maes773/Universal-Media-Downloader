//! Validación y normalización de URLs de YouTube.
//!
//! No se intenta aceptar «cualquier cosa que yt-dlp entienda»: solo URLs de
//! vídeo de YouTube con un identificador válido. El resultado es siempre la
//! URL canónica `https://www.youtube.com/watch?v=<id>`, sin parámetros extra
//! (lista de reproducción, tiempo...), de modo que lo que llega al proceso
//! externo está completamente controlado por nosotros.

use std::fmt;

const MAX_URL_LEN: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedUrl {
    url: String,
    video_id: String,
}

impl NormalizedUrl {
    pub fn as_str(&self) -> &str {
        &self.url
    }

    pub fn video_id(&self) -> &str {
        &self.video_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlError {
    Empty,
    TooLong,
    InvalidCharacters,
    UnsupportedScheme,
    UnsupportedHost,
    PlaylistOnly,
    NoVideoId,
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            UrlError::Empty => "Escribe o pega una URL de YouTube.",
            UrlError::TooLong => "La URL es demasiado larga.",
            UrlError::InvalidCharacters => "La URL contiene espacios o caracteres no válidos.",
            UrlError::UnsupportedScheme => "Solo se admiten URLs http:// o https://.",
            UrlError::UnsupportedHost => {
                "Esta versión solo admite URLs de YouTube (youtube.com, m.youtube.com, music.youtube.com o youtu.be)."
            }
            UrlError::PlaylistOnly => {
                "Esa URL es una lista de reproducción. La v0.0.1 solo descarga vídeos individuales: abre un vídeo concreto."
            }
            UrlError::NoVideoId => "No se encontró un identificador de vídeo válido en la URL.",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for UrlError {}

fn strip_scheme(s: &str) -> Result<&str, UrlError> {
    match s.find("://") {
        Some(i) => {
            let scheme = &s[..i];
            if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
                Ok(&s[i + 3..])
            } else {
                Err(UrlError::UnsupportedScheme)
            }
        }
        None => Ok(s),
    }
}

fn first_segment(path: &str) -> Option<&str> {
    let seg = path.trim_start_matches('/').split('/').next()?;
    if seg.is_empty() {
        None
    } else {
        Some(seg)
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

fn is_video_id(id: &str) -> bool {
    id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn normalize_youtube_url(input: &str) -> Result<NormalizedUrl, UrlError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(UrlError::Empty);
    }
    if s.len() > MAX_URL_LEN {
        return Err(UrlError::TooLong);
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UrlError::InvalidCharacters);
    }

    let rest = strip_scheme(s)?;
    let end = rest
        .find(['/', '?', '#'])
        .unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    // Sin credenciales (user@host) ni puertos: así el host es inequívoco.
    if authority.contains('@') || authority.contains(':') {
        return Err(UrlError::UnsupportedHost);
    }
    let host = authority.to_ascii_lowercase();

    let without_fragment = tail.split_once('#').map_or(tail, |(a, _)| a);
    let (path, query) = without_fragment
        .split_once('?')
        .unwrap_or((without_fragment, ""));

    let id: Option<&str> = match host.as_str() {
        "youtu.be" => first_segment(path),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            if path == "/watch" || path == "/watch/" {
                query_param(query, "v")
            } else if let Some(after) = ["/shorts/", "/live/", "/embed/", "/v/"]
                .iter()
                .find_map(|prefix| path.strip_prefix(*prefix))
            {
                first_segment(after)
            } else if path == "/playlist" {
                return Err(UrlError::PlaylistOnly);
            } else {
                None
            }
        }
        _ => return Err(UrlError::UnsupportedHost),
    };

    let id = id.filter(|id| is_video_id(id)).ok_or(UrlError::NoVideoId)?;
    Ok(NormalizedUrl {
        url: format!("https://www.youtube.com/watch?v={id}"),
        video_id: id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &str) -> String {
        normalize_youtube_url(input).unwrap().as_str().to_string()
    }

    const CANON: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    #[test]
    fn accepts_common_forms_and_canonicalizes() {
        assert_eq!(ok("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("  https://youtube.com/watch?v=dQw4w9WgXcQ&t=42s&list=PL1  "), CANON);
        assert_eq!(ok("https://m.youtube.com/watch?feature=x&v=dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("https://youtu.be/dQw4w9WgXcQ?si=abc"), CANON);
        assert_eq!(ok("youtu.be/dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("HTTP://WWW.YOUTUBE.COM/shorts/dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("https://www.youtube.com/live/dQw4w9WgXcQ#frag"), CANON);
        assert_eq!(ok("https://music.youtube.com/watch?v=dQw4w9WgXcQ"), CANON);
        assert_eq!(normalize_youtube_url(CANON).unwrap().video_id(), "dQw4w9WgXcQ");
    }

    #[test]
    fn rejects_other_hosts_and_tricks() {
        let e = |s: &str| normalize_youtube_url(s).unwrap_err();
        assert_eq!(e("https://vimeo.com/123"), UrlError::UnsupportedHost);
        assert_eq!(e("https://youtube.com.evil.com/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("https://evil.com/?u=youtube.com/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("https://user@www.youtube.com/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("https://www.youtube.com:8443/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("javascript:alert(1)"), UrlError::UnsupportedHost);
        assert_eq!(e("file:///etc/passwd"), UrlError::UnsupportedScheme);
        assert_eq!(e("ftp://youtu.be/dQw4w9WgXcQ"), UrlError::UnsupportedScheme);
    }

    #[test]
    fn rejects_bad_input() {
        let e = |s: &str| normalize_youtube_url(s).unwrap_err();
        assert_eq!(e(""), UrlError::Empty);
        assert_eq!(e("   "), UrlError::Empty);
        assert_eq!(e("https://www.youtube.com/watch?v=dQw4w9WgXcQ extra"), UrlError::InvalidCharacters);
        assert_eq!(e("https://www.youtube.com/watch?v=corto"), UrlError::NoVideoId);
        assert_eq!(e("https://www.youtube.com/watch?v=--exec=calc.e"), UrlError::NoVideoId);
        assert_eq!(e("https://www.youtube.com/@canal"), UrlError::NoVideoId);
        assert_eq!(e("https://www.youtube.com/playlist?list=PL123"), UrlError::PlaylistOnly);
        assert_eq!(e(&format!("https://youtu.be/{}", "a".repeat(3000))), UrlError::TooLong);
    }
}
