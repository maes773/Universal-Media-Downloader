//! Aceleración por hardware (GPU) para recodificar.
//!
//! Solo se usan codificadores de GPU que FFmpeg declara **y** que han demostrado
//! funcionar en este equipo: se hace una codificación de prueba de unos fotogramas
//! con exactamente los mismos argumentos que usará la recodificación real.
//! Nunca se acepta un nombre de codificador arbitrario (vienen de los ajustes).

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::process::command;
use crate::transcode::VideoEncoder;

/// Familias de codificadores por GPU, por orden de preferencia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accel {
    /// NVIDIA.
    Nvenc,
    /// Intel (Quick Sync).
    Qsv,
    /// AMD.
    Amf,
}

impl Accel {
    pub const ALL: [Accel; 3] = [Accel::Nvenc, Accel::Qsv, Accel::Amf];

    /// Nombre estable para guardar en los ajustes.
    pub fn id(self) -> &'static str {
        match self {
            Accel::Nvenc => "nvenc",
            Accel::Qsv => "qsv",
            Accel::Amf => "amf",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// Nombre para mostrar.
    pub fn label(self) -> &'static str {
        match self {
            Accel::Nvenc => "GPU NVIDIA (NVENC)",
            Accel::Qsv => "GPU Intel (Quick Sync)",
            Accel::Amf => "GPU AMD (AMF)",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Accel::Nvenc => "nvenc",
            Accel::Qsv => "qsv",
            Accel::Amf => "amf",
        }
    }

    /// Nombre del codificador de FFmpeg (`h264_nvenc`, `hevc_qsv`…).
    pub fn encoder_name(self, codec: VideoEncoder) -> String {
        let base = match codec {
            VideoEncoder::H264 => "h264",
            VideoEncoder::H265 => "hevc",
        };
        format!("{base}_{}", self.suffix())
    }

    /// Argumentos de vídeo (codificador, calidad y formato de píxel).
    pub fn video_args(self, codec: VideoEncoder) -> Vec<String> {
        let name = self.encoder_name(codec);
        let quality = match codec {
            VideoEncoder::H264 => 23,
            VideoEncoder::H265 => 27,
        };
        let s = |v: &str| v.to_string();
        match self {
            Accel::Nvenc => vec![
                s("-c:v"), name, s("-preset"), s("p4"), s("-rc"), s("vbr"), s("-cq"), quality.to_string(),
                s("-b:v"), s("0"), s("-pix_fmt"), s("yuv420p"),
            ],
            Accel::Qsv => vec![
                s("-c:v"), name, s("-global_quality"), quality.to_string(), s("-pix_fmt"), s("nv12"),
            ],
            Accel::Amf => vec![
                s("-c:v"), name, s("-quality"), s("balanced"), s("-rc"), s("cqp"), s("-qp_i"),
                quality.to_string(), s("-qp_p"), (quality + 2).to_string(), s("-pix_fmt"), s("yuv420p"),
            ],
        }
    }
}

/// Qué puede hacer la GPU de este equipo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HwSupport {
    pub h264: Option<Accel>,
    pub h265: Option<Accel>,
}

impl HwSupport {
    pub fn for_codec(&self, codec: VideoEncoder) -> Option<Accel> {
        match codec {
            VideoEncoder::H264 => self.h264,
            VideoEncoder::H265 => self.h265,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.h264.is_none() && self.h265.is_none()
    }
}

/// Nombres de codificadores que lista la salida de `ffmpeg -encoders`.
fn listed_encoders(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let flags = it.next()?;
            // Las líneas de codificadores empiezan por V/A/S + indicadores («V....D»).
            (flags.len() == 6 && flags.starts_with('V')).then(|| it.next().map(String::from)).flatten()
        })
        .collect()
}

const TEST_TIMEOUT: Duration = Duration::from_secs(25);

/// Codifica unos fotogramas de prueba con el codificador de GPU. `true` si FFmpeg termina bien.
fn test_encode(ffmpeg: &Path, accel: Accel, codec: VideoEncoder) -> bool {
    let mut cmd = command(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=320x240:r=25:d=0.5"]);
    cmd.args(accel.video_args(codec));
    cmd.args(["-frames:v", "5", "-f", "null", "-"]);
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
        return false;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < TEST_TIMEOUT => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                // Un controlador colgado no debe bloquear el arranque ni dejar procesos.
                crate::process::kill_process_tree(child.id());
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Averigua qué codificadores de GPU funcionan. Bloquea (unos segundos): llamar desde un hilo.
pub fn detect(ffmpeg: &Path) -> HwSupport {
    let Ok(out) = command(ffmpeg).args(["-hide_banner", "-encoders"]).stdin(Stdio::null()).output() else {
        return HwSupport::default();
    };
    let listed = listed_encoders(&String::from_utf8_lossy(&out.stdout));
    let find = |codec: VideoEncoder| {
        Accel::ALL
            .into_iter()
            .filter(|a| listed.contains(&a.encoder_name(codec)))
            .find(|a| test_encode(ffmpeg, *a, codec))
    };
    HwSupport { h264: find(VideoEncoder::H264), h265: find(VideoEncoder::H265) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = " V....D libx264              libx264 H.264\n V....D h264_nvenc           NVIDIA NVENC H.264 encoder\n A....D aac                  AAC\n V....D hevc_amf             AMD AMF HEVC encoder\n ------\n Encoders:\n";

    #[test]
    fn only_video_encoder_lines_are_parsed() {
        let names = listed_encoders(LISTING);
        assert_eq!(names, ["libx264", "h264_nvenc", "hevc_amf"]);
    }

    #[test]
    fn encoder_names_and_ids_are_fixed_and_round_trip() {
        assert_eq!(Accel::Nvenc.encoder_name(VideoEncoder::H264), "h264_nvenc");
        assert_eq!(Accel::Qsv.encoder_name(VideoEncoder::H265), "hevc_qsv");
        assert_eq!(Accel::Amf.encoder_name(VideoEncoder::H265), "hevc_amf");
        for a in Accel::ALL {
            assert_eq!(Accel::from_id(a.id()), Some(a));
        }
        assert_eq!(Accel::from_id("libx264; calc"), None);
        for a in Accel::ALL {
            let args = a.video_args(VideoEncoder::H264);
            assert_eq!(args[0], "-c:v");
            assert_eq!(args[1], a.encoder_name(VideoEncoder::H264));
        }
    }

    #[cfg(unix)]
    mod fake {
        use super::*;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        fn fake_ffmpeg(name: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
            let dir = std::env::temp_dir().join(format!("umd-hw-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let p = dir.join("ffmpeg");
            fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            (dir, p)
        }

        const SCRIPT: &str = r#"case "$*" in
  *-encoders*) printf ' V....D h264_nvenc NVENC\n V....D hevc_nvenc NVENC\n V....D h264_qsv QSV\n'; exit 0;;
esac
case "$*" in
  *h264_nvenc*) exit 0;;
  *hevc_nvenc*) echo "driver demasiado antiguo" >&2; exit 1;;
  *h264_qsv*) exit 0;;
esac
exit 1"#;

        #[test]
        fn detect_keeps_only_encoders_that_really_work() {
            let (dir, ffmpeg) = fake_ffmpeg("detect", SCRIPT);
            let hw = detect(&ffmpeg);
            assert_eq!(hw.h264, Some(Accel::Nvenc), "NVENC va antes que QSV");
            assert_eq!(hw.h265, None, "hevc_nvenc está listado pero falla: no se ofrece");
            assert_eq!(hw.for_codec(VideoEncoder::H264), Some(Accel::Nvenc));
            assert!(!hw.is_empty());
            let _ = fs::remove_dir_all(dir);
        }

        #[test]
        fn a_machine_without_gpu_encoders_reports_nothing() {
            let (dir, ffmpeg) = fake_ffmpeg("none", "case \"$*\" in *-encoders*) printf ' V....D libx264 x\\n';; esac\nexit 0");
            assert!(detect(&ffmpeg).is_empty());
            // FFmpeg inexistente: tampoco hay soporte (y no entra en pánico).
            assert!(detect(Path::new("/no/existe/ffmpeg")).is_empty());
            let _ = fs::remove_dir_all(dir);
        }

        #[test]
        fn a_real_ffmpeg_without_gpu_yields_none_or_a_working_encoder() {
            // Con el FFmpeg del sistema (si existe): lo detectado debe ser coherente.
            let Some(ff) = crate::tools::find_tool("ffmpeg", &[]) else { return };
            let hw = detect(&ff);
            for codec in [VideoEncoder::H264, VideoEncoder::H265] {
                if let Some(a) = hw.for_codec(codec) {
                    assert!(test_encode(&ff, a, codec));
                }
            }
        }
    }
}
