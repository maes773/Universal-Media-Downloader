//! Recodificación de vídeo con FFmpeg.
//!
//! Solo se usa cuando el usuario elige un códec de vídeo que la fuente no
//! ofrece (p. ej. H.264 a 2160p). Siempre con argumentos separados, el audio
//! se copia sin tocar y cancelar termina el árbol de procesos.

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::thread;

use umd_compat::{container_supports_video, sanitize_text};

use crate::error::EngineError;
use crate::hwaccel::Accel;
use crate::process::{collect_tail, command, kill_process_tree, spawn_error, DownloadControl};

/// Códecs de vídeo a los que se sabe recodificar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoder {
    H264,
    H265,
}

impl VideoEncoder {
    /// Interpreta la etiqueta legible de `umd-compat` (`H.264`, `H.265`).
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "H.264" => Some(Self::H264),
            "H.265" => Some(Self::H265),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265",
        }
    }

    fn library(self) -> &'static str {
        match self {
            Self::H264 => "libx264",
            Self::H265 => "libx265",
        }
    }
}

pub struct TranscodeSpec<'a> {
    /// Archivo de entrada (ruta absoluta).
    pub input: &'a Path,
    /// Archivo de salida (ruta absoluta; su extensión debe ser `container`).
    pub output: &'a Path,
    pub encoder: VideoEncoder,
    pub container: &'a str,
    pub overwrite: bool,
    /// Codificador de GPU ya comprobado (ver `hwaccel`); `None` = codificar con la CPU.
    pub accel: Option<Accel>,
}

/// Avance de la recodificación.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscodeProgress {
    /// 0.0 – 1.0 si se conoce la duración.
    pub fraction: Option<f32>,
    /// Velocidad relativa (1.0 = tiempo real).
    pub speed: Option<f32>,
    pub eta_secs: Option<u64>,
}

pub fn transcode_args(spec: &TranscodeSpec<'_>) -> Result<Vec<OsString>, EngineError> {
    if !spec.input.is_absolute() || !spec.output.is_absolute() {
        return Err(EngineError::InvalidArgument("las rutas de FFmpeg deben ser absolutas".to_string()));
    }
    if !container_supports_video(spec.container, spec.encoder.label()) || spec.container == "webm" {
        return Err(EngineError::InvalidArgument(format!(
            "{} no se puede guardar en {}",
            spec.encoder.label(),
            spec.container.to_uppercase()
        )));
    }
    if spec.output.extension().and_then(|e| e.to_str()) != Some(spec.container) {
        return Err(EngineError::InvalidArgument("la extensión de salida no coincide con el contenedor".to_string()));
    }

    let mut a: Vec<OsString> = Vec::new();
    let mut push = |s: &str| a.push(OsString::from(s));
    for s in ["-hide_banner", "-nostdin", "-loglevel", "error", "-nostats", "-progress", "pipe:1"] {
        push(s);
    }
    push(if spec.overwrite { "-y" } else { "-n" });
    push("-i");
    a.push(spec.input.as_os_str().to_os_string());
    let mut push = |s: &str| a.push(OsString::from(s));
    // Primer vídeo y, si existe, primer audio.
    for s in ["-map", "0:v:0", "-map", "0:a?"] {
        push(s);
    }
    match spec.accel {
        Some(accel) => {
            for arg in accel.video_args(spec.encoder) {
                a.push(OsString::from(arg));
            }
        }
        None => {
            let mut push = |s: &str| a.push(OsString::from(s));
            push("-c:v");
            push(spec.encoder.library());
            for s in ["-preset", "veryfast", "-crf"] {
                push(s);
            }
            push(match spec.encoder {
                VideoEncoder::H264 => "20",
                VideoEncoder::H265 => "24",
            });
            // 8 bits 4:2:0: es lo que reproducen todos los dispositivos.
            for s in ["-pix_fmt", "yuv420p"] {
                push(s);
            }
            if spec.encoder == VideoEncoder::H265 {
                for s in ["-x265-params", "log-level=error"] {
                    push(s);
                }
            }
        }
    }
    let mut push = |s: &str| a.push(OsString::from(s));
    if spec.encoder == VideoEncoder::H265 && spec.container == "mp4" {
        for s in ["-tag:v", "hvc1"] {
            push(s);
        }
    }
    if spec.container == "avi" {
        // AVI no gestiona bien los fotogramas B.
        for s in ["-bf", "0"] {
            push(s);
        }
    }
    for s in ["-c:a", "copy"] {
        push(s);
    }
    if spec.container == "mp4" {
        for s in ["-movflags", "+faststart"] {
            push(s);
        }
    }
    a.push(spec.output.as_os_str().to_os_string());
    Ok(a)
}

/// Acumula los bloques `clave=valor` de `-progress` hasta ver `progress=`.
#[derive(Default)]
struct ProgressAcc {
    out_time_us: Option<u64>,
    speed: Option<f32>,
}

impl ProgressAcc {
    /// Devuelve un avance al cerrarse cada bloque.
    fn feed(&mut self, line: &str, duration_us: Option<u64>) -> Option<TranscodeProgress> {
        let (key, value) = line.split_once('=')?;
        let value = value.trim();
        match key {
            // Pese a su nombre, `out_time_ms` también viene en microsegundos.
            "out_time_us" | "out_time_ms" => self.out_time_us = value.parse().ok(),
            "speed" => self.speed = value.trim_end_matches('x').trim().parse::<f32>().ok().filter(|s| *s > 0.0),
            "progress" => {
                let fraction = match (self.out_time_us, duration_us) {
                    (Some(t), Some(d)) if d > 0 => Some((t as f64 / d as f64).clamp(0.0, 1.0) as f32),
                    _ => None,
                };
                let eta_secs = match (self.out_time_us, duration_us, self.speed) {
                    (Some(t), Some(d), Some(sp)) if d > t => Some(((d - t) as f64 / 1e6 / f64::from(sp)) as u64),
                    _ => None,
                };
                return Some(TranscodeProgress { fraction, speed: self.speed, eta_secs });
            }
            _ => {}
        }
        None
    }
}

/// Recodifica y bloquea hasta terminar (llamar desde un hilo de trabajo).
pub fn run_transcode(
    ffmpeg: &Path,
    spec: &TranscodeSpec<'_>,
    duration_secs: Option<u64>,
    control: &DownloadControl,
    mut on_progress: impl FnMut(TranscodeProgress),
) -> Result<(), EngineError> {
    let args = transcode_args(spec)?;
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    // No se confía en `-n`: según la versión, FFmpeg sale con éxito sin hacer nada.
    if !spec.overwrite && spec.output.exists() {
        return Err(EngineError::Failed("Ya existe un archivo con ese nombre; no se ha sobrescrito.".to_string()));
    }
    let mut child = command(ffmpeg)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| spawn_error(ffmpeg, e))?;
    let pid = child.id();
    control.set_pid(Some(pid));
    if control.is_cancelled() {
        kill_process_tree(pid);
    }
    let stdout = child.stdout.take().expect("stdout canalizado");
    let stderr = child.stderr.take().expect("stderr canalizado");
    let stderr_thread = thread::spawn(move || collect_tail(stderr, 20));

    let duration_us = duration_secs.map(|s| s.saturating_mul(1_000_000));
    let mut acc = ProgressAcc::default();
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim_end().to_string();
        buf.clear();
        if let Some(p) = acc.feed(&line, duration_us) {
            on_progress(p);
        }
    }

    let status = child.wait();
    control.set_pid(None);
    let stderr_lines = stderr_thread.join().unwrap_or_default();
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    match status {
        Ok(s) if s.success() && spec.output.is_file() => Ok(()),
        Ok(s) if s.success() => Err(EngineError::Failed("FFmpeg terminó sin crear el archivo de salida.".to_string())),
        Ok(_) => Err(EngineError::Failed(describe_failure(&stderr_lines, spec.encoder))),
        Err(e) => Err(spawn_error(ffmpeg, e)),
    }
}

/// Mensaje comprensible a partir de las últimas líneas de error de FFmpeg
/// (texto no confiable: se sanea).
fn describe_failure(lines: &[String], encoder: VideoEncoder) -> String {
    let joined = lines.join("\n");
    if joined.contains("Unknown encoder") || joined.contains("Encoder not found") {
        return format!(
            "Tu FFmpeg no incluye el codificador {}. Usa una compilación completa de FFmpeg (por ejemplo la «full» o «essentials» de gyan.dev) en la carpeta «tools».",
            encoder.library()
        );
    }
    let last = lines.iter().rev().find(|l| !l.trim().is_empty()).map(|l| sanitize_text(l, 200));
    match last {
        Some(l) => format!("FFmpeg no pudo recodificar el vídeo: {l}"),
        None => "FFmpeg no pudo recodificar el vídeo.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn strings(a: &[OsString]) -> Vec<String> {
        a.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn spec<'a>(input: &'a Path, output: &'a Path, enc: VideoEncoder, container: &'a str) -> TranscodeSpec<'a> {
        TranscodeSpec { input, output, encoder: enc, container, overwrite: false, accel: None }
    }

    #[test]
    fn h264_args_copy_audio_and_are_separate() {
        let (i, o) = (PathBuf::from("/t/in put.mkv"), PathBuf::from("/d/Mi vídeo.mp4"));
        let a = strings(&transcode_args(&spec(&i, &o, VideoEncoder::H264, "mp4")).unwrap());
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(a[pos("-i") + 1], "/t/in put.mkv");
        assert_eq!(a[pos("-c:v") + 1], "libx264");
        assert_eq!(a[pos("-c:a") + 1], "copy");
        assert!(a.contains(&"-n".to_string()) && !a.contains(&"-y".to_string()));
        assert_eq!(a[pos("-movflags") + 1], "+faststart");
        assert_eq!(a.last().unwrap(), "/d/Mi vídeo.mp4");
    }

    #[test]
    fn gpu_args_replace_the_software_encoder_and_keep_the_rest() {
        let (i, o) = (PathBuf::from("/t/in.mkv"), PathBuf::from("/d/v.mp4"));
        let mut sp = spec(&i, &o, VideoEncoder::H265, "mp4");
        sp.accel = Some(Accel::Nvenc);
        let a = strings(&transcode_args(&sp).unwrap());
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(a[pos("-c:v") + 1], "hevc_nvenc");
        assert!(!a.iter().any(|x| x == "libx265" || x == "-crf" || x == "-x265-params"));
        assert_eq!(a[pos("-tag:v") + 1], "hvc1");
        assert_eq!(a[pos("-c:a") + 1], "copy");
        assert_eq!(a[pos("-map") + 1], "0:v:0");
    }

    #[test]
    fn container_specific_flags() {
        let (i, o) = (PathBuf::from("/t/in.mkv"), PathBuf::from("/d/x.avi"));
        let a = strings(&transcode_args(&spec(&i, &o, VideoEncoder::H264, "avi")).unwrap());
        assert!(a.windows(2).any(|w| w == ["-bf", "0"]));
        let o = PathBuf::from("/d/x.mp4");
        let a = strings(&transcode_args(&spec(&i, &o, VideoEncoder::H265, "mp4")).unwrap());
        assert!(a.windows(2).any(|w| w == ["-tag:v", "hvc1"]) && a.contains(&"libx265".to_string()));
    }

    #[test]
    fn incompatible_or_unsafe_requests_are_rejected() {
        let i = PathBuf::from("/t/in.mkv");
        // H.265 en AVI y cualquier recodificación a WebM no están soportadas.
        assert!(transcode_args(&spec(&i, Path::new("/d/x.avi"), VideoEncoder::H265, "avi")).is_err());
        assert!(transcode_args(&spec(&i, Path::new("/d/x.webm"), VideoEncoder::H264, "webm")).is_err());
        // Extensión que no coincide, o rutas relativas.
        assert!(transcode_args(&spec(&i, Path::new("/d/x.mkv"), VideoEncoder::H264, "mp4")).is_err());
        assert!(transcode_args(&spec(Path::new("in.mkv"), Path::new("/d/x.mp4"), VideoEncoder::H264, "mp4")).is_err());
        assert_eq!(VideoEncoder::from_label("H.265"), Some(VideoEncoder::H265));
        assert_eq!(VideoEncoder::from_label("VP9"), None);
    }

    #[test]
    fn progress_blocks_are_turned_into_fraction_speed_and_eta() {
        let mut acc = ProgressAcc::default();
        let d = Some(100_000_000); // 100 s
        assert!(acc.feed("frame=10", d).is_none());
        assert!(acc.feed("out_time_us=25000000", d).is_none());
        assert!(acc.feed("speed=2.5x", d).is_none());
        let p = acc.feed("progress=continue", d).unwrap();
        assert_eq!(p.fraction, Some(0.25));
        assert_eq!(p.speed, Some(2.5));
        assert_eq!(p.eta_secs, Some(30)); // 75 s restantes a 2.5x
        // Sin duración conocida no se inventa un porcentaje.
        let p = ProgressAcc { out_time_us: Some(5), speed: None }.feed("progress=end", None).unwrap();
        assert_eq!((p.fraction, p.eta_secs), (None, None));
    }

    #[cfg(unix)]
    fn find_tool(name: &str) -> Option<PathBuf> {
        std::env::var_os("PATH")?.to_str()?.split(':').map(|d| Path::new(d).join(name)).find(|p| p.is_file())
    }

    #[cfg(unix)]
    fn probe_video_codec(file: &Path) -> Option<String> {
        let ffprobe = find_tool("ffprobe")?;
        let out = std::process::Command::new(ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"])
            .arg(file)
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Prueba con el FFmpeg real (se omite si no está instalado).
    #[cfg(unix)]
    #[test]
    fn real_ffmpeg_recodes_vp9_to_h264_and_h265() {
        let Some(ffmpeg) = find_tool("ffmpeg") else {
            eprintln!("ffmpeg no disponible: prueba omitida");
            return;
        };
        let dir = std::env::temp_dir().join(format!("umd-tc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("in put.mkv");
        let made = std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=2:s=320x180:r=30", "-f", "lavfi", "-i", "sine=d=2"])
            .args(["-c:v", "libvpx-vp9", "-c:a", "aac"])
            .arg(&input)
            .status()
            .unwrap();
        assert!(made.success(), "no se pudo crear el vídeo de prueba");

        for (enc, container, expected) in
            [(VideoEncoder::H264, "mp4", "h264"), (VideoEncoder::H264, "avi", "h264"), (VideoEncoder::H265, "mkv", "hevc")]
        {
            let output = dir.join(format!("Mi vídeo.{container}"));
            let mut updates = 0;
            run_transcode(&ffmpeg, &spec(&input, &output, enc, container), Some(2), &DownloadControl::new(), |p| {
                assert!(p.fraction.is_none_or(|f| (0.0..=1.0).contains(&f)));
                updates += 1;
            })
            .unwrap_or_else(|e| panic!("{enc:?}/{container}: {e}"));
            assert!(output.metadata().unwrap().len() > 0);
            assert!(updates >= 1, "sin avances de progreso");
            if let Some(codec) = probe_video_codec(&output) {
                assert_eq!(codec, expected, "{container}");
            }
        }
        // Sin sobrescritura, un destino existente no se machaca y se informa del error.
        let existing = dir.join("Mi vídeo.mp4");
        let before = existing.metadata().unwrap().len();
        let err = run_transcode(&ffmpeg, &spec(&input, &existing, VideoEncoder::H264, "mp4"), Some(2), &DownloadControl::new(), |_| {});
        assert!(err.is_err());
        assert_eq!(existing.metadata().unwrap().len(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_a_transcode_kills_the_process_tree() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("umd-tc-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("fake-ffmpeg");
        std::fs::write(&tool, "#!/bin/sh\nsleep 30 &\nwait\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (i, o) = (dir.join("in.mkv"), dir.join("out.mp4"));
        let control = DownloadControl::new();
        let canceller = control.clone();
        let t = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(300));
            canceller.cancel();
        });
        let started = std::time::Instant::now();
        let r = run_transcode(&tool, &spec(&i, &o, VideoEncoder::H264, "mp4"), None, &control, |_| {});
        t.join().unwrap();
        assert!(matches!(r, Err(EngineError::Cancelled)));
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "no terminó el árbol de procesos");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failures_are_explained_and_sanitised() {
        let m = describe_failure(&["Unknown encoder 'libx265'".to_string()], VideoEncoder::H265);
        assert!(m.contains("libx265") && m.contains("compilación completa"));
        let m = describe_failure(&["Error \u{202E}raro".to_string(), String::new()], VideoEncoder::H264);
        assert!(m.starts_with("FFmpeg no pudo recodificar") && !m.contains('\u{202E}'));
    }
}
