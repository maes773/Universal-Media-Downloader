//! Instalación de dependencias (yt-dlp, FFmpeg + FFprobe) en la carpeta `tools`.
//!
//! No añade ninguna librería de red: descarga con el `curl` y extrae con el `tar` que
//! trae Windows 10/11 (`System32`), ambos como procesos con argumentos separados.
//! Solo HTTPS, y **nada se instala sin comprobar su SHA-256** contra la lista de sumas
//! que publica el mismo proyecto. Los archivos se escriben con un nombre temporal y solo
//! se renombran al final, así nunca queda una herramienta a medias.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::error::EngineError;
use crate::process::{command, kill_process_tree, spawn_error, DownloadControl};

const SUMS_TIMEOUT_SECS: &str = "60";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dependency {
    YtDlp,
    /// FFmpeg y FFprobe vienen en el mismo paquete.
    Ffmpeg,
}

impl Dependency {
    pub const ALL: [Dependency; 2] = [Dependency::YtDlp, Dependency::Ffmpeg];

    pub fn name(self) -> &'static str {
        match self {
            Dependency::YtDlp => "yt-dlp",
            Dependency::Ffmpeg => "FFmpeg y FFprobe",
        }
    }

    /// Nombres (sin extensión) de los programas que instala.
    pub fn programs(self) -> &'static [&'static str] {
        match self {
            Dependency::YtDlp => &["yt-dlp"],
            Dependency::Ffmpeg => &["ffmpeg", "ffprobe"],
        }
    }
}

/// De dónde se descarga un paquete.
#[derive(Debug, Clone)]
pub struct Package {
    pub url: String,
    /// Lista de sumas SHA-256 (`<hash>  <archivo>` por línea).
    pub sums_url: String,
    /// Nombre del archivo tal y como aparece en la lista de sumas.
    pub asset: String,
    /// Protocolos que `curl` puede usar (`=https`; solo las pruebas usan otro).
    pub proto: &'static str,
}

/// Paquetes oficiales para Windows de 64 bits.
pub fn default_package(dep: Dependency) -> Package {
    match dep {
        Dependency::YtDlp => Package {
            url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe".into(),
            sums_url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS".into(),
            asset: "yt-dlp.exe".into(),
            proto: "=https",
        },
        Dependency::Ffmpeg => Package {
            url: "https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip"
                .into(),
            sums_url: "https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/checksums.sha256".into(),
            asset: "ffmpeg-master-latest-win64-gpl.zip".into(),
            proto: "=https",
        },
    }
}

/// Fase de la instalación, para mostrar en pantalla.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallPhase {
    Downloading(Option<f32>),
    Verifying,
    Extracting,
    Installing,
}

/// Herramientas del sistema que usa el instalador.
#[derive(Debug, Clone)]
pub struct SystemTools {
    pub curl: PathBuf,
    pub tar: PathBuf,
}

impl SystemTools {
    /// En Windows, las de `System32` (ruta absoluta, sin depender del `PATH`).
    pub fn locate() -> Result<Self, EngineError> {
        let find = |name: &str| -> Option<PathBuf> {
            #[cfg(windows)]
            {
                let root = std::env::var_os("SystemRoot")?;
                let p = PathBuf::from(root).join("System32").join(format!("{name}.exe"));
                p.is_file().then_some(p)
            }
            #[cfg(not(windows))]
            {
                crate::tools::find_tool(name, &[])
            }
        };
        match (find("curl"), find("tar")) {
            (Some(curl), Some(tar)) => Ok(Self { curl, tar }),
            _ => Err(EngineError::Failed(
                "No se encontraron «curl» y «tar» del sistema (vienen con Windows 10 versión 1803 o posterior). Descarga las herramientas a mano y cópialas en «tools»."
                    .to_string(),
            )),
        }
    }
}

// ----------------------------------------------------------------- SHA-256

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    filled: usize,
    total: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            block: [0; 64],
            filled: 0,
            total: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        while !data.is_empty() {
            let take = (64 - self.filled).min(data.len());
            self.block[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == 64 {
                let block = self.block;
                Self::compress(&mut self.state, &block);
                self.filled = 0;
            }
        }
    }

    fn finish(mut self) -> String {
        let bits = self.total * 8;
        self.update(&[0x80]);
        while self.filled != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        self.state.iter().map(|w| format!("{w:08x}")).collect()
    }
}

/// SHA-256 (hexadecimal en minúsculas) de un archivo, leído por bloques.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish())
}

/// Busca en una lista de sumas (`<hash>  <archivo>` o `<hash> *<archivo>`) el hash de `asset`.
pub fn find_checksum(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hash = it.next()?;
        let name = it.next()?.trim_start_matches('*');
        (name == asset && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

// ---------------------------------------------------------------- descarga

/// Extrae el último porcentaje de la salida de `curl --progress-bar` («#### 12.3%»).
fn parse_curl_percent(chunk: &str) -> Option<f32> {
    let end = chunk.rfind('%')?;
    let start = chunk[..end].rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |i| i + 1);
    chunk[start..end].parse::<f32>().ok().map(|p| (p / 100.0).clamp(0.0, 1.0))
}

fn run_curl(
    tools: &SystemTools,
    pkg: &Package,
    url: &str,
    output: &Path,
    show_progress: bool,
    control: &DownloadControl,
    mut on_percent: impl FnMut(Option<f32>),
) -> Result<(), EngineError> {
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let mut cmd = command(&tools.curl);
    cmd.args(["--fail", "--location", "--silent", "--show-error", "--max-redirs", "5", "--proto", pkg.proto])
        .args(["--connect-timeout", "30", "--max-time", if show_progress { "1800" } else { SUMS_TIMEOUT_SECS }]);
    if show_progress {
        // `--silent` y `--progress-bar` a la vez: solo la barra, sin mensajes de estado.
        cmd.arg("--progress-bar");
    }
    cmd.arg("--output").arg(output).arg("--").arg(url);
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| spawn_error(&tools.curl, e))?;
    control.set_pid(Some(child.id()));
    if control.is_cancelled() {
        kill_process_tree(child.id());
    }
    let mut stderr = child.stderr.take().expect("stderr canalizado");
    let mut all = String::new();
    let mut buf = [0u8; 512];
    while let Ok(n) = stderr.read(&mut buf) {
        if n == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        if show_progress {
            on_percent(parse_curl_percent(&text));
        }
        if all.len() < 4000 {
            all.push_str(&text);
        }
    }
    let status = child.wait();
    control.set_pid(None);
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => {
            let detail = umd_compat::sanitize_text(all.trim(), 120);
            Err(EngineError::Failed(format!(
                "No se pudo descargar «{}»{}. Comprueba tu conexión a Internet.",
                pkg.asset,
                if detail.is_empty() { String::new() } else { format!(" ({detail})") }
            )))
        }
        Err(e) => Err(spawn_error(&tools.curl, e)),
    }
}

/// Archivo `<final>.umd-new` junto al destino y lo renombra encima al final.
fn publish(from: &Path, to: &Path) -> Result<(), EngineError> {
    let staged = to.with_extension(format!("{}.umd-new", to.extension().and_then(|e| e.to_str()).unwrap_or("")));
    let _ = fs::remove_file(&staged);
    fs::copy(from, &staged)
        .and_then(|_| fs::rename(&staged, to))
        .map_err(|e| {
            let _ = fs::remove_file(&staged);
            EngineError::Failed(format!("No se pudo guardar «{}» en la carpeta tools: {e}", to.display()))
        })
}

/// Carpeta de trabajo temporal que se borra siempre.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Descarga la lista de sumas oficial y devuelve el SHA-256 de `pkg.asset`.
pub(crate) fn fetch_checksum(
    tools: &SystemTools,
    pkg: &Package,
    work: &Path,
    control: &DownloadControl,
) -> Result<String, EngineError> {
    let sums_file = work.join("sums.txt");
    run_curl(tools, pkg, &pkg.sums_url, &sums_file, false, control, |_| {})?;
    let sums = fs::read_to_string(&sums_file).unwrap_or_default();
    find_checksum(&sums, &pkg.asset).ok_or_else(|| {
        EngineError::Failed(format!(
            "No se encontró la suma de comprobación de «{}»; por seguridad no se instala.",
            pkg.asset
        ))
    })
}

const RECORD_FILE: &str = "umd-installed.txt";

/// Lo que UMD instaló: `programa=sha256 del paquete`. Sirve para saber si hay una versión nueva.
pub fn read_record(tools_dir: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(tools_dir.join(RECORD_FILE)).ok()?;
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k == key && v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit())).then(|| v.to_string())
    })
}

fn write_record(tools_dir: &Path, key: &str, hash: &str) {
    let path = tools_dir.join(RECORD_FILE);
    let old = fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = old.lines().filter(|l| !l.starts_with(&format!("{key}="))).map(String::from).collect();
    lines.push(format!("{key}={hash}"));
    // Es solo información: si no se puede guardar, la instalación sigue siendo válida.
    let _ = fs::write(path, lines.join("\n") + "\n");
}

/// Descarga, verifica e instala `dep` en `tools_dir`. Devuelve los archivos instalados.
/// Bloquea: llamar desde un hilo de trabajo.
pub fn install(
    dep: Dependency,
    pkg: &Package,
    tools: &SystemTools,
    tools_dir: &Path,
    work_dir: &Path,
    control: &DownloadControl,
    mut on_phase: impl FnMut(InstallPhase),
) -> Result<Vec<PathBuf>, EngineError> {
    fs::create_dir_all(tools_dir)
        .map_err(|e| EngineError::Failed(format!("No se pudo crear la carpeta «tools»: {e}")))?;
    let scratch = Scratch(work_dir.join(format!("install-{}", dep.programs()[0])));
    let _ = fs::remove_dir_all(&scratch.0);
    fs::create_dir_all(&scratch.0)
        .map_err(|e| EngineError::Failed(format!("No se pudo crear la carpeta temporal: {e}")))?;

    // 1. Suma de comprobación oficial.
    let expected = fetch_checksum(tools, pkg, &scratch.0, control)?;

    // 2. Descarga.
    let archive = scratch.0.join("download.bin");
    on_phase(InstallPhase::Downloading(None));
    run_curl(tools, pkg, &pkg.url, &archive, true, control, |p| {
        if p.is_some() {
            on_phase(InstallPhase::Downloading(p));
        }
    })?;

    // 3. Verificación.
    on_phase(InstallPhase::Verifying);
    let actual = sha256_file(&archive).map_err(|e| EngineError::Failed(format!("No se pudo leer la descarga: {e}")))?;
    if actual != expected {
        return Err(EngineError::Failed(format!(
            "La descarga de «{}» está dañada o fue alterada (la suma SHA-256 no coincide); no se ha instalado.",
            pkg.asset
        )));
    }
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }

    // 4. Instalación.
    let suffix = std::env::consts::EXE_SUFFIX;
    let mut installed = Vec::new();
    match dep {
        Dependency::YtDlp => {
            on_phase(InstallPhase::Installing);
            let target = tools_dir.join(format!("yt-dlp{suffix}"));
            publish(&archive, &target)?;
            installed.push(target);
        }
        Dependency::Ffmpeg => {
            on_phase(InstallPhase::Extracting);
            let out = scratch.0.join("extract");
            fs::create_dir_all(&out).map_err(|e| EngineError::Failed(format!("No se pudo extraer: {e}")))?;
            let status = command(&tools.tar)
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(&out)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| spawn_error(&tools.tar, e))?;
            if !status.success() {
                return Err(EngineError::Failed("No se pudo extraer el paquete de FFmpeg.".to_string()));
            }
            on_phase(InstallPhase::Installing);
            for program in dep.programs() {
                let file = format!("{program}{suffix}");
                let source = find_in_bin(&out, &file).ok_or_else(|| {
                    EngineError::Failed(format!("El paquete descargado no contiene {file}."))
                })?;
                let target = tools_dir.join(&file);
                publish(&source, &target)?;
                installed.push(target);
            }
        }
    }
    write_record(tools_dir, dep.programs()[0], &actual);
    Ok(installed)
}

/// `<raíz>/<carpeta del paquete>/bin/<file>` (el paquete trae una única carpeta raíz).
fn find_in_bin(extract_dir: &Path, file: &str) -> Option<PathBuf> {
    fs::read_dir(extract_dir)
        .ok()?
        .flatten()
        .map(|root| root.path().join("bin").join(file))
        .find(|p| p.is_file())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("umd-inst-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sha256_matches_known_vectors() {
        let d = temp("sha");
        let f = d.join("x");
        fs::write(&f, b"abc").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        fs::write(&f, b"").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        // Más de un bloque (56 bytes fuerzan un bloque extra de relleno).
        fs::write(&f, b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        fs::write(&f, vec![b'a'; 1_000_000]).unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn checksum_lines_in_both_formats_are_parsed() {
        let h = "a".repeat(64);
        let sums = format!("{h}  other.zip\n{}  yt-dlp.exe\n{} *ffmpeg.zip\n", "b".repeat(64), "C".repeat(64));
        assert_eq!(find_checksum(&sums, "yt-dlp.exe"), Some("b".repeat(64)));
        assert_eq!(find_checksum(&sums, "ffmpeg.zip"), Some("c".repeat(64)));
        assert_eq!(find_checksum(&sums, "missing"), None);
        assert_eq!(find_checksum("short  yt-dlp.exe", "yt-dlp.exe"), None);
    }

    #[test]
    fn curl_progress_percent_is_parsed() {
        assert_eq!(parse_curl_percent("######   12.5%"), Some(0.125));
        assert_eq!(parse_curl_percent("###### 100.0%\r"), Some(1.0));
        assert_eq!(parse_curl_percent("sin porcentaje"), None);
    }

    fn system() -> Option<SystemTools> {
        SystemTools::locate().ok()
    }

    fn file_package(dir: &Path, asset: &str, hash: &str) -> Package {
        fs::write(dir.join("sums.txt"), format!("{hash}  {asset}\n")).unwrap();
        Package {
            url: format!("file://{}", dir.join(asset).display()),
            sums_url: format!("file://{}", dir.join("sums.txt").display()),
            asset: asset.into(),
            proto: "=file",
        }
    }

    #[test]
    fn installs_a_single_file_only_when_the_checksum_matches() {
        let Some(tools) = system() else { return };
        let (src, tools_dir, work) = (temp("src1"), temp("tools1"), temp("work1"));
        fs::write(src.join("yt-dlp"), b"binario falso").unwrap();
        let good = sha256_file(&src.join("yt-dlp")).unwrap();
        let control = DownloadControl::new();

        let bad_pkg = file_package(&src, "yt-dlp", &"0".repeat(64));
        let err = install(Dependency::YtDlp, &bad_pkg, &tools, &tools_dir, &work, &control, |_| {}).unwrap_err();
        assert!(err.to_string().contains("no coincide"), "{err}");
        assert!(!tools_dir.join("yt-dlp").exists());
        assert!(!work.join("install-yt-dlp").exists(), "la carpeta temporal se borra");

        let pkg = file_package(&src, "yt-dlp", &good);
        let mut phases = Vec::new();
        let done = install(Dependency::YtDlp, &pkg, &tools, &tools_dir, &work, &control, |p| phases.push(p)).unwrap();
        assert_eq!(done, vec![tools_dir.join("yt-dlp")]);
        assert_eq!(fs::read(tools_dir.join("yt-dlp")).unwrap(), b"binario falso");
        assert_eq!(read_record(&tools_dir, "yt-dlp"), Some(good.clone()), "queda registrado lo instalado");
        assert!(phases.contains(&InstallPhase::Verifying) && phases.contains(&InstallPhase::Installing));
        assert!(fs::read_dir(&tools_dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains("umd-new")));
        for d in [src, tools_dir, work] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn installs_ffmpeg_and_ffprobe_from_an_archive() {
        let Some(tools) = system() else { return };
        let (src, tools_dir, work) = (temp("src2"), temp("tools2"), temp("work2"));
        let pack = src.join("pack/ffmpeg-x/bin");
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("ffmpeg"), b"ff").unwrap();
        fs::write(pack.join("ffprobe"), b"fp").unwrap();
        fs::write(pack.join("ffplay"), b"no").unwrap();
        let ok = std::process::Command::new(&tools.tar)
            .args(["-czf"]).arg(src.join("ffmpeg.tgz")).arg("-C").arg(src.join("pack")).arg("ffmpeg-x")
            .status().map(|s| s.success()).unwrap_or(false);
        assert!(ok);
        let hash = sha256_file(&src.join("ffmpeg.tgz")).unwrap();
        let pkg = file_package(&src, "ffmpeg.tgz", &hash);
        let done = install(Dependency::Ffmpeg, &pkg, &tools, &tools_dir, &work, &DownloadControl::new(), |_| {}).unwrap();
        assert_eq!(done.len(), 2);
        assert_eq!(fs::read(tools_dir.join("ffmpeg")).unwrap(), b"ff");
        assert_eq!(fs::read(tools_dir.join("ffprobe")).unwrap(), b"fp");
        assert!(!tools_dir.join("ffplay").exists());
        for d in [src, tools_dir, work] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_missing_source_reports_a_friendly_error_and_installs_nothing() {
        let Some(tools) = system() else { return };
        let (src, tools_dir, work) = (temp("src3"), temp("tools3"), temp("work3"));
        let pkg = file_package(&src, "nada", &"1".repeat(64));
        let err = install(Dependency::YtDlp, &pkg, &tools, &tools_dir, &work, &DownloadControl::new(), |_| {}).unwrap_err();
        assert!(err.to_string().contains("No se pudo descargar"), "{err}");
        assert!(fs::read_dir(&tools_dir).unwrap().next().is_none());
        for d in [src, tools_dir, work] {
            let _ = fs::remove_dir_all(d);
        }
    }
}
