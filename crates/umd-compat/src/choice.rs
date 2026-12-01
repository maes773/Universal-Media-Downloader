//! Selección en cascada del archivo final.
//!
//! El usuario elige, de arriba abajo: modo → contenedor → resolución → FPS →
//! códec de vídeo → códec de audio. Cada lista contiene únicamente valores
//! que **existen en la fuente** y que son **compatibles con lo elegido antes**;
//! lo incompatible no se ofrece. No hay recodificación: los valores de
//! resolución, FPS y códecs son los que la fuente publica, y el contenedor se
//! obtiene combinando o remuxando pistas originales con FFmpeg.

use crate::codec::{audio_codec_label, audio_label_rank, video_codec_label, video_label_rank};
use crate::model::{MediaFormat, MediaInfo, StreamKind};
use crate::plan::{
    bitrate_key, fps_key, fps_label, join, kbps_label, resolution_label, size_label, source_label,
    DownloadOption, OptionKind,
};
use crate::text::is_valid_format_id;

/// Contenedores que se pueden producir cuando hay vídeo, por orden de presentación.
const VIDEO_CONTAINERS: [&str; 4] = ["mp4", "mkv", "webm", "avi"];

const UNKNOWN_CODEC: &str = "Desconocido";

const AVI_NOTE: &str = "AVI es un contenedor antiguo: H.264 + AAC funciona en VLC y reproductores modernos, pero algunos equipos o editores pueden no reproducirlo bien.";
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
    Fps,
    VideoCodec,
    AudioCodec,
}

impl Level {
    /// Convierte el índice numérico que usa la interfaz (0..=5).
    pub fn from_index(i: i32) -> Option<Self> {
        Some(match i {
            0 => Self::Mode,
            1 => Self::Container,
            2 => Self::Height,
            3 => Self::Fps,
            4 => Self::VideoCodec,
            5 => Self::AudioCodec,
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
    pub fps: Option<u32>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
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

/// Resultado de aplicar una selección: las listas válidas en cada nivel, la
/// selección ya normalizada y la descarga concreta resultante.
#[derive(Debug, Clone, PartialEq)]
pub struct Choices {
    pub selection: Selection,
    pub modes: ChoiceList,
    pub containers: ChoiceList,
    pub heights: ChoiceList,
    pub fps: ChoiceList,
    pub vcodecs: ChoiceList,
    pub acodecs: ChoiceList,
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
            Level::Fps => &self.fps,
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
            Level::Fps => sel.fps = value.parse().ok(),
            Level::VideoCodec => sel.vcodec = Some(value.clone()),
            Level::AudioCodec => sel.acodec = Some(value.clone()),
        }
        sel
    }

    fn empty(selection: Selection) -> Self {
        Self {
            selection,
            modes: ChoiceList::default(),
            containers: ChoiceList::default(),
            heights: ChoiceList::default(),
            fps: ChoiceList::default(),
            vcodecs: ChoiceList::default(),
            acodecs: ChoiceList::default(),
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
    vlabel: Option<String>,
    alabel: Option<String>,
    score: u64,
}

fn vlabel_of(f: &MediaFormat) -> String {
    f.vcodec.as_deref().map(video_codec_label).unwrap_or_else(|| UNKNOWN_CODEC.to_string())
}

fn alabel_of(f: &MediaFormat) -> String {
    f.acodec.as_deref().map(audio_codec_label).unwrap_or_else(|| UNKNOWN_CODEC.to_string())
}

/// Todas las combinaciones que se pueden producir en `mode` y `container`.
fn candidates<'a>(formats: &[&'a MediaFormat], mode: DownloadMode, container: &str) -> Vec<Candidate<'a>> {
    let of_kind = |kind: StreamKind| formats.iter().copied().filter(move |f| f.kind == kind);
    let mut out = Vec::new();

    match mode {
        DownloadMode::AudioOnly => {
            for a in of_kind(StreamKind::Audio).filter(|a| a.container == container) {
                out.push(Candidate {
                    video: None,
                    audio: Some(a),
                    height: None,
                    fps: 0,
                    vlabel: None,
                    alabel: Some(alabel_of(a)),
                    score: u64::from(bitrate_key(a)),
                });
            }
        }
        DownloadMode::VideoOnly => {
            for v in of_kind(StreamKind::Video).filter(|v| v.height.is_some()) {
                let vl = vlabel_of(v);
                if container_supports_video(container, &vl) {
                    out.push(Candidate {
                        video: Some(v),
                        audio: None,
                        height: v.height,
                        fps: fps_key(v),
                        vlabel: Some(vl),
                        alabel: None,
                        score: u64::from(bitrate_key(v)),
                    });
                }
            }
        }
        DownloadMode::VideoAudio => {
            for v in of_kind(StreamKind::Video).filter(|v| v.height.is_some()) {
                let vl = vlabel_of(v);
                if !container_supports_video(container, &vl) {
                    continue;
                }
                for a in of_kind(StreamKind::Audio) {
                    let al = alabel_of(a);
                    if container_supports_audio(container, &al) {
                        out.push(Candidate {
                            video: Some(v),
                            audio: Some(a),
                            height: v.height,
                            fps: fps_key(v),
                            vlabel: Some(vl.clone()),
                            alabel: Some(al),
                            score: u64::from(bitrate_key(v)) + u64::from(bitrate_key(a)),
                        });
                    }
                }
            }
            // Formatos que la fuente ya entrega con vídeo y audio juntos.
            for m in of_kind(StreamKind::Muxed).filter(|m| m.height.is_some() && m.acodec.is_some()) {
                let (vl, al) = (vlabel_of(m), alabel_of(m));
                if container_supports_video(container, &vl) && container_supports_audio(container, &al) {
                    out.push(Candidate {
                        video: Some(m),
                        audio: None,
                        height: m.height,
                        fps: fps_key(m),
                        vlabel: Some(vl),
                        alabel: Some(al),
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
        .filter(|c| !candidates(formats, mode, c).is_empty())
        .collect()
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
    let pool = candidates(&formats, mode, &container);

    let mut selection = Selection { mode, container: Some(container.clone()), ..Selection::default() };
    let (mut heights, mut fps, mut vcodecs, mut acodecs) =
        (ChoiceList::default(), ChoiceList::default(), ChoiceList::default(), ChoiceList::default());
    let mut pool: Vec<&Candidate> = pool.iter().collect();

    if mode != DownloadMode::AudioOnly {
        // Resolución (por defecto la mayor).
        let hs = distinct(pool.iter().filter_map(|c| c.height));
        let hi = pick(&hs, requested.height.as_ref(), usize::MAX);
        let h = hs[hi];
        heights = ChoiceList::new(strings(&hs), hs.iter().map(|h| format!("{h}p")).collect(), hi);
        selection.height = Some(h);
        pool.retain(|c| c.height == Some(h));

        // FPS (por defecto el mayor).
        let fs = distinct(pool.iter().map(|c| c.fps));
        let fi = pick(&fs, requested.fps.as_ref(), usize::MAX);
        let f = fs[fi];
        fps = ChoiceList::new(
            strings(&fs),
            fs.iter().map(|f| if *f == 0 { "FPS no indicados".to_string() } else { format!("{f} fps") }).collect(),
            fi,
        );
        selection.fps = Some(f);
        pool.retain(|c| c.fps == f);

        // Códec de vídeo (por defecto el de compatibilidad más amplia).
        let mut vs: Vec<String> = distinct(pool.iter().filter_map(|c| c.vlabel.clone()));
        vs.sort_by_key(|l| (video_label_rank(l), l.clone()));
        let vi = pick(&vs, requested.vcodec.as_ref(), 0);
        let v = vs[vi].clone();
        vcodecs = ChoiceList::new(vs.clone(), vs, vi);
        pool.retain(|c| c.vlabel.as_deref() == Some(v.as_str()));
        selection.vcodec = Some(v);
    }

    if mode != DownloadMode::VideoOnly {
        // Códec de audio (por defecto el de compatibilidad más amplia).
        let mut audio: Vec<String> = distinct(pool.iter().filter_map(|c| c.alabel.clone()));
        audio.sort_by_key(|l| (audio_label_rank(l), l.clone()));
        let ai = pick(&audio, requested.acodec.as_ref(), 0);
        let a = audio[ai].clone();
        acodecs = ChoiceList::new(audio.clone(), audio, ai);
        pool.retain(|c| c.alabel.as_deref() == Some(a.as_str()));
        selection.acodec = Some(a);
    }

    let option = pool.iter().max_by_key(|c| c.score).map(|c| build_option(c, mode, &container));
    Choices { selection, modes, containers, heights, fps, vcodecs, acodecs, option }
}

/// Convierte una combinación elegida en la descarga que se enviará al motor.
fn build_option(c: &Candidate, mode: DownloadMode, container: &str) -> DownloadOption {
    let is_pair = matches!((c.video, c.audio), (Some(v), Some(_)) if v.kind == StreamKind::Video);
    let single = if is_pair { None } else { c.video.or(c.audio) };
    let needs_remux = single.is_some_and(|f| mode != DownloadMode::AudioOnly && f.container != container);

    let format_selector = match (c.video, c.audio, is_pair) {
        (Some(v), Some(a), true) => format!("{}+{}", v.id, a.id),
        _ => single.map(|f| f.id.clone()).unwrap_or_default(),
    };
    let estimated_size = match (c.video, c.audio, is_pair) {
        (Some(v), Some(a), true) => v.filesize.zip(a.filesize).map(|(x, y)| x + y),
        _ => single.and_then(|f| f.filesize),
    };
    let estimate_flag = [c.video, c.audio].into_iter().flatten().any(|f| f.filesize_is_estimate);

    let label = match mode {
        DownloadMode::AudioOnly => join(
            vec![
                Some("Solo audio".to_string()),
                c.alabel.clone(),
                c.audio.and_then(kbps_label),
                Some(container.to_uppercase()),
            ],
            " · ",
        ),
        _ => {
            let codecs = match (&c.vlabel, &c.alabel) {
                (Some(v), Some(a)) => Some(format!("{v} + {a}")),
                (Some(v), None) => Some(v.clone()),
                _ => None,
            };
            join(
                vec![
                    c.video.map(resolution_label),
                    c.video.and_then(fps_label),
                    codecs,
                    Some(container.to_uppercase()),
                    (mode == DownloadMode::VideoOnly).then(|| "sin audio".to_string()),
                ],
                " · ",
            )
        }
    };

    let process = if is_pair {
        format!("se combinan con FFmpeg en {} sin recodificar", container.to_uppercase())
    } else if needs_remux {
        format!("se pasa a {} con FFmpeg sin recodificar", container.to_uppercase())
    } else {
        "archivo original, sin conversión".to_string()
    };
    let sources = match (c.video, c.audio, is_pair) {
        (Some(v), Some(a), true) => format!("{} + {}", source_label(v, "Vídeo"), source_label(a, "Audio")),
        (Some(m), _, false) if m.kind == StreamKind::Muxed => source_label(m, "Formato combinado"),
        (Some(v), _, _) => source_label(v, "Vídeo"),
        (None, Some(a), _) => source_label(a, "Audio"),
        (None, None, _) => String::new(),
    };
    let detail = join(
        vec![Some(sources), size_label(estimated_size, estimate_flag), Some(process)],
        " · ",
    );

    let mut notes: Vec<&str> = Vec::new();
    if container == "avi" && mode != DownloadMode::AudioOnly {
        notes.push(AVI_NOTE);
    }
    if container == "mp4" && c.vlabel.as_deref() == Some("VP9") {
        notes.push(VP9_MP4_NOTE);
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
        assert_eq!(c.heights.values, ["360", "720", "1080"]); // sin 2160 (AV1)
        assert_eq!(c.vcodecs.values, ["H.264"]);
        assert_eq!(c.acodecs.values, ["AAC"]); // Opus no cabe en AVI
        assert!(c.option.unwrap().warning.unwrap().contains("AVI"));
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
        let c = with(Selection { height: Some(1080), fps: Some(60), ..container("mp4") });
        assert_eq!(c.vcodecs.values, ["H.264", "VP9"]);
        assert_eq!(c.acodecs.values, ["AAC"]);
    }

    #[test]
    fn fps_list_follows_resolution_and_codec_follows_fps() {
        let c = with(Selection { height: Some(1080), ..container("mp4") });
        assert_eq!(c.fps.values, ["30", "60"]);
        assert_eq!(c.fps.labels, ["30 fps", "60 fps"]);
        assert_eq!(c.selection.fps, Some(60));
        let c = with(Selection { height: Some(720), ..container("mp4") });
        assert_eq!(c.fps.values, ["30"]);
    }

    #[test]
    fn upstream_change_keeps_valid_choices_and_drops_invalid_ones() {
        let first = with(Selection { height: Some(1080), fps: Some(60), vcodec: Some("H.264".into()), ..container("mp4") });
        assert_eq!(first.option.as_ref().unwrap().format_selector, "299+140");
        // Cambiar a AVI mantiene 1080p60 H.264 (sigue siendo válido).
        let avi = choose(&sample(), &first.selection_with(Level::Container, 3));
        assert_eq!(avi.selection.container.as_deref(), Some("avi"));
        assert_eq!(avi.selection.height, Some(1080));
        assert_eq!(avi.selection.fps, Some(60));
        // Cambiar a WebM descarta H.264 y AAC.
        let webm = choose(&sample(), &first.selection_with(Level::Container, 2));
        assert_eq!(webm.selection.vcodec.as_deref(), Some("VP9"));
        assert_eq!(webm.selection.acodec.as_deref(), Some("Opus"));
        // Pedir una resolución inexistente en el contenedor cae a la mayor válida.
        let avi_2160 = with(Selection { height: Some(2160), ..container("avi") });
        assert_eq!(avi_2160.selection.height, Some(1080));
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
        let sel = Selection { mode: DownloadMode::VideoOnly, height: Some(1080), fps: Some(60), ..container("mkv") };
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
        assert!(c.heights.is_empty() && c.fps.is_empty() && c.vcodecs.is_empty());
        assert_eq!(c.acodecs.values, ["AAC"]);
        let o = c.option.unwrap();
        assert_eq!(o.format_selector, "140");
        assert!(!o.needs_ffmpeg());
        let webm = with(Selection { mode: DownloadMode::AudioOnly, ..container("webm") });
        assert_eq!(webm.acodecs.values, ["Opus"]);
        assert_eq!(webm.option.unwrap().format_selector, "251");
    }

    #[test]
    fn selection_with_parses_each_level_and_ignores_bad_index() {
        let c = with(Selection { height: Some(1080), ..container("mp4") });
        assert_eq!(c.selection_with(Level::Height, 1).height, Some(720));
        assert_eq!(c.selection_with(Level::Mode, 2).mode, DownloadMode::AudioOnly);
        assert_eq!(c.selection_with(Level::Fps, 99), c.selection);
        assert_eq!(Level::from_index(5), Some(Level::AudioCodec));
        assert_eq!(Level::from_index(6), None);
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
}
