//! Selección en cascada del archivo final.
//!
//! El usuario elige, de arriba abajo: modo → contenedor → resolución →
//! códec de vídeo → códec de audio, y marca los idiomas de audio que quiere
//! (checklist). Los FPS no se eligen: siempre son los originales (los más altos
//! que la fuente publica para esa resolución). Cada lista contiene únicamente valores
//! que **existen en la fuente** y que son **compatibles con lo elegido antes**;
//! lo incompatible no se ofrece. No hay recodificación: los valores de
//! resolución, FPS y códecs son los que la fuente publica, y el contenedor se
//! obtiene combinando o remuxando pistas originales con FFmpeg.
//!
//! Excepción explícita: para el vídeo se pueden ofrecer los códecs de
//! [`RECODE_TARGETS`] aunque la fuente no los tenga (p. ej. H.264 a 2160p, que
//! YouTube solo publica en VP9/AV1). Esas opciones requieren **recodificar** y
//! se marcan como tales en las listas y en el resumen.

use crate::language::language_label;
use crate::codec::{audio_codec_label, audio_label_rank, video_codec_label, video_label_rank};
use crate::model::{MediaFormat, MediaInfo, StreamKind};
use crate::plan::{
    bitrate_key, fps_key, fps_label, join, kbps_label, resolution_label, size_label, source_label,
    DownloadOption, OptionKind,
};
use crate::text::is_valid_format_id;

/// Contenedores que se pueden producir cuando hay vídeo, por orden de presentación.
const VIDEO_CONTAINERS: [&str; 4] = ["mp4", "mkv", "webm", "avi"];

/// Códecs de vídeo a los que UMD sabe recodificar con FFmpeg (libx264 / libx265).
pub const RECODE_TARGETS: [&str; 2] = ["H.264", "H.265"];

const UNKNOWN_CODEC: &str = "Desconocido";

/// Etiqueta de códec de los formatos combinados cuya fuente no declara códecs (p. ej. `hd`/`sd` de
/// Facebook). Solo se ofrecen tal cual (o pasados a MKV): sin saber qué llevan dentro no se puede
/// garantizar que otro contenedor los admita ni recodificarlos con criterio.
pub const SOURCE_CODEC: &str = "Original";

const AVI_NOTE: &str = "AVI es un contenedor antiguo: H.264 + AAC funciona en VLC y reproductores modernos, pero algunos equipos o editores pueden no reproducirlo bien.";
const H265_NOTE: &str = "H.265 es mucho más lento de recodificar y no todos los reproductores lo abren.";
const VP9_MP4_NOTE: &str = "VP9 dentro de MP4 es válido, pero algunos reproductores no lo soportan.";

/// ¿Admite el contenedor este códec de vídeo (etiqueta legible) copiándolo tal cual?
pub fn container_supports_video(container: &str, codec_label: &str) -> bool {
    match container {
        "mkv" => true,
        "mp4" => matches!(codec_label, "H.264" | "H.265" | "VP9" | "AV1"),
        "webm" => matches!(codec_label, "VP8" | "VP9" | "AV1"),
        "avi" => codec_label == "H.264",
        _ => false,
    }
}

/// ¿Admite el contenedor este códec de audio (etiqueta legible) copiándolo tal cual?
pub fn container_supports_audio(container: &str, codec_label: &str) -> bool {
    match container {
        "mkv" => true,
        "mp4" => matches!(codec_label, "AAC" | "MP3"),
        "webm" => matches!(codec_label, "Opus" | "Vorbis"),
        "avi" => matches!(codec_label, "AAC" | "MP3" | "AC-3"),
        // Solo audio: contenedores de la propia fuente.
        "m4a" => matches!(codec_label, "AAC" | "MP3"),
        _ => false,
    }
}

/// ¿Admite el contenedor varias pistas de audio (varios idiomas) en un mismo archivo?
/// AVI no: se queda con una sola.
pub fn container_supports_multi_audio(container: &str) -> bool {
    matches!(container, "mkv" | "mp4" | "webm")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DownloadMode {
    #[default]
    VideoAudio,
    VideoOnly,
    AudioOnly,
}

impl DownloadMode {
    pub const ALL: [DownloadMode; 3] = [Self::VideoAudio, Self::VideoOnly, Self::AudioOnly];

    pub fn key(self) -> &'static str {
        match self {
            Self::VideoAudio => "video_audio",
            Self::VideoOnly => "video_only",
            Self::AudioOnly => "audio_only",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::VideoAudio => "Vídeo + audio",
            Self::VideoOnly => "Solo vídeo",
            Self::AudioOnly => "Solo audio",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }
}

/// Niveles de la cascada, en orden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Mode,
    Container,
    Height,
    VideoCodec,
    AudioCodec,
}

impl Level {
    /// Convierte el índice numérico que usa la interfaz (0..=4).
    pub fn from_index(i: i32) -> Option<Self> {
        Some(match i {
            0 => Self::Mode,
            1 => Self::Container,
            2 => Self::Height,
            3 => Self::VideoCodec,
            4 => Self::AudioCodec,
            _ => return None,
        })
    }
}

/// Lo que el usuario ha elegido hasta ahora. `None` significa «sin elegir»:
/// se usa el valor por defecto de ese nivel.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Selection {
    pub mode: DownloadMode,
    pub container: Option<String>,
    pub height: Option<u32>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    /// Idiomas de audio marcados (códigos). Vacío = el idioma por defecto.
    pub languages: Vec<String>,
}

/// Opciones de un desplegable. `values` son los valores internos y `labels`
/// los textos para mostrar, en el mismo orden.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChoiceList {
    pub values: Vec<String>,
    pub labels: Vec<String>,
    pub selected: Option<usize>,
}

impl ChoiceList {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn new(values: Vec<String>, labels: Vec<String>, selected: usize) -> Self {
        debug_assert_eq!(values.len(), labels.len());
        let selected = (!values.is_empty()).then_some(selected.min(values.len() - 1));
        Self { values, labels, selected }
    }
}

/// Checklist de idiomas de audio. Vacía si el vídeo no ofrece al menos dos idiomas
/// compatibles con el contenedor elegido.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanguageChoices {
    pub values: Vec<String>,
    pub labels: Vec<String>,
    pub checked: Vec<bool>,
    /// El contenedor admite marcar varios; si no (AVI, solo audio), marcar uno desmarca el resto.
    pub multi: bool,
}

impl LanguageChoices {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn checked_values(&self) -> Vec<String> {
        self.values.iter().zip(&self.checked).filter(|(_, c)| **c).map(|(v, _)| v.clone()).collect()
    }
}

/// Resultado de aplicar una selección: las listas válidas en cada nivel, la
/// selección ya normalizada y la descarga concreta resultante.
#[derive(Debug, Clone, PartialEq)]
pub struct Choices {
    pub selection: Selection,
    pub modes: ChoiceList,
    pub containers: ChoiceList,
    pub heights: ChoiceList,
    pub vcodecs: ChoiceList,
    pub acodecs: ChoiceList,
    pub languages: LanguageChoices,
    /// `None` solo si la fuente no ofrece nada descargable.
    pub option: Option<DownloadOption>,
}

impl Choices {
    /// Selección resultante de elegir `index` en el desplegable `level`.
    /// Los niveles inferiores se conservan; `choose` descarta los que dejen de ser válidos.
    pub fn selection_with(&self, level: Level, index: usize) -> Selection {
        let mut sel = self.selection.clone();
        let list = match level {
            Level::Mode => &self.modes,
            Level::Container => &self.containers,
            Level::Height => &self.heights,
            Level::VideoCodec => &self.vcodecs,
            Level::AudioCodec => &self.acodecs,
        };
        let Some(value) = list.values.get(index) else {
            return sel;
        };
        match level {
            Level::Mode => {
                if let Some(mode) = DownloadMode::from_key(value) {
                    sel.mode = mode;
                }
            }
            Level::Container => sel.container = Some(value.clone()),
            Level::Height => sel.height = value.parse().ok(),
            Level::VideoCodec => sel.vcodec = Some(value.clone()),
            Level::AudioCodec => sel.acodec = Some(value.clone()),
        }
        sel
    }

    /// Selección resultante de marcar o desmarcar el idioma `index` de la checklist.
    /// Siempre queda al menos uno marcado; sin soporte multipista, marcar uno desmarca los demás.
    pub fn toggle_language(&self, index: usize) -> Selection {
        let mut sel = self.selection.clone();
        let Some(value) = self.languages.values.get(index) else {
            return sel;
        };
        let mut chosen = self.languages.checked_values();
        if !self.languages.multi {
            chosen = vec![value.clone()];
        } else if let Some(pos) = chosen.iter().position(|l| l == value) {
            if chosen.len() > 1 {
                chosen.remove(pos);
            }
        } else {
            chosen.push(value.clone());
        }
        sel.languages = chosen;
        sel
    }

    fn empty(selection: Selection) -> Self {
        Self {
            selection,
            modes: ChoiceList::default(),
            containers: ChoiceList::default(),
            heights: ChoiceList::default(),
            vcodecs: ChoiceList::default(),
            acodecs: ChoiceList::default(),
            languages: LanguageChoices::default(),
            option: None,
        }
    }
}

/// Una combinación concreta de pistas de la fuente.
struct Candidate<'a> {
    video: Option<&'a MediaFormat>,
    audio: Option<&'a MediaFormat>,
    height: Option<u32>,
    fps: u32,
    /// Códec de vídeo del archivo final (el de destino si `recode`).
    vlabel: Option<String>,
    alabel: Option<String>,
    /// El vídeo hay que recodificarlo (la pista fuente tiene otro códec).
    recode: bool,
    score: u64,
}

fn vlabel_of(f: &MediaFormat) -> String {
    f.vcodec.as_deref().map(video_codec_label).unwrap_or_else(|| UNKNOWN_CODEC.to_string())
}

fn alabel_of(f: &MediaFormat) -> String {
    f.acodec.as_deref().map(audio_codec_label).unwrap_or_else(|| UNKNOWN_CODEC.to_string())
}

/// Formas de obtener el vídeo `v` en `container`: tal cual (`false`) o recodificado a un
/// códec de destino (`true`).
fn video_variants(v: &MediaFormat, container: &str) -> Vec<(String, bool)> {
    let own = vlabel_of(v);
    let mut out = Vec::new();
    if container_supports_video(container, &own) {
        out.push((own.clone(), false));
    }
    for target in RECODE_TARGETS {
        if target != own && container_supports_video(container, target) {
            out.push((target.to_string(), true));
        }
    }
    out
}

/// Qué idioma de audio se usa como pista principal al generar combinaciones.
#[derive(Clone, Copy)]
struct LangFilter<'l> {
    /// Idioma de la pista principal; `None` si el vídeo no ofrece varios idiomas.
    primary: Option<&'l str>,
    /// ¿Valen los formatos combinados de la fuente? (su audio es el original)
    allow_muxed: bool,
}

impl LangFilter<'_> {
    const NONE: LangFilter<'static> = LangFilter { primary: None, allow_muxed: true };

    fn accepts(&self, audio: &MediaFormat) -> bool {
        self.primary.map_or(true, |p| audio.language.as_deref() == Some(p))
    }
}

/// Todas las combinaciones que se pueden producir en `mode` y `container`.
fn candidates<'a>(
    formats: &[&'a MediaFormat],
    mode: DownloadMode,
    container: &str,
    lang: LangFilter<'_>,
) -> Vec<Candidate<'a>> {
    let of_kind = |kind: StreamKind| formats.iter().copied().filter(move |f| f.kind == kind);
    let mut out = Vec::new();

    match mode {
        DownloadMode::AudioOnly => {
            for a in of_kind(StreamKind::Audio).filter(|a| a.container == container && lang.accepts(a)) {
                out.push(Candidate {
                    video: None,
                    audio: Some(a),
                    height: None,
                    fps: 0,
                    vlabel: None,
                    alabel: Some(alabel_of(a)),
                    recode: false,
                    score: u64::from(bitrate_key(a)),
                });
            }
        }
        DownloadMode::VideoOnly => {
            for v in of_kind(StreamKind::Video).filter(|v| v.height.is_some()) {
                for (vl, recode) in video_variants(v, container) {
                    out.push(Candidate {
                        video: Some(v),
                        audio: None,
                        height: v.height,
                        fps: fps_key(v),
                        vlabel: Some(vl),
                        alabel: None,
                        recode,
                        score: u64::from(bitrate_key(v)),
                    });
                }
            }
        }
        DownloadMode::VideoAudio => {
            for v in of_kind(StreamKind::Video).filter(|v| v.height.is_some()) {
                for (vl, recode) in video_variants(v, container) {
                    for a in of_kind(StreamKind::Audio).filter(|a| lang.accepts(a)) {
                        let al = alabel_of(a);
                        if container_supports_audio(container, &al) {
                            out.push(Candidate {
                                video: Some(v),
                                audio: Some(a),
                                height: v.height,
                                fps: fps_key(v),
                                vlabel: Some(vl.clone()),
                                alabel: Some(al),
                                recode,
                                score: u64::from(bitrate_key(v)) + u64::from(bitrate_key(a)),
                            });
                        }
                    }
                }
            }
            // Formatos combinados sin códecs declarados: solo en su propio contenedor o en MKV.
            for m in of_kind(StreamKind::Muxed).filter(|m| {
                lang.allow_muxed
                    && m.vcodec.is_none()
                    && m.acodec.is_none()
                    && (m.container == container || container == "mkv")
            }) {
                out.push(Candidate {
                    video: Some(m),
                    audio: None,
                    height: Some(m.height.unwrap_or(0)),
                    fps: fps_key(m),
                    vlabel: Some(SOURCE_CODEC.to_string()),
                    alabel: Some(SOURCE_CODEC.to_string()),
                    recode: false,
                    score: u64::from(bitrate_key(m)),
                });
            }
            // Formatos que la fuente ya entrega con vídeo y audio juntos.
            for m in of_kind(StreamKind::Muxed)
                .filter(|m| lang.allow_muxed && m.height.is_some() && m.acodec.is_some())
            {
                let (vl, al) = (vlabel_of(m), alabel_of(m));
                if container_supports_video(container, &vl) && container_supports_audio(container, &al) {
                    out.push(Candidate {
                        video: Some(m),
                        audio: None,
                        height: m.height,
                        fps: fps_key(m),
                        vlabel: Some(vl),
                        alabel: Some(al),
                        recode: false,
                        score: u64::from(bitrate_key(m)),
                    });
                }
            }
        }
    }
    out
}

/// Contenedores en los que `mode` produce al menos una combinación.
fn containers_for(formats: &[&MediaFormat], mode: DownloadMode) -> Vec<String> {
    let universe: Vec<String> = match mode {
        DownloadMode::AudioOnly => {
            let mut v: Vec<String> = Vec::new();
            for a in formats.iter().filter(|f| f.kind == StreamKind::Audio) {
                if !v.contains(&a.container) {
                    v.push(a.container.clone());
                }
            }
            v.sort_by_key(|c| (c != "m4a", c.clone()));
            v
        }
        _ => VIDEO_CONTAINERS.iter().map(|c| c.to_string()).collect(),
    };
    universe
        .into_iter()
        .filter(|c| !candidates(formats, mode, c, LangFilter::NONE).is_empty())
        .collect()
}

/// Idiomas de audio con pista compatible con `container`, el por defecto primero y el resto por nombre.
/// Vacío si hay menos de dos (no hay nada que elegir).
fn language_universe(formats: &[&MediaFormat], mode: DownloadMode, container: &str) -> Vec<String> {
    if mode == DownloadMode::VideoOnly {
        return Vec::new();
    }
    let mut langs: Vec<(String, bool)> = Vec::new();
    for a in formats.iter().filter(|f| f.kind == StreamKind::Audio) {
        let Some(code) = a.language.as_ref() else { continue };
        let fits = if mode == DownloadMode::AudioOnly {
            a.container == container
        } else {
            container_supports_audio(container, &alabel_of(a))
        };
        if !fits {
            continue;
        }
        match langs.iter_mut().find(|(c, _)| c == code) {
            Some(entry) => entry.1 |= a.audio_default,
            None => langs.push((code.clone(), a.audio_default)),
        }
    }
    if langs.len() < 2 {
        return Vec::new();
    }
    langs.sort_by_key(|(code, default)| (!*default, language_label(code), code.clone()));
    // Si la fuente no marca ninguno como original, el primero por nombre actúa de por defecto.
    langs.into_iter().map(|(c, _)| c).collect()
}

/// Etiquetas de códec de audio que `lang` ofrece en `container` (para exigir el mismo códec en todas las pistas).
fn audio_labels_of(formats: &[&MediaFormat], mode: DownloadMode, container: &str, lang: &str) -> Vec<String> {
    let mut v: Vec<String> = formats
        .iter()
        .filter(|f| f.kind == StreamKind::Audio && f.language.as_deref() == Some(lang))
        .filter(|f| {
            if mode == DownloadMode::AudioOnly {
                f.container == container
            } else {
                container_supports_audio(container, &alabel_of(f))
            }
        })
        .map(|f| alabel_of(f))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Valores distintos y ordenados.
fn distinct<T: Ord>(items: impl Iterator<Item = T>) -> Vec<T> {
    let mut v: Vec<T> = items.collect();
    v.sort();
    v.dedup();
    v
}

/// Posición del valor pedido si sigue siendo válido; si no, la del valor por defecto.
fn pick<T: PartialEq>(values: &[T], requested: Option<&T>, default: usize) -> usize {
    requested
        .and_then(|r| values.iter().position(|v| v == r))
        .unwrap_or_else(|| default.min(values.len().saturating_sub(1)))
}

fn strings<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// Aplica `requested` sobre lo que ofrece `info` y devuelve las listas válidas
/// de cada nivel, la selección normalizada y la descarga resultante.
pub fn choose(info: &MediaInfo, requested: &Selection) -> Choices {
    let formats: Vec<&MediaFormat> = info.formats.iter().filter(|f| is_valid_format_id(&f.id)).collect();

    let available: Vec<(DownloadMode, Vec<String>)> = DownloadMode::ALL
        .into_iter()
        .map(|m| (m, containers_for(&formats, m)))
        .filter(|(_, c)| !c.is_empty())
        .collect();
    if available.is_empty() {
        return Choices::empty(requested.clone());
    }

    // Modo.
    let mode_values: Vec<&DownloadMode> = available.iter().map(|(m, _)| m).collect();
    let mi = pick(&mode_values, Some(&&requested.mode), 0);
    let (mode, container_values) = (available[mi].0, &available[mi].1);
    let modes = ChoiceList::new(
        available.iter().map(|(m, _)| m.key().to_string()).collect(),
        available.iter().map(|(m, _)| m.label().to_string()).collect(),
        mi,
    );

    // Contenedor (por defecto MP4 si existe).
    let default_container = container_values.iter().position(|c| c == "mp4").unwrap_or(0);
    let ci = pick(container_values, requested.container.as_ref(), default_container);
    let container = container_values[ci].clone();
    let containers = ChoiceList::new(
        container_values.clone(),
        container_values.iter().map(|c| c.to_uppercase()).collect(),
        ci,
    );
    // Idiomas de audio: el primero de la lista es el por defecto. Sin soporte multipista
    // (AVI, solo audio) solo se conserva un idioma.
    let universe = language_universe(&formats, mode, &container);
    let multi = mode == DownloadMode::VideoAudio && container_supports_multi_audio(&container);
    let mut chosen_langs: Vec<String> = universe.iter().filter(|l| requested.languages.contains(l)).cloned().collect();
    if chosen_langs.is_empty() && !universe.is_empty() {
        chosen_langs.push(universe[0].clone());
    }
    if !multi {
        chosen_langs.truncate(1);
    }
    // Todas las pistas elegidas deben compartir códec de audio; un idioma que no comparta
    // ninguno con los anteriores se descarta.
    let mut common: Vec<String> = Vec::new();
    let mut valid_langs: Vec<String> = Vec::new();
    for l in &chosen_langs {
        let labels = audio_labels_of(&formats, mode, &container, l);
        if valid_langs.is_empty() {
            common = labels;
            valid_langs.push(l.clone());
        } else {
            let both: Vec<String> = common.iter().filter(|c| labels.contains(c)).cloned().collect();
            if !both.is_empty() {
                common = both;
                valid_langs.push(l.clone());
            }
        }
    }
    let primary = valid_langs.first().map(String::as_str);
    let default_lang = universe.first().map(String::as_str);
    let only_default = valid_langs.len() == 1 && Some(valid_langs[0].as_str()) == default_lang;
    let lang_filter = LangFilter { primary, allow_muxed: universe.is_empty() || only_default };
    let languages = LanguageChoices {
        labels: universe.iter().map(|l| language_label(l)).collect(),
        checked: universe.iter().map(|l| valid_langs.contains(l)).collect(),
        values: universe.clone(),
        multi,
    };

    let pool = candidates(&formats, mode, &container, lang_filter);

    let mut selection = Selection {
        mode,
        container: Some(container.clone()),
        languages: valid_langs.clone(),
        ..Selection::default()
    };
    let (mut heights, mut vcodecs, mut acodecs) = (ChoiceList::default(), ChoiceList::default(), ChoiceList::default());
    let mut pool: Vec<&Candidate> = pool.iter().collect();

    if mode != DownloadMode::AudioOnly {
        // Resolución (por defecto la mayor).
        let hs = distinct(pool.iter().filter_map(|c| c.height));
        let hi = pick(&hs, requested.height.as_ref(), usize::MAX);
        let h = hs[hi];
        let height_labels = hs.iter().map(|h| if *h == 0 { "Calidad estándar".to_string() } else { format!("{h}p") });
        heights = ChoiceList::new(strings(&hs), height_labels.collect(), hi);
        selection.height = Some(h);
        pool.retain(|c| c.height == Some(h));

        // FPS: no se eligen; se conservan los originales (los más altos de esta resolución).
        let top_fps = pool.iter().map(|c| c.fps).max().unwrap_or(0);
        pool.retain(|c| c.fps == top_fps);

        // Códec de vídeo. Por defecto, el de compatibilidad más amplia **que no obligue a
        // recodificar**; los que sí obligan se marcan en la lista.
        let mut vs: Vec<String> = distinct(pool.iter().filter_map(|c| c.vlabel.clone()));
        vs.sort_by_key(|l| (video_label_rank(l), l.clone()));
        let is_native = |l: &str| pool.iter().any(|c| c.vlabel.as_deref() == Some(l) && !c.recode);
        let default_vi = vs.iter().position(|l| is_native(l)).unwrap_or(0);
        let vi = pick(&vs, requested.vcodec.as_ref(), default_vi);
        let v = vs[vi].clone();
        let vlabels: Vec<String> =
            vs.iter().map(|l| if is_native(l) { l.clone() } else { format!("{l} · recodificar") }).collect();
        vcodecs = ChoiceList::new(vs, vlabels, vi);
        pool.retain(|c| c.vlabel.as_deref() == Some(v.as_str()));
        selection.vcodec = Some(v);
    }

    if mode != DownloadMode::VideoOnly {
        // Códec de audio (por defecto el de compatibilidad más amplia). Con varios idiomas,
        // solo los códecs que todos tienen.
        let mut audio: Vec<String> = distinct(pool.iter().filter_map(|c| c.alabel.clone()));
        if valid_langs.len() > 1 {
            audio.retain(|l| common.contains(l));
        }
        audio.sort_by_key(|l| (audio_label_rank(l), l.clone()));
        if audio.is_empty() {
            return Choices::empty(requested.clone());
        }
        let ai = pick(&audio, requested.acodec.as_ref(), 0);
        let a = audio[ai].clone();
        acodecs = ChoiceList::new(audio.clone(), audio, ai);
        pool.retain(|c| c.alabel.as_deref() == Some(a.as_str()));
        selection.acodec = Some(a);
    }

    let option = pool.iter().max_by_key(|c| (!c.recode, c.score)).map(|c| {
        // Pistas de audio de los demás idiomas: la mejor de cada una con el mismo códec.
        let extras: Vec<&MediaFormat> = if c.video.is_some_and(|v| v.kind == StreamKind::Video) {
            valid_langs
                .iter()
                .skip(1)
                .filter_map(|l| {
                    formats
                        .iter()
                        .copied()
                        .filter(|f| f.kind == StreamKind::Audio && f.language.as_deref() == Some(l.as_str()))
                        .filter(|f| Some(alabel_of(f)) == c.alabel)
                        .max_by_key(|f| bitrate_key(f))
                })
                .collect()
        } else {
            Vec::new()
        };
        let audio_names: Vec<String> =
            if languages.is_empty() { Vec::new() } else { valid_langs.iter().map(|l| language_label(l)).collect() };
        build_option(c, mode, &container, &extras, &audio_names)
    });
    Choices { selection, modes, containers, heights, vcodecs, acodecs, languages, option }
}

/// Valor de «resolución máxima» que significa «la mejor disponible».
pub const PLAYLIST_BEST: u32 = 0;

/// Resoluciones máximas que se ofrecen para una lista de reproducción.
const PLAYLIST_HEIGHTS: [u32; 9] = [PLAYLIST_BEST, 2160, 1440, 1080, 720, 480, 360, 240, 144];

/// Listas de opciones para descargar una lista de reproducción entera. Cada vídeo ofrece formatos
/// distintos, así que aquí solo se eligen cosas que valen para todos: contenido, contenedor y
/// resolución máxima. Los códecs son siempre los que no obligan a recodificar.
pub fn playlist_choices(requested: &Selection) -> Choices {
    let mode = if requested.mode == DownloadMode::AudioOnly { DownloadMode::AudioOnly } else { DownloadMode::VideoAudio };
    let modes = ChoiceList::new(
        [DownloadMode::VideoAudio, DownloadMode::AudioOnly].iter().map(|m| m.key().to_string()).collect(),
        [DownloadMode::VideoAudio, DownloadMode::AudioOnly].iter().map(|m| m.label().to_string()).collect(),
        usize::from(mode == DownloadMode::AudioOnly),
    );
    let container_values: Vec<String> = if mode == DownloadMode::AudioOnly {
        ["m4a", "webm"].iter().map(|c| c.to_string()).collect()
    } else {
        VIDEO_CONTAINERS.iter().map(|c| c.to_string()).collect()
    };
    let ci = pick(&container_values, requested.container.as_ref(), 0);
    let container = container_values[ci].clone();
    let containers =
        ChoiceList::new(container_values.clone(), container_values.iter().map(|c| c.to_uppercase()).collect(), ci);

    let mut selection =
        Selection { mode, container: Some(container), ..Selection::default() };
    let mut heights = ChoiceList::default();
    if mode == DownloadMode::VideoAudio {
        let values: Vec<u32> = PLAYLIST_HEIGHTS.to_vec();
        let hi = pick(&values, requested.height.as_ref(), 0);
        heights = ChoiceList::new(
            strings(&values),
            values
                .iter()
                .map(|h| if *h == PLAYLIST_BEST { "Mejor disponible".to_string() } else { format!("Hasta {h}p") })
                .collect(),
            hi,
        );
        selection.height = Some(values[hi]);
    }
    Choices {
        selection,
        modes,
        containers,
        heights,
        vcodecs: ChoiceList::default(),
        acodecs: ChoiceList::default(),
        languages: LanguageChoices::default(),
        option: None,
    }
}

/// Los selectores de un vídeo concreto de una lista, partiendo de lo elegido en [`playlist_choices`]:
/// el contenedor pedido, la mayor resolución que no pase del máximo (o la más baja si todas lo
/// pasan) y el idioma por defecto. Si el vídeo no puede producir lo pedido, `choose` cae en sus
/// valores por defecto: así siempre hay un punto de partida válido que el usuario puede cambiar.
pub fn playlist_item_choices(info: &MediaInfo, sel: &Selection) -> Choices {
    let base = Selection { mode: sel.mode, container: sel.container.clone(), ..Selection::default() };
    let first = choose(info, &base);
    if sel.mode == DownloadMode::AudioOnly || first.option.is_none() {
        return first;
    }
    let available: Vec<u32> = first.heights.values.iter().filter_map(|h| h.parse().ok()).collect();
    let cap = sel.height.unwrap_or(PLAYLIST_BEST);
    let height = if cap == PLAYLIST_BEST {
        available.iter().copied().max()
    } else {
        available.iter().copied().filter(|h| *h <= cap).max().or_else(|| available.iter().copied().min())
    };
    choose(info, &Selection { height, ..base })
}

/// La descarga de un vídeo de una lista con la configuración general. Nunca recodifica: si hiciera
/// falta (o el vídeo no puede producir el contenedor pedido), devuelve el motivo.
pub fn playlist_item_option(info: &MediaInfo, sel: &Selection) -> Result<DownloadOption, String> {
    let chosen = playlist_item_choices(info, sel);
    let Some(option) = chosen.option else {
        return Err("no ofrece formatos descargables".to_string());
    };
    if chosen.selection.mode != sel.mode || (sel.container.is_some() && chosen.selection.container != sel.container) {
        let wanted = sel.container.as_deref().unwrap_or("el contenedor elegido").to_uppercase();
        return Err(format!("no se puede guardar como {wanted} sin recodificar"));
    }
    if option.recode_video.is_some() {
        let wanted = sel.container.as_deref().unwrap_or("").to_uppercase();
        return Err(format!("para guardarlo como {wanted} habría que recodificar el vídeo"));
    }
    Ok(option)
}

/// Convierte una combinación elegida en la descarga que se enviará al motor.
///
/// `extras` son las pistas de audio de los demás idiomas marcados y `audio_names` los nombres
/// de todos los idiomas elegidos (vacío si el vídeo no ofrece varios).
fn build_option(
    c: &Candidate,
    mode: DownloadMode,
    container: &str,
    extras: &[&MediaFormat],
    audio_names: &[String],
) -> DownloadOption {
    let is_pair = matches!((c.video, c.audio), (Some(v), Some(_)) if v.kind == StreamKind::Video);
    let single = if is_pair { None } else { c.video.or(c.audio) };
    // Si hay que recodificar, el contenedor final lo produce la recodificación, no un remux.
    let needs_remux =
        !c.recode && single.is_some_and(|f| mode != DownloadMode::AudioOnly && f.container != container);
    let source_codec = c.video.map(vlabel_of);

    let mut format_selector = match (c.video, c.audio, is_pair) {
        (Some(v), Some(a), true) => format!("{}+{}", v.id, a.id),
        _ => single.map(|f| f.id.clone()).unwrap_or_default(),
    };
    for extra in extras {
        format_selector.push('+');
        format_selector.push_str(&extra.id);
    }
    let multi_audio = !extras.is_empty();
    let estimated_size = match (c.video, c.audio, is_pair) {
        (Some(v), Some(a), true) => v.filesize.zip(a.filesize).map(|(x, y)| x + y),
        _ => single.and_then(|f| f.filesize),
    };
    // Con varios idiomas se suman las pistas extra; si falta el tamaño de alguna no se estima.
    let estimated_size = extras.iter().try_fold(estimated_size, |total, f| Some(total.zip(f.filesize).map(|(t, s)| t + s))).flatten();
    // Tras recodificar el tamaño es otro: no se puede estimar.
    let estimated_size = if c.recode { None } else { estimated_size };
    let estimate_flag =
        [c.video, c.audio].into_iter().flatten().chain(extras.iter().copied()).any(|f| f.filesize_is_estimate);

    let label = match mode {
        DownloadMode::AudioOnly => join(
            vec![
                Some("Solo audio".to_string()),
                (!audio_names.is_empty()).then(|| audio_names.join(" + ")),
                c.alabel.clone(),
                c.audio.and_then(kbps_label),
                Some(container.to_uppercase()),
            ],
            " · ",
        ),
        _ => {
            let codecs = match (&c.vlabel, &c.alabel) {
                (Some(v), Some(a)) if v == SOURCE_CODEC && a == SOURCE_CODEC => None,
                (Some(v), Some(a)) => Some(format!("{v} + {a}")),
                (Some(v), None) => Some(v.clone()),
                _ => None,
            };
            join(
                vec![
                    c.video.map(resolution_label),
                    c.video.and_then(fps_label),
                    codecs,
                    (!audio_names.is_empty()).then(|| format!("audio: {}", audio_names.join(" + "))),
                    Some(container.to_uppercase()),
                    (mode == DownloadMode::VideoOnly).then(|| "sin audio".to_string()),
                    c.recode.then(|| "recodificado".to_string()),
                ],
                " · ",
            )
        }
    };

    let process = if c.recode {
        format!(
            "se recodifica el vídeo de {} a {} con FFmpeg (el audio se copia sin cambios)",
            source_codec.as_deref().unwrap_or(UNKNOWN_CODEC),
            c.vlabel.as_deref().unwrap_or(UNKNOWN_CODEC)
        )
    } else if multi_audio {
        format!(
            "se combinan con FFmpeg en {} sin recodificar ({} pistas de audio)",
            container.to_uppercase(),
            extras.len() + 1
        )
    } else if is_pair {
        format!("se combinan con FFmpeg en {} sin recodificar", container.to_uppercase())
    } else if needs_remux {
        format!("se pasa a {} con FFmpeg sin recodificar", container.to_uppercase())
    } else {
        "archivo original, sin conversión".to_string()
    };
    let sources = match (c.video, c.audio, is_pair) {
        (Some(v), Some(a), true) => {
            let mut text = format!("{} + {}", source_label(v, "Vídeo"), source_label(a, "Audio"));
            for extra in extras {
                text.push_str(&format!(" + {}", source_label(extra, "Audio")));
            }
            text
        }
        (Some(m), _, false) if m.kind == StreamKind::Muxed => source_label(m, "Formato combinado"),
        (Some(v), _, _) => source_label(v, "Vídeo"),
        (None, Some(a), _) => source_label(a, "Audio"),
        (None, None, _) => String::new(),
    };
    let detail = join(
        vec![Some(sources), size_label(estimated_size, estimate_flag), Some(process)],
        " · ",
    );

    let mut notes: Vec<String> = Vec::new();
    if multi_audio && c.recode {
        notes.push("Se conservarán todas las pistas de audio elegidas.".to_string());
    }
    if c.recode {
        notes.push(format!(
            "REQUIERE RECODIFICAR el vídeo ({} → {}): tarda más que una descarga normal (mucho más si no hay aceleración por GPU), exige bastante al equipo y puede perder algo de calidad. El tamaño final no se puede estimar.",
            source_codec.as_deref().unwrap_or(UNKNOWN_CODEC),
            c.vlabel.as_deref().unwrap_or(UNKNOWN_CODEC)
        ));
        if c.vlabel.as_deref() == Some("H.265") {
            notes.push(H265_NOTE.to_string());
        }
    }
    if container == "avi" && mode != DownloadMode::AudioOnly {
        notes.push(AVI_NOTE.to_string());
    }
    if container == "mp4" && c.vlabel.as_deref() == Some("VP9") {
        notes.push(VP9_MP4_NOTE.to_string());
    }
    let warning = (!notes.is_empty()).then(|| notes.join(" "));

    DownloadOption {
        kind: match mode {
            DownloadMode::VideoAudio => OptionKind::VideoWithAudio,
            DownloadMode::VideoOnly => OptionKind::VideoOnly,
            DownloadMode::AudioOnly => OptionKind::AudioOnly,
        },
        label,
        detail,
        warning,
        video_format_id: c.video.map(|f| f.id.clone()),
        audio_format_id: if is_pair { c.audio.map(|f| f.id.clone()) } else { None },
        format_selector,
        output_container: container.to_string(),
        needs_merge: is_pair,
        needs_remux,
        recode_video: c.recode.then(|| c.vlabel.clone()).flatten(),
        multi_audio,
        height: c.height,
        estimated_size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn fmt(id: &str, kind: StreamKind, ext: &str, h: Option<u32>, fps: Option<f32>, vc: Option<&str>, ac: Option<&str>, br: f32) -> MediaFormat {
        MediaFormat {
            id: id.to_string(),
            kind,
            container: ext.to_string(),
            width: h.map(|h| h * 16 / 9),
            height: h,
            fps,
            vcodec: vc.map(String::from),
            acodec: ac.map(String::from),
            bitrate_kbps: Some(br),
            language: None,
            audio_default: false,
            filesize: None,
            filesize_is_estimate: false,
        }
    }

    fn sample() -> MediaInfo {
        use StreamKind::{Audio, Muxed, Video};
        MediaInfo {
            provider: "youtube".into(),
            id: "abc".into(),
            source_url: "https://www.youtube.com/watch?v=abc".into(),
            title: "t".into(),
            uploader: None,
            duration_secs: Some(10),
            thumbnail_url: None,
            formats: vec![
                fmt("136", Video, "mp4", Some(720), Some(30.0), Some("avc1.4d401f"), None, 1500.0),
                fmt("137", Video, "mp4", Some(1080), Some(30.0), Some("avc1.640028"), None, 4000.0),
                fmt("299", Video, "mp4", Some(1080), Some(60.0), Some("avc1.64002a"), None, 6000.0),
                fmt("248", Video, "webm", Some(1080), Some(30.0), Some("vp09.00.40.08"), None, 2500.0),
                fmt("303", Video, "webm", Some(1080), Some(60.0), Some("vp09.00.40.08"), None, 3500.0),
                fmt("401", Video, "mp4", Some(2160), Some(30.0), Some("av01.0.12M.08"), None, 9000.0),
                fmt("140", Audio, "m4a", None, None, None, Some("mp4a.40.2"), 129.0),
                fmt("251", Audio, "webm", None, None, None, Some("opus"), 135.0),
                fmt("18", Muxed, "mp4", Some(360), Some(30.0), Some("avc1.42001E"), Some("mp4a.40.2"), 500.0),
            ],
        }
    }

    fn with(sel: Selection) -> Choices {
        choose(&sample(), &sel)
    }

    fn container(c: &str) -> Selection {
        Selection { container: Some(c.to_string()), ..Selection::default() }
    }

    #[test]
    fn defaults_to_video_audio_mp4_and_best_quality() {
        let c = with(Selection::default());
        assert_eq!(c.modes.values, ["video_audio", "video_only", "audio_only"]);
        assert_eq!(c.containers.values, ["mp4", "mkv", "webm", "avi"]);
        assert_eq!(c.selection.container.as_deref(), Some("mp4"));
        assert_eq!(c.heights.values, ["360", "720", "1080", "2160"]);
        assert_eq!(c.selection.height, Some(2160));
        let o = c.option.unwrap();
        assert_eq!(o.format_selector, "401+140");
        assert!(o.needs_merge && !o.needs_remux);
        assert_eq!(o.output_container, "mp4");
    }

    #[test]
    fn avi_only_offers_compatible_codecs() {
        let c = with(container("avi"));
        // 2160p solo existe en AV1: en AVI se ofrece recodificado a H.264.
        assert_eq!(c.heights.values, ["360", "720", "1080", "2160"]);
        assert_eq!(c.vcodecs.values, ["H.264"]);
        assert_eq!(c.acodecs.values, ["AAC"]); // Opus no cabe en AVI
        assert!(c.option.unwrap().warning.unwrap().contains("AVI"));
        // A 1080p ya hay H.264 nativo: sin recodificar.
        let c = with(Selection { height: Some(1080), ..container("avi") });
        assert_eq!(c.vcodecs.labels, ["H.264"]);
        assert!(c.option.unwrap().recode_video.is_none());
    }

    #[test]
    fn webm_excludes_h264_and_aac() {
        let c = with(container("webm"));
        assert_eq!(c.heights.values, ["1080", "2160"]);
        let c = with(Selection { height: Some(1080), ..container("webm") });
        assert_eq!(c.vcodecs.values, ["VP9"]);
        assert_eq!(c.acodecs.values, ["Opus"]);
        assert_eq!(c.option.unwrap().format_selector, "303+251");
    }

    #[test]
    fn mp4_accepts_h264_and_vp9_but_not_opus() {
        let c = with(Selection { height: Some(1080), ..container("mp4") });
        assert_eq!(c.vcodecs.values, ["H.264", "H.265", "VP9"]);
        assert_eq!(c.vcodecs.labels, ["H.264", "H.265 · recodificar", "VP9"]);
        assert_eq!(c.acodecs.values, ["AAC"]);
    }

    #[test]
    fn fps_is_not_chosen_and_the_original_highest_is_kept() {
        // A 1080p existen 30 y 60 fps: siempre se usa el de 60 (299 H.264).
        let c = with(Selection { height: Some(1080), ..container("mp4") });
        assert_eq!(c.option.unwrap().format_selector, "299+140");
        let c = with(Selection { height: Some(1080), ..container("webm") });
        assert_eq!(c.option.unwrap().format_selector, "303+251");
    }

    #[test]
    fn upstream_change_keeps_valid_choices_and_drops_invalid_ones() {
        let first = with(Selection { height: Some(1080), vcodec: Some("H.264".into()), ..container("mp4") });
        assert_eq!(first.option.as_ref().unwrap().format_selector, "299+140");
        // Cambiar a AVI mantiene 1080p60 H.264 (sigue siendo válido).
        let avi = choose(&sample(), &first.selection_with(Level::Container, 3));
        assert_eq!(avi.selection.container.as_deref(), Some("avi"));
        assert_eq!(avi.selection.height, Some(1080));
        assert_eq!(avi.option.as_ref().unwrap().format_selector, "299+140");
        // Cambiar a WebM descarta H.264 y AAC.
        let webm = choose(&sample(), &first.selection_with(Level::Container, 2));
        assert_eq!(webm.selection.vcodec.as_deref(), Some("VP9"));
        assert_eq!(webm.selection.acodec.as_deref(), Some("Opus"));
        // Pedir una resolución inexistente en el contenedor cae a la mayor válida.
        let webm_720 = with(Selection { height: Some(720), ..container("webm") });
        assert_eq!(webm_720.heights.values, ["1080", "2160"]);
        assert_eq!(webm_720.selection.height, Some(2160));
    }

    #[test]
    fn single_muxed_source_is_remuxed_only_when_container_differs() {
        let mkv = with(Selection { height: Some(360), ..container("mkv") });
        let o = mkv.option.unwrap();
        assert_eq!(o.format_selector, "18");
        assert!(o.needs_remux && !o.needs_merge && o.needs_ffmpeg());
        let mp4 = with(Selection { height: Some(360), ..container("mp4") });
        let o = mp4.option.unwrap();
        assert_eq!(o.format_selector, "18");
        assert!(!o.needs_remux && !o.needs_ffmpeg());
    }

    #[test]
    fn video_only_hides_audio_codec_and_can_remux() {
        let sel = Selection { mode: DownloadMode::VideoOnly, height: Some(1080), ..container("mkv") };
        let c = with(sel);
        assert!(c.acodecs.is_empty() && c.selection.acodec.is_none());
        let o = c.option.unwrap();
        assert_eq!(o.kind, OptionKind::VideoOnly);
        assert_eq!(o.audio_format_id, None);
        assert!(o.needs_remux && !o.needs_merge);
    }

    #[test]
    fn audio_only_lists_source_containers_without_conversion() {
        let c = with(Selection { mode: DownloadMode::AudioOnly, ..Selection::default() });
        assert_eq!(c.containers.values, ["m4a", "webm"]);
        assert!(c.heights.is_empty() && c.vcodecs.is_empty());
        assert_eq!(c.acodecs.values, ["AAC"]);
        let o = c.option.unwrap();
        assert_eq!(o.format_selector, "140");
        assert!(!o.needs_ffmpeg());
        let webm = with(Selection { mode: DownloadMode::AudioOnly, ..container("webm") });
        assert_eq!(webm.acodecs.values, ["Opus"]);
        assert_eq!(webm.option.unwrap().format_selector, "251");
    }

    #[test]
    fn highest_quality_can_be_recoded_to_h264_and_is_flagged() {
        // 2160p solo existe en AV1 (mp4): H.264 y H.265 se ofrecen recodificando.
        let c = with(Selection { height: Some(2160), ..container("mp4") });
        assert_eq!(c.vcodecs.values, ["H.264", "H.265", "AV1"]);
        assert_eq!(c.vcodecs.labels, ["H.264 · recodificar", "H.265 · recodificar", "AV1"]);
        // Por defecto se elige lo que NO obliga a recodificar.
        assert_eq!(c.selection.vcodec.as_deref(), Some("AV1"));
        assert!(c.option.as_ref().unwrap().recode_video.is_none());

        let sel = c.selection_with(Level::VideoCodec, 0);
        let c = choose(&sample(), &sel);
        let o = c.option.unwrap();
        assert_eq!(o.recode_video.as_deref(), Some("H.264"));
        assert_eq!(o.format_selector, "401+140"); // fuente AV1 + AAC
        assert!(o.needs_merge && !o.needs_remux && o.needs_ffmpeg());
        assert_eq!(o.estimated_size, None);
        assert!(o.warning.as_deref().unwrap().contains("REQUIERE RECODIFICAR"));
        assert!(o.warning.as_deref().unwrap().contains("AV1 → H.264"));
        assert!(o.label.contains("recodificado") && o.detail.contains("recodifica"));
    }

    #[test]
    fn native_codec_is_preferred_over_recoding_and_webm_never_gets_h264() {
        // 1080p60 en MP4: H.264 nativo (299), sin recodificar.
        let c = with(Selection { height: Some(1080), vcodec: Some("H.264".into()), ..container("mp4") });
        let o = c.option.unwrap();
        assert_eq!(o.format_selector, "299+140");
        assert!(o.recode_video.is_none());
        // WebM no admite H.264 ni H.265, ni siquiera recodificando.
        let w = with(Selection { height: Some(2160), ..container("webm") });
        assert_eq!(w.vcodecs.values, ["AV1"]);
    }

    #[test]
    fn video_only_can_be_recoded_too() {
        let sel = Selection { mode: DownloadMode::VideoOnly, height: Some(1080), vcodec: Some("H.265".into()), ..container("mkv") };
        let o = with(sel).option.unwrap();
        assert_eq!(o.recode_video.as_deref(), Some("H.265"));
        assert_eq!(o.audio_format_id, None);
        assert!(!o.needs_merge && !o.needs_remux && o.needs_ffmpeg());
    }

    #[test]
    fn selection_with_parses_each_level_and_ignores_bad_index() {
        let c = with(Selection { height: Some(1080), ..container("mp4") });
        assert_eq!(c.selection_with(Level::Height, 1).height, Some(720));
        assert_eq!(c.selection_with(Level::Mode, 2).mode, DownloadMode::AudioOnly);
        assert_eq!(c.selection_with(Level::VideoCodec, 99), c.selection);
        assert_eq!(Level::from_index(4), Some(Level::AudioCodec));
        assert_eq!(Level::from_index(5), None);
    }

    fn multi_lang() -> MediaInfo {
        use StreamKind::{Audio, Muxed, Video};
        let aud = |id: &str, ext: &str, ac: &str, lang: &str, def: bool, br: f32| {
            let mut f = fmt(id, Audio, ext, None, None, None, Some(ac), br);
            f.language = Some(lang.to_string());
            f.audio_default = def;
            f
        };
        MediaInfo {
            provider: "youtube".into(),
            id: "abc".into(),
            source_url: "https://www.youtube.com/watch?v=abc".into(),
            title: "t".into(),
            uploader: None,
            duration_secs: Some(10),
            thumbnail_url: None,
            formats: vec![
                fmt("137", Video, "mp4", Some(1080), Some(30.0), Some("avc1.640028"), None, 4000.0),
                fmt("18", Muxed, "mp4", Some(360), Some(30.0), Some("avc1.42001E"), Some("mp4a.40.2"), 500.0),
                aud("140-0", "m4a", "mp4a.40.2", "en-US", true, 129.0),
                aud("140-1", "m4a", "mp4a.40.2", "es-US", false, 129.0),
                aud("140-2", "m4a", "mp4a.40.2", "fr", false, 129.0),
                aud("251-1", "webm", "opus", "es-US", false, 135.0),
                aud("251-0", "webm", "opus", "en-US", true, 135.0),
            ],
        }
    }

    #[test]
    fn language_checklist_lists_default_first_and_allows_several_tracks() {
        let info = multi_lang();
        let c = choose(&info, &Selection::default());
        assert_eq!(c.languages.values, ["en-US", "es-US", "fr"]);
        assert_eq!(c.languages.labels, ["Inglés (US)", "Español (US)", "Francés"]);
        assert!(c.languages.multi);
        assert_eq!(c.languages.checked, [true, false, false]);
        assert_eq!(c.option.as_ref().unwrap().format_selector, "137+140-0");
        assert!(!c.option.as_ref().unwrap().multi_audio);

        let c = choose(&info, &Selection { languages: vec!["es-US".into(), "en-US".into()], ..Selection::default() });
        assert_eq!(c.languages.checked, [true, true, false]); // orden de la lista
        let o = c.option.unwrap();
        assert_eq!(o.format_selector, "137+140-0+140-1");
        assert!(o.multi_audio && o.needs_merge);
        assert!(o.label.contains("audio: Inglés (US) + Español (US)"), "{}", o.label);
    }

    #[test]
    fn toggling_keeps_at_least_one_language() {
        let info = multi_lang();
        let c = choose(&info, &Selection::default());
        let sel = c.toggle_language(0); // desmarcar el único: no cambia
        assert_eq!(choose(&info, &sel).languages.checked, [true, false, false]);
        let c = choose(&info, &c.toggle_language(2));
        assert_eq!(c.languages.checked, [true, false, true]);
        let c = choose(&info, &c.toggle_language(0));
        assert_eq!(c.languages.checked, [false, false, true]);
        assert_eq!(c.option.unwrap().format_selector, "137+140-2");
    }

    #[test]
    fn avi_and_audio_only_accept_a_single_language() {
        let info = multi_lang();
        let want = vec!["en-US".to_string(), "fr".to_string()];
        let avi = choose(&info, &Selection { languages: want.clone(), ..container("avi") });
        assert!(!avi.languages.multi);
        assert_eq!(avi.languages.checked, [true, false, false]);
        assert!(!avi.option.as_ref().unwrap().multi_audio);
        // Marcar otro idioma sin multipista sustituye al anterior.
        let next = choose(&info, &avi.toggle_language(1));
        assert_eq!(next.languages.checked, [false, true, false]);
        let audio = choose(&info, &Selection { mode: DownloadMode::AudioOnly, languages: want, ..Selection::default() });
        assert!(!audio.languages.multi);
        assert_eq!(audio.languages.checked.iter().filter(|c| **c).count(), 1);
        assert_eq!(audio.option.unwrap().format_selector, "140-0");
    }

    #[test]
    fn languages_incompatible_with_the_container_are_not_offered() {
        let mut info = multi_lang();
        // «fr» solo en Opus: no cabe en MP4 (AAC/MP3) pero sí en WebM.
        info.formats.retain(|f| f.id != "140-2");
        let mut fr = fmt("251-2", StreamKind::Audio, "webm", None, None, None, Some("opus"), 135.0);
        fr.language = Some("fr".into());
        info.formats.push(fr);
        let mp4 = choose(&info, &container("mp4"));
        assert_eq!(mp4.languages.values, ["en-US", "es-US"]);
        let mkv = choose(&info, &container("mkv"));
        assert_eq!(mkv.languages.values, ["en-US", "es-US", "fr"]);
    }

    #[test]
    fn single_language_videos_show_no_checklist_and_muxed_needs_the_default_language() {
        let c = with(Selection::default());
        assert!(c.languages.is_empty());
        // Con varios idiomas, el formato combinado (audio original) solo vale con el idioma por defecto.
        let info = multi_lang();
        let c = choose(&info, &Selection { height: Some(360), ..Selection::default() });
        assert_eq!(c.option.as_ref().unwrap().format_selector, "18");
        let es = choose(&info, &Selection { languages: vec!["es-US".into()], ..Selection::default() });
        assert_eq!(es.heights.values, ["1080"]);
    }

    #[test]
    fn unsafe_format_ids_and_empty_sources_offer_nothing() {
        let mut info = sample();
        for f in &mut info.formats {
            f.id = format!("{};x", f.id);
        }
        let c = choose(&info, &Selection::default());
        assert!(c.option.is_none() && c.modes.is_empty());
        info.formats.clear();
        assert!(choose(&info, &Selection::default()).option.is_none());
    }

    fn fb(sel: Selection) -> Choices {
        choose(&facebook_like(), &sel)
    }

    /// Facebook: `sd` y `hd` combinados sin códecs declarados (ni altura en `sd`).
    fn facebook_like() -> MediaInfo {
        use StreamKind::Muxed;
        MediaInfo {
            provider: "facebook".to_string(),
            id: "123456789".to_string(),
            source_url: "https://www.facebook.com/watch/?v=123456789".to_string(),
            title: "t".to_string(),
            uploader: None,
            duration_secs: None,
            thumbnail_url: None,
            formats: vec![
                fmt("sd", Muxed, "mp4", None, None, None, None, 0.0),
                fmt("hd", Muxed, "mp4", Some(720), None, None, None, 0.0),
            ],
        }
    }

    #[test]
    fn codec_less_muxed_formats_are_offered_as_they_are_or_in_mkv() {
        let c = fb(container("mp4"));
        assert_eq!(c.modes.values, vec!["video_audio"]);
        assert_eq!(c.containers.values, vec!["mp4", "mkv"]);
        assert_eq!(c.heights.values, vec!["0", "720"]);
        assert_eq!(c.heights.labels, vec!["Calidad estándar", "720p"]);
        let o = c.option.unwrap();
        assert_eq!(o.format_selector, "hd");
        assert!(!o.needs_merge && !o.needs_remux && o.recode_video.is_none());
        assert!(o.warning.is_none());
        assert!(!o.label.contains("Original"), "{}", o.label);
        assert!(c.vcodecs.values == vec!["Original"] && c.acodecs.values == vec!["Original"]);

        let mkv = fb(container("mkv")).option.unwrap();
        assert_eq!((mkv.format_selector.as_str(), mkv.needs_remux), ("hd", true));

        // La calidad estándar (sin altura) también se puede elegir.
        let sd = fb(Selection { height: Some(0), ..container("mp4") }).option.unwrap();
        assert_eq!(sd.format_selector, "sd");
    }

    #[test]
    fn playlist_choices_offer_only_what_every_video_can_share() {
        let c = playlist_choices(&Selection::default());
        assert_eq!(c.modes.values, vec!["video_audio", "audio_only"]);
        assert_eq!(c.containers.values, vec!["mp4", "mkv", "webm", "avi"]);
        assert_eq!(c.heights.labels[0], "Mejor disponible");
        assert_eq!(c.heights.labels[3], "Hasta 1080p");
        assert!(c.vcodecs.is_empty() && c.acodecs.is_empty() && c.languages.is_empty() && c.option.is_none());
        assert_eq!(c.selection.height, Some(PLAYLIST_BEST));

        let audio = playlist_choices(&Selection { mode: DownloadMode::AudioOnly, ..Selection::default() });
        assert_eq!(audio.containers.values, vec!["m4a", "webm"]);
        assert!(audio.heights.is_empty());
        // El contenedor de vídeo previo no vale para audio y vuelve al primero; la cascada funciona.
        let back = playlist_choices(&audio.selection_with(Level::Container, 1));
        assert_eq!(back.selection.container.as_deref(), Some("webm"));
        let sel = c.selection_with(Level::Height, 4);
        assert_eq!(playlist_choices(&sel).selection.height, Some(720));
    }

    #[test]
    fn playlist_item_uses_the_highest_height_within_the_cap_and_never_recodes() {
        let info = sample();
        let sel = |h: u32, c: &str| Selection { container: Some(c.to_string()), height: Some(h), ..Selection::default() };
        let heights: Vec<u32> =
            choose(&info, &container("mp4")).heights.values.iter().filter_map(|h| h.parse().ok()).collect();
        let top = *heights.iter().max().unwrap();
        let low = *heights.iter().min().unwrap();
        assert_eq!(playlist_item_option(&info, &sel(PLAYLIST_BEST, "mp4")).unwrap().height, Some(top));
        let capped = playlist_item_option(&info, &sel(top - 1, "mp4")).unwrap().height.unwrap();
        assert!(capped < top);
        // Si todas las resoluciones pasan del máximo se toma la más baja.
        assert_eq!(playlist_item_option(&info, &sel(1, "mp4")).unwrap().height, Some(low));
        assert!(playlist_item_option(&info, &sel(PLAYLIST_BEST, "mp4")).unwrap().recode_video.is_none());
        // Solo audio ignora la resolución.
        let audio = Selection { mode: DownloadMode::AudioOnly, container: Some("m4a".to_string()), ..Selection::default() };
        let o = playlist_item_option(&info, &audio).unwrap();
        assert_eq!(o.kind, OptionKind::AudioOnly);
        // Un contenedor que el vídeo no puede producir sin recodificar se rechaza con motivo.
        let no_h264 = MediaInfo {
            formats: info.formats.iter().filter(|f| f.vcodec.as_deref().map_or(true, |c| !c.starts_with("avc1"))).cloned().collect(),
            ..info.clone()
        };
        let err = playlist_item_option(&no_h264, &sel(PLAYLIST_BEST, "avi")).unwrap_err();
        assert!(err.contains("AVI"), "{err}");
        let empty = MediaInfo { formats: vec![], ..info };
        assert!(playlist_item_option(&empty, &sel(PLAYLIST_BEST, "mp4")).is_err());
    }

    #[test]
    fn a_playlist_item_starts_from_the_general_choice_but_can_be_changed_freely() {
        let info = sample();
        let general = Selection { container: Some("mp4".into()), height: Some(PLAYLIST_BEST), ..Selection::default() };
        let c = playlist_item_choices(&info, &general);
        assert_eq!(c.selection.container.as_deref(), Some("mp4"));
        assert_eq!(c.option.as_ref().map(|o| o.height), playlist_item_option(&info, &general).ok().map(|o| o.height));
        // Es una cascada normal: se puede pedir otro contenedor, códec (incluso recodificando) o resolución.
        let mkv = choose(&info, &c.selection_with(Level::Container, c.containers.values.iter().position(|v| v == "mkv").unwrap()));
        assert_eq!(mkv.selection.container.as_deref(), Some("mkv"));
        // Si el vídeo no puede producir lo pedido, hay un punto de partida válido en vez de nada.
        let only_vp9: Vec<MediaFormat> = info.formats.iter().filter(|f| f.vcodec.as_deref().map_or(true, |c| !c.starts_with("avc1"))).cloned().collect();
        let no_h264 = MediaInfo { formats: only_vp9, ..info };
        let avi = Selection { container: Some("avi".into()), ..general };
        let fallback = playlist_item_choices(&no_h264, &avi);
        assert!(fallback.option.is_some());
        assert!(playlist_item_option(&no_h264, &avi).is_err());
    }
}
