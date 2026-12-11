//! Ejecución controlada de procesos externos.
//!
//! - Los procesos se inician solo cuando hacen falta y nunca quedan en segundo plano.
//! - Sin shell: `Command` con argumentos separados.
//! - Cancelar o agotar el tiempo termina el árbol de procesos completo
//!   (yt-dlp lanza FFmpeg como hijo), para no dejar procesos huérfanos.
//! - En Windows no se abre ninguna ventana de consola.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{classify_failure, EngineError};
use crate::progress::{parse_line, LineEvent, Progress};

/// Prepara un `Command` con la configuración común a todas las herramientas.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        // Salida en UTF-8 aunque la consola de Windows use otra página de códigos.
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

pub(crate) fn spawn_error(program: &Path, e: std::io::Error) -> EngineError {
    EngineError::Spawn(format!("{} ({e})", program.display()))
}

/// Termina un proceso y todos sus descendientes.
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let pid = pid.to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", pid.as_str(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    #[cfg(unix)]
    {
        let group = format!("-{pid}");
        let _ = Command::new("kill")
            .args(["-KILL", "--", group.as_str()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn read_all<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    })
}

/// Salida completa de un proceso de corta duración.
pub struct Captured {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Ejecuta un proceso, captura su salida y lo termina si supera `timeout`.
pub fn run_capture(program: &Path, args: &[OsString], timeout: Duration) -> Result<Captured, EngineError> {
    let mut child = command(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| spawn_error(program, e))?;
    let pid = child.id();
    let out = read_all(child.stdout.take().expect("stdout canalizado"));
    let err = read_all(child.stderr.take().expect("stderr canalizado"));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out.join();
                    let _ = err.join();
                    return Err(EngineError::Timeout);
                }
                thread::sleep(Duration::from_millis(40));
            }
            Err(e) => {
                kill_process_tree(pid);
                let _ = child.wait();
                return Err(spawn_error(program, e));
            }
        }
    };
    Ok(Captured {
        success: status.success(),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// Permite cancelar una descarga desde otro hilo.
#[derive(Clone, Default)]
pub struct DownloadControl {
    inner: Arc<ControlInner>,
}

#[derive(Default)]
struct ControlInner {
    cancelled: AtomicBool,
    paused: AtomicBool,
    pid: Mutex<Option<u32>>,
}

impl DownloadControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Marca la descarga como cancelada y termina el proceso si ya está en marcha.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        let pid = *self.inner.pid.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pid) = pid {
            kill_process_tree(pid);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::SeqCst)
    }

    /// Pausa: termina el proceso (yt-dlp conserva los `.part` y se reanuda volviendo a lanzarlo).
    pub fn pause(&self) {
        self.inner.paused.store(true, Ordering::SeqCst);
        let pid = *self.inner.pid.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pid) = pid {
            kill_process_tree(pid);
        }
    }

    /// Quita la marca de pausa antes de volver a lanzar la descarga.
    pub fn clear_pause(&self) {
        self.inner.paused.store(false, Ordering::SeqCst);
    }

    pub(crate) fn set_pid(&self, pid: Option<u32>) {
        *self.inner.pid.lock().unwrap_or_else(|p| p.into_inner()) = pid;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadEvent {
    /// El proceso se ha iniciado.
    Started,
    /// Empieza una pista nueva (0 = primera, 1 = segunda...).
    StreamStarted(u32),
    Progress(Progress),
    /// Postproceso (combinar pistas).
    Processing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadOutcome {
    /// Archivo final, si yt-dlp lo indicó.
    pub output_path: Option<PathBuf>,
}

/// Conserva las últimas `keep` líneas de un flujo (para diagnosticar errores).
pub(crate) fn collect_tail<R: Read>(reader: R, keep: usize) -> Vec<String> {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim_end().to_string();
        buf.clear();
        if tail.len() == keep {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    tail.into()
}

/// Ejecuta una descarga y bloquea hasta que termina (llamar desde un hilo de
/// trabajo, nunca desde el hilo de la interfaz).
pub fn run_download(
    program: &Path,
    args: &[OsString],
    control: &DownloadControl,
    mut on_event: impl FnMut(DownloadEvent),
) -> Result<DownloadOutcome, EngineError> {
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    if control.is_paused() {
        return Err(EngineError::Paused);
    }
    let mut child = command(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| spawn_error(program, e))?;
    let pid = child.id();
    control.set_pid(Some(pid));
    // Si se canceló entre la comprobación y el registro del pid, nadie habría
    // matado el proceso: se hace aquí.
    if control.is_cancelled() || control.is_paused() {
        kill_process_tree(pid);
    }

    let stdout = child.stdout.take().expect("stdout canalizado");
    let stderr = child.stderr.take().expect("stderr canalizado");
    let stderr_thread = thread::spawn(move || collect_tail(stderr, 60));

    on_event(DownloadEvent::Started);

    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    let mut streams_started = 0u32;
    let mut final_path: Option<PathBuf> = None;
    let mut merged = false;
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim_end().to_string();
        buf.clear();
        match parse_line(&line) {
            LineEvent::Progress(p) => on_event(DownloadEvent::Progress(p)),
            LineEvent::Destination(path) => {
                on_event(DownloadEvent::StreamStarted(streams_started));
                streams_started += 1;
                if !merged {
                    final_path = Some(PathBuf::from(path));
                }
            }
            LineEvent::Processing(path) => {
                if let Some(path) = path {
                    merged = true;
                    final_path = Some(PathBuf::from(path));
                }
                on_event(DownloadEvent::Processing);
            }
            LineEvent::Other => {}
        }
    }

    let status = child.wait();
    control.set_pid(None);
    let stderr_lines = stderr_thread.join().unwrap_or_default();

    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    match status {
        Ok(s) if s.success() => Ok(DownloadOutcome { output_path: final_path }),
        // Si terminó bien justo al pausar, no se pierde el resultado; si no, queda en pausa.
        Ok(_) if control.is_paused() => Err(EngineError::Paused),
        Ok(_) => Err(EngineError::Failed(classify_failure(&stderr_lines))),
        Err(e) => Err(spawn_error(program, e)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn fake_tool(name: &str, body: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("umd-proc-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fake-yt-dlp");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path)
    }

    #[test]
    fn final_path_follows_a_remux_to_another_container() {
        let (dir, tool) = fake_tool(
            "remux",
            r#"echo '[download] Destination: /d/v.mp4'
echo 'UMDP|finished|100|100|NA|NA|NA'
echo '[VideoRemuxer] Remuxing video from mp4 to mkv; Destination: /d/v.mkv'"#,
        );
        let out = run_download(&tool, &[], &DownloadControl::new(), |_| {}).unwrap();
        assert_eq!(out.output_path, Some(PathBuf::from("/d/v.mkv")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reports_progress_streams_and_final_path() {
        let (dir, tool) = fake_tool(
            "ok",
            r#"echo '[download] Destination: /d/v.f137.mp4'
echo 'UMDP|downloading|50|100|NA|10|5'
echo 'UMDP|finished|100|100|NA|NA|NA'
echo '[download] Destination: /d/v.f140.m4a'
echo 'UMDP|downloading|10|20|NA|5|2'
echo '[Merger] Merging formats into "/d/v.mp4"'"#,
        );
        let mut events = Vec::new();
        let out = run_download(&tool, &[], &DownloadControl::new(), |e| events.push(e)).unwrap();
        assert_eq!(out.output_path, Some(PathBuf::from("/d/v.mp4")));
        assert_eq!(events[0], DownloadEvent::Started);
        assert!(events.contains(&DownloadEvent::StreamStarted(0)));
        assert!(events.contains(&DownloadEvent::StreamStarted(1)));
        assert!(events.contains(&DownloadEvent::Processing));
        let progress = events.iter().filter(|e| matches!(e, DownloadEvent::Progress(_))).count();
        assert_eq!(progress, 3);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn nonzero_exit_becomes_friendly_error() {
        let (dir, tool) = fake_tool("fail", "echo 'ERROR: [youtube] x: Private video' >&2\nexit 1");
        let err = run_download(&tool, &[], &DownloadControl::new(), |_| {}).unwrap_err();
        assert!(err.to_string().contains("privado"), "{err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancel_kills_the_whole_process_tree_quickly() {
        let (dir, tool) = fake_tool("cancel", "echo 'UMDP|downloading|1|100|NA|1|99'\nsleep 30\n");
        let control = DownloadControl::new();
        let c2 = control.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            c2.cancel();
        });
        let started = Instant::now();
        let err = run_download(&tool, &[], &control, |_| {}).unwrap_err();
        canceller.join().unwrap();
        assert!(matches!(err, EngineError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(10), "tardó {:?}", started.elapsed());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pause_stops_the_process_and_can_be_resumed() {
        let (dir, tool) = fake_tool("pause", "echo '[download] Destination: /d/v.mp4'\nsleep 30");
        let control = DownloadControl::new();
        let c2 = control.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            c2.pause();
        });
        let start = Instant::now();
        let err = run_download(&tool, &[], &control, |_| {}).unwrap_err();
        t.join().unwrap();
        assert!(matches!(err, EngineError::Paused), "{err:?}");
        assert!(start.elapsed() < Duration::from_secs(5));
        // En pausa no se lanza nada; tras reanudar, sí.
        assert!(matches!(run_download(&tool, &[], &control, |_| {}), Err(EngineError::Paused)));
        control.clear_pause();
        assert!(!control.is_paused());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn already_cancelled_never_spawns() {
        let control = DownloadControl::new();
        control.cancel();
        let err = run_download(Path::new("/no/existe"), &[], &control, |_| {}).unwrap_err();
        assert!(matches!(err, EngineError::Cancelled));
    }

    #[test]
    fn missing_program_is_a_spawn_error() {
        let err = run_download(Path::new("/no/existe"), &[], &DownloadControl::new(), |_| {}).unwrap_err();
        assert!(matches!(err, EngineError::Spawn(_)));
    }

    #[test]
    fn capture_times_out_and_does_not_leave_the_process() {
        let (dir, tool) = fake_tool("slow", "sleep 30");
        let started = Instant::now();
        let err = run_capture(&tool, &[], Duration::from_millis(300)).err().unwrap();
        assert!(matches!(err, EngineError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn capture_returns_output() {
        let (dir, tool) = fake_tool("cap", "echo hola; echo adios >&2");
        let c = run_capture(&tool, &[], Duration::from_secs(5)).unwrap();
        assert!(c.success);
        assert_eq!(String::from_utf8_lossy(&c.stdout).trim(), "hola");
        assert_eq!(String::from_utf8_lossy(&c.stderr).trim(), "adios");
        let _ = fs::remove_dir_all(dir);
    }
}
