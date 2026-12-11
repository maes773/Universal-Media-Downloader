//! Validación y normalización de URLs (YouTube y Facebook).
//!
//! No se intenta aceptar «cualquier cosa que yt-dlp entienda»: solo URLs de vídeo
//! (o lista de reproducción de YouTube) con un identificador válido, de los
//! servidores conocidos. El resultado es siempre una URL canónica reconstruida
//! por nosotros (sin parámetros extra: tiempo, seguimiento...), de modo que lo
//! que llega al proceso externo está completamente controlado por nosotros.

use std::fmt;

const MAX_URL_LEN: usize = 2048;

/// Servicio al que pertenece una URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    YouTube,
    Facebook,
}

impl Provider {
    /// Identificador estable usado en el modelo genérico (`MediaInfo::provider`).
    pub fn id(self) -> &'static str {
        match self {
            Provider::YouTube => "youtube",
            Provider::Facebook => "facebook",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::YouTube => "YouTube",
            Provider::Facebook => "Facebook",
        }
    }
}

/// Qué representa la URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlKind {
    Video,
    /// Lista de reproducción (solo YouTube).
    Playlist,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedUrl {
    url: String,
    provider: Provider,
    kind: UrlKind,
    /// Identificador del vídeo o de la lista; vacío en enlaces cortos de Facebook (se conoce al analizar).
    id: String,
    /// En una URL de vídeo de YouTube que también trae `list=`, el identificador de esa lista.
    playlist_hint: Option<String>,
}

impl NormalizedUrl {
    pub fn as_str(&self) -> &str {
        &self.url
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    pub fn kind(&self) -> UrlKind {
        self.kind
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Lista a la que pertenece el vídeo, si el enlace la incluía (se ignora al descargar el vídeo).
    pub fn playlist_hint(&self) -> Option<&str> {
        self.playlist_hint.as_deref()
    }

    /// URL canónica de una lista de YouTube a partir de su identificador.
    pub fn playlist_url(list_id: &str) -> Option<String> {
        is_list_id(list_id).then(|| format!("https://www.youtube.com/playlist?list={list_id}"))
    }

    /// URL canónica de un vídeo de YouTube a partir de su identificador.
    pub fn youtube_video(video_id: &str) -> Option<NormalizedUrl> {
        is_video_id(video_id).then(|| NormalizedUrl {
            url: format!("https://www.youtube.com/watch?v={video_id}"),
            provider: Provider::YouTube,
            kind: UrlKind::Video,
            id: video_id.to_string(),
            playlist_hint: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlError {
    Empty,
    TooLong,
    InvalidCharacters,
    UnsupportedScheme,
    UnsupportedHost,
    NoVideoId,
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            UrlError::Empty => "Escribe o pega una URL de YouTube o de Facebook.",
            UrlError::TooLong => "La URL es demasiado larga.",
            UrlError::InvalidCharacters => "La URL contiene espacios o caracteres no válidos.",
            UrlError::UnsupportedScheme => "Solo se admiten URLs http:// o https://.",
            UrlError::UnsupportedHost => {
                "Solo se admiten URLs de YouTube (youtube.com, youtu.be) y de Facebook (facebook.com, fb.watch)."
            }
            UrlError::NoVideoId => {
                "No se encontró un vídeo o una lista de reproducción válidos en la URL. Pega el enlace de un vídeo de YouTube o Facebook, o de una lista de YouTube."
            }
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

fn is_list_id(id: &str) -> bool {
    (2..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Identificador numérico de un vídeo de Facebook.
fn is_fb_id(id: &str) -> bool {
    (5..=20).contains(&id.len()) && id.chars().all(|c| c.is_ascii_digit())
}

/// Código de un enlace corto o compartido de Facebook.
fn is_fb_code(code: &str) -> bool {
    (4..=40).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn video(provider: Provider, url: String, id: String, playlist_hint: Option<String>) -> NormalizedUrl {
    NormalizedUrl { url, provider, kind: UrlKind::Video, id, playlist_hint }
}

fn youtube(host: &str, path: &str, query: &str) -> Result<NormalizedUrl, UrlError> {
    let id: Option<&str> = if host == "youtu.be" {
        first_segment(path)
    } else if path == "/watch" || path == "/watch/" {
        query_param(query, "v")
    } else if let Some(after) = ["/shorts/", "/live/", "/embed/", "/v/"].iter().find_map(|p| path.strip_prefix(*p)) {
        first_segment(after)
    } else if path == "/playlist" || path == "/playlist/" {
        let list = query_param(query, "list").filter(|l| is_list_id(l)).ok_or(UrlError::NoVideoId)?;
        return Ok(NormalizedUrl {
            url: format!("https://www.youtube.com/playlist?list={list}"),
            provider: Provider::YouTube,
            kind: UrlKind::Playlist,
            id: list.to_string(),
            playlist_hint: None,
        });
    } else {
        None
    };
    let id = id.filter(|id| is_video_id(id)).ok_or(UrlError::NoVideoId)?;
    let hint = query_param(query, "list").filter(|l| is_list_id(l)).map(String::from);
    Ok(video(Provider::YouTube, format!("https://www.youtube.com/watch?v={id}"), id.to_string(), hint))
}

fn facebook(host: &str, path: &str, query: &str) -> Result<NormalizedUrl, UrlError> {
    let watch = |id: &str| {
        video(Provider::Facebook, format!("https://www.facebook.com/watch/?v={id}"), id.to_string(), None)
    };
    if host == "fb.watch" {
        let code = first_segment(path).filter(|c| is_fb_code(c)).ok_or(UrlError::NoVideoId)?;
        return Ok(video(Provider::Facebook, format!("https://fb.watch/{code}/"), String::new(), None));
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        // /watch/?v=ID, /watch/live/?v=ID y /video.php?v=ID
        ["watch"] | ["watch", "live"] | ["video.php"] => {
            let id = query_param(query, "v").filter(|v| is_fb_id(v)).ok_or(UrlError::NoVideoId)?;
            Ok(watch(id))
        }
        ["reel", id] if is_fb_id(id) => Ok(video(
            Provider::Facebook,
            format!("https://www.facebook.com/reel/{id}"),
            (*id).to_string(),
            None,
        )),
        // Enlaces compartidos: se resuelven al analizar.
        ["share", kind @ ("v" | "r"), code] if is_fb_code(code) => Ok(video(
            Provider::Facebook,
            format!("https://www.facebook.com/share/{kind}/{code}/"),
            String::new(),
            None,
        )),
        // /<página>/videos/<id> y /<página>/videos/<título>/<id>
        [_, "videos", rest @ ..] if !rest.is_empty() => {
            let id = rest.last().filter(|id| is_fb_id(id)).ok_or(UrlError::NoVideoId)?;
            Ok(watch(id))
        }
        _ => Err(UrlError::NoVideoId),
    }
}

/// Valida una URL y la convierte en su forma canónica.
pub fn normalize_url(input: &str) -> Result<NormalizedUrl, UrlError> {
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
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    // Sin credenciales (user@host) ni puertos: así el host es inequívoco.
    if authority.contains('@') || authority.contains(':') {
        return Err(UrlError::UnsupportedHost);
    }
    let host = authority.to_ascii_lowercase();

    let without_fragment = tail.split_once('#').map_or(tail, |(a, _)| a);
    let (path, query) = without_fragment.split_once('?').unwrap_or((without_fragment, ""));

    match host.as_str() {
        "youtu.be" | "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            youtube(&host, path, query)
        }
        "facebook.com" | "www.facebook.com" | "m.facebook.com" | "web.facebook.com" | "mobile.facebook.com"
        | "fb.watch" => facebook(&host, path, query),
        _ => Err(UrlError::UnsupportedHost),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &str) -> String {
        normalize_url(input).unwrap().as_str().to_string()
    }

    const CANON: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    #[test]
    fn accepts_common_youtube_forms_and_canonicalizes() {
        assert_eq!(ok("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("  https://youtube.com/watch?v=dQw4w9WgXcQ&t=42s&list=PL1  "), CANON);
        assert_eq!(ok("https://m.youtube.com/watch?feature=x&v=dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("https://youtu.be/dQw4w9WgXcQ?si=abc"), CANON);
        assert_eq!(ok("youtu.be/dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("HTTP://WWW.YOUTUBE.COM/shorts/dQw4w9WgXcQ"), CANON);
        assert_eq!(ok("https://www.youtube.com/live/dQw4w9WgXcQ#frag"), CANON);
        assert_eq!(ok("https://music.youtube.com/watch?v=dQw4w9WgXcQ"), CANON);
        let n = normalize_url(CANON).unwrap();
        assert_eq!((n.id(), n.kind(), n.provider()), ("dQw4w9WgXcQ", UrlKind::Video, Provider::YouTube));
    }

    #[test]
    fn playlists_are_recognised_and_a_list_inside_a_video_link_is_only_a_hint() {
        let n = normalize_url("https://www.youtube.com/playlist?list=PLabc123_-XYZ&si=track").unwrap();
        assert_eq!((n.kind(), n.id()), (UrlKind::Playlist, "PLabc123_-XYZ"));
        assert_eq!(n.as_str(), "https://www.youtube.com/playlist?list=PLabc123_-XYZ");
        let v = normalize_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PLabc123").unwrap();
        assert_eq!((v.kind(), v.as_str(), v.playlist_hint()), (UrlKind::Video, CANON, Some("PLabc123")));
        assert_eq!(NormalizedUrl::playlist_url("PLabc123").unwrap(), "https://www.youtube.com/playlist?list=PLabc123");
        assert!(NormalizedUrl::playlist_url("a b;c").is_none());
        assert_eq!(normalize_url("https://www.youtube.com/playlist").unwrap_err(), UrlError::NoVideoId);
        assert_eq!(normalize_url("https://www.youtube.com/playlist?list=--exec=x y").unwrap_err(), UrlError::InvalidCharacters);
        assert_eq!(normalize_url("https://www.youtube.com/playlist?list=a=b").unwrap_err(), UrlError::NoVideoId);
    }

    #[test]
    fn facebook_video_forms_are_canonicalized() {
        let watch = "https://www.facebook.com/watch/?v=1234567890123";
        assert_eq!(ok("https://www.facebook.com/watch/?v=1234567890123&ref=sharing"), watch);
        assert_eq!(ok("https://m.facebook.com/watch?v=1234567890123"), watch);
        assert_eq!(ok("https://web.facebook.com/video.php?v=1234567890123"), watch);
        assert_eq!(ok("https://www.facebook.com/SomePage/videos/1234567890123/"), watch);
        assert_eq!(ok("https://www.facebook.com/SomePage/videos/mi-titulo-largo/1234567890123/?idorvanity=1"), watch);
        assert_eq!(ok("https://www.facebook.com/watch/live/?v=1234567890123"), watch);
        assert_eq!(ok("https://www.facebook.com/reel/1234567890123?s=x"), "https://www.facebook.com/reel/1234567890123");
        assert_eq!(ok("https://www.facebook.com/share/v/1AbCdEfGhI/"), "https://www.facebook.com/share/v/1AbCdEfGhI/");
        assert_eq!(ok("https://www.facebook.com/share/r/1AbCdEfGhI"), "https://www.facebook.com/share/r/1AbCdEfGhI/");
        assert_eq!(ok("https://fb.watch/aBcD123x_-/"), "https://fb.watch/aBcD123x_-/");
        let n = normalize_url(watch).unwrap();
        assert_eq!((n.provider(), n.kind(), n.id()), (Provider::Facebook, UrlKind::Video, "1234567890123"));
        assert_eq!(normalize_url("https://fb.watch/aBcD123x/").unwrap().id(), "");
    }

    #[test]
    fn rejects_other_hosts_and_tricks() {
        let e = |s: &str| normalize_url(s).unwrap_err();
        assert_eq!(e("https://vimeo.com/123"), UrlError::UnsupportedHost);
        assert_eq!(e("https://youtube.com.evil.com/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("https://facebook.com.evil.com/watch/?v=1234567890123"), UrlError::UnsupportedHost);
        assert_eq!(e("https://evilfacebook.com/watch/?v=1234567890123"), UrlError::UnsupportedHost);
        assert_eq!(e("https://evil.com/?u=youtube.com/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("https://user@www.youtube.com/watch?v=dQw4w9WgXcQ"), UrlError::UnsupportedHost);
        assert_eq!(e("https://www.facebook.com:8443/watch/?v=1234567890123"), UrlError::UnsupportedHost);
        assert_eq!(e("javascript:alert(1)"), UrlError::UnsupportedHost);
        assert_eq!(e("file:///etc/passwd"), UrlError::UnsupportedScheme);
        assert_eq!(e("ftp://youtu.be/dQw4w9WgXcQ"), UrlError::UnsupportedScheme);
    }

    #[test]
    fn rejects_bad_input() {
        let e = |s: &str| normalize_url(s).unwrap_err();
        assert_eq!(e(""), UrlError::Empty);
        assert_eq!(e("   "), UrlError::Empty);
        assert_eq!(e("https://www.youtube.com/watch?v=dQw4w9WgXcQ extra"), UrlError::InvalidCharacters);
        assert_eq!(e("https://www.youtube.com/watch?v=corto"), UrlError::NoVideoId);
        assert_eq!(e("https://www.youtube.com/watch?v=--exec=calc.e"), UrlError::NoVideoId);
        assert_eq!(e("https://www.youtube.com/@canal"), UrlError::NoVideoId);
        assert_eq!(e("https://www.facebook.com/SomePage"), UrlError::NoVideoId);
        assert_eq!(e("https://www.facebook.com/watch/?v=abc"), UrlError::NoVideoId);
        assert_eq!(e("https://www.facebook.com/SomePage/videos/titulo-sin-id"), UrlError::NoVideoId);
        assert_eq!(e("https://fb.watch/ab/"), UrlError::NoVideoId);
        assert_eq!(e("https://fb.watch/a;b=c/"), UrlError::NoVideoId);
        assert_eq!(e(&format!("https://youtu.be/{}", "a".repeat(3000))), UrlError::TooLong);
    }
}
