//! Servicio principal: análisis, cola de descargas y ajustes.
//!
//! Reglas de concurrencia:
//! - Ninguna operación larga corre en el hilo de la interfaz.
//! - Los eventos (`notify`) se emiten siempre *después* de soltar los
//!   cerrojos internos, así la interfaz puede llamar de vuelta sin bloquearse.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use umd_compat::{
    choose, is_valid_selector, numbered_stem, playlist_item_option, sanitize_file_stem, Choices, DownloadMode,
    DownloadOption, MediaInfo, Selection,
};
use umd_engine::args::download_args;
use umd_engine::{
    analyze_playlist, default_package, fetch_thumbnail, install, normalize_url, probe_version, reveal_file, run_download,
    run_transcode, Accel, NormalizedUrl, PlaylistEntry, PlaylistInfo, UrlKind, Dependency, DownloadControl, HwSupport, InstallPhase, SystemTools, UpdateInfo, DownloadEvent, DownloadOutcome, DownloadSpec, EngineError, ToolPaths, TranscodeSpec,
    VideoEncoder,
};
use umd_storage::{AppPaths, DefaultMode, Settings};

/// Mínimo intervalo entre actualizaciones de progreso hacia la interfaz.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Starting,
    Downloading,
    Processing,
    /// Detenida por el usuario; se puede reanudar (los `.part` se conservan).
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_active(self) -> bool {
        matches!(self, JobState::Starting | JobState::Downloading | JobState::Processing)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, JobState::Completed | JobState::Failed | JobState::Cancelled)
    }
}

/// Estado de una descarga en un instante dado.
#[derive(Debug, Clone, PartialEq)]
pub struct JobSnapshot {
    pub id: JobId,
    /// Nombre del archivo (sin extensión), ya saneado.
    pub title: String,
    pub state: JobState,
    /// Progreso global de la descarga, 0.0 – 1.0.
    pub fraction: f32,
    /// Pista actual (0-based) y número total de pistas.
    pub stream_index: u32,
    pub stream_count: u32,
    /// Se está recodificando el vídeo con FFmpeg (fase posterior a la descarga).
    pub recoding: bool,
    /// Si se recodifica con la GPU, su nombre; `None` = con la CPU.
    pub recode_accel: Option<String>,
    pub downloaded: Option<u64>,
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta_secs: Option<u64>,
    pub output_path: Option<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    JobChanged(JobSnapshot),
    JobRemoved(JobId),
}

/// Resultado de comprobar el nombre de archivo antes de descargar.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCheck {
    /// Nombre saneado (sin extensión).
    pub stem: String,
    /// Ruta completa del archivo que se creará.
    pub path: PathBuf,
    /// Ya existe un archivo, o hay una descarga en cola o en curso, con ese nombre.
    pub exists: bool,
    /// Alternativa libre: «nombre (1)», «nombre (2)»…
    pub unique_stem: String,
}

/// Resultado de analizar una URL.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub info: MediaInfo,
    /// Listas en cascada con la selección inicial (según los ajustes).
    pub choices: Choices,
}

/// Una lista de reproducción analizada (solo sus títulos; cada vídeo se analiza al descargarlo).
#[derive(Debug, Clone)]
pub struct PlaylistAnalysis {
    pub info: PlaylistInfo,
}

/// Qué se ha analizado: un vídeo o una lista de reproducción.
#[derive(Debug, Clone)]
pub enum Analyzed {
    Video(Box<Analysis>),
    Playlist(PlaylistAnalysis),
}

/// Un vídeo marcado de una lista de reproducción.
#[derive(Debug, Clone)]
pub struct PlaylistPick {
    /// Posición en la lista (0-based): da el número del archivo si se numeran.
    pub index: usize,
    pub entry: PlaylistEntry,
    /// Configuración propia elegida por el usuario para este vídeo (ya analizado); puede recodificar.
    /// Sin ella se usa la configuración general de la lista.
    pub custom: Option<(MediaInfo, DownloadOption)>,
}

/// Avance de la incorporación de una lista a la cola.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlaylistProgress {
    pub total: usize,
    /// Vídeos ya tratados (añadidos u omitidos).
    pub processed: usize,
    pub queued: usize,
    pub skipped: usize,
    /// Terminó (o se canceló): `message` es entonces el resumen final.
    pub finished: bool,
    pub message: String,
}

/// Qué herramientas externas se han encontrado.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolStatus {
    pub yt_dlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub yt_dlp_version: Option<String>,
    pub ffmpeg_version: Option<String>,
}

impl ToolStatus {
    /// Problemas que impiden o limitan el uso, listos para mostrar.
    pub fn problems(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.yt_dlp.is_none() {
            v.push(
                "No se encontró yt-dlp: no se puede analizar ni descargar. Copia yt-dlp.exe en la carpeta «tools» junto a la aplicación."
                    .to_string(),
            );
        }
        if self.ffmpeg.is_none() {
            v.push(
                "No se encontró FFmpeg: no se podrán combinar vídeo y audio ni mostrar miniaturas. Copia ffmpeg.exe y ffprobe.exe en «tools»."
                    .to_string(),
            );
        }
        v
    }

    /// Resumen de varias líneas para la pantalla de ajustes.
    pub fn summary(&self) -> String {
        fn line(name: &str, path: &Option<PathBuf>, version: &Option<String>, note: &str) -> String {
            match path {
                Some(p) => match version {
                    Some(v) => format!("{name}: {v}\n   {}", p.display()),
                    None => format!("{name}: encontrado\n   {}", p.display()),
                },
                None => format!("{name}: no encontrado{note}"),
            }
        }
        [
            line("yt-dlp", &self.yt_dlp, &self.yt_dlp_version, ""),
            line("FFmpeg", &self.ffmpeg, &self.ffmpeg_version, ""),
            line("FFprobe", &self.ffprobe, &None, " (reservado para futuras versiones)"),
        ]
        .join("\n")
    }
}

#[derive(Clone)]
struct RecodePlan {
    encoder: VideoEncoder,
    /// Contenedor del archivo final.
    container: String,
    duration_secs: Option<u64>,
    /// Codificador de GPU que se probó en este equipo (si está activado en Ajustes).
    accel: Option<Accel>,
}

#[derive(Clone)]
struct JobPlan {
    url: String,
    selector: String,
    merge_container: Option<String>,
    remux_container: Option<String>,
    recode: Option<RecodePlan>,
    dest_dir: PathBuf,
    /// Nombre del archivo final sin extensión.
    stem: String,
    /// Ruta completa del archivo final.
    final_path: PathBuf,
    overwrite: bool,
    /// Varias pistas de audio (idiomas) en el selector.
    multi_audio: bool,
    /// La descarga se lanza de nuevo tras una pausa: se continúan los `.part`.
    resume: bool,
}

struct Job {
    plan: JobPlan,
    control: DownloadControl,
    snapshot: JobSnapshot,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    next_id: u64,
}

type Notify = dyn Fn(CoreEvent) + Send + Sync;

struct Shared {
    paths: AppPaths,
    tools: Mutex<ToolPaths>,
    settings: Mutex<Settings>,
    queue: Mutex<Queue>,
    notify: Box<Notify>,
    startup_warning: Option<String>,
    /// Instalación de dependencias en curso (solo una a la vez).
    installing: Mutex<Option<DownloadControl>>,
    /// Actualizaciones de dependencias detectadas al abrir.
    updates: Mutex<Vec<UpdateInfo>>,
    /// Incorporación de una lista en curso (solo una a la vez); poner a `true` la detiene.
    playlist_run: Mutex<Option<Arc<AtomicBool>>>,
}

impl Shared {
    fn emit(&self, event: CoreEvent) {
        (self.notify)(event);
    }
}

/// Punto de entrada para la interfaz. Es barato de clonar (`Arc` interno).
#[derive(Clone)]
pub struct Core {
    shared: Arc<Shared>,
}

impl Core {
    /// `notify` se invoca desde hilos de trabajo; debe ser rápido y no bloquear
    /// (la interfaz solo reenvía el evento a su bucle principal).
    pub fn new(paths: AppPaths, notify: impl Fn(CoreEvent) + Send + Sync + 'static) -> Core {
        let loaded = Settings::load(&paths.settings_file());
        let tools = ToolPaths::locate(&paths.tool_search_dirs());
        // Las miniaturas son caché desechable: se limpian en cada arranque.
        let thumbs = paths.thumbnails_dir();
        let _ = fs::remove_dir_all(&thumbs);
        // Restos de recodificaciones interrumpidas.
        let _ = fs::remove_dir_all(paths.jobs_dir());
        Core {
            shared: Arc::new(Shared {
                paths,
                tools: Mutex::new(tools),
                settings: Mutex::new(loaded.settings),
                queue: Mutex::new(Queue::default()),
                notify: Box::new(notify),
                startup_warning: loaded.warning,
                installing: Mutex::new(None),
                updates: Mutex::new(Vec::new()),
                playlist_run: Mutex::new(None),
            }),
        }
    }

    // ---------------------------------------------------------------- ajustes

    pub fn startup_warning(&self) -> Option<String> {
        self.shared.startup_warning.clone()
    }

    pub fn settings(&self) -> Settings {
        lock(&self.shared.settings).clone()
    }

    /// Modifica los ajustes y los guarda en disco.
    pub fn update_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let snapshot = {
            let mut settings = lock(&self.shared.settings);
            change(&mut settings);
            settings.clone()
        };
        let saved = snapshot
            .save(&self.shared.paths.settings_file())
            .map_err(|e| format!("No se pudieron guardar los ajustes: {e}"));
        // Un cambio en «descargas simultáneas» puede liberar trabajos en cola.
        pump(&self.shared);
        saved
    }

    /// Carpeta de descarga efectiva (la elegida o la de por defecto).
    pub fn effective_download_dir(&self) -> PathBuf {
        lock(&self.shared.settings)
            .download_dir
            .clone()
            .unwrap_or_else(|| self.shared.paths.default_download_dir())
    }

    // ----------------------------------------------------------- herramientas

    /// Vuelve a buscar las herramientas (por si el usuario las copió con la app abierta).
    pub fn refresh_tools(&self) -> ToolStatus {
        let found = ToolPaths::locate(&self.shared.paths.tool_search_dirs());
        *lock(&self.shared.tools) = found.clone();
        ToolStatus {
            yt_dlp: found.yt_dlp,
            ffmpeg: found.ffmpeg,
            ffprobe: found.ffprobe,
            ..ToolStatus::default()
        }
    }

    /// Como [`refresh_tools`](Self::refresh_tools) pero ejecutando las
    /// herramientas para conocer su versión. **Bloquea**: llamar desde un hilo de trabajo.
    pub fn probe_tool_versions(&self) -> ToolStatus {
        let mut status = self.refresh_tools();
        status.yt_dlp_version = status.yt_dlp.as_deref().and_then(|p| probe_version(p, "--version"));
        status.ffmpeg_version = status.ffmpeg.as_deref().and_then(|p| probe_version(p, "-version"));
        status
    }

    // ------------------------------------------------------ aceleración por GPU

    /// Codificador de GPU que se usará para `codec`: detectado, probado y activado en Ajustes.
    fn effective_accel(&self, codec: VideoEncoder) -> Option<Accel> {
        let settings = lock(&self.shared.settings);
        if !settings.hw_enabled {
            return None;
        }
        let id = match codec {
            VideoEncoder::H264 => settings.hw_h264.as_deref(),
            VideoEncoder::H265 => settings.hw_h265.as_deref(),
        };
        id.and_then(Accel::from_id)
    }

    /// ¿Ya se hizo la detección de GPU?
    pub fn hardware_probed(&self) -> bool {
        lock(&self.shared.settings).hw_probed
    }

    /// Texto para mostrar qué se usará al recodificar.
    pub fn hardware_summary(&self) -> String {
        let (enabled, h264, h265, probed) = {
            let s = lock(&self.shared.settings);
            (s.hw_enabled, s.hw_h264.clone(), s.hw_h265.clone(), s.hw_probed)
        };
        let label = |id: &Option<String>| id.as_deref().and_then(Accel::from_id).map(Accel::label);
        match (label(&h264), label(&h265)) {
            (None, None) if probed => {
                "No se detectó ninguna GPU compatible: se recodifica con la CPU (lento).".to_string()
            }
            (None, None) => "Aceleración por GPU sin detectar todavía: se recodifica con la CPU.".to_string(),
            (a, b) => {
                let state = |l: Option<&str>| l.map_or("CPU".to_string(), |l| l.to_string());
                let detail = format!("H.264: {} · H.265: {}", state(a), state(b));
                if enabled {
                    format!("Recodificación acelerada. {detail}")
                } else {
                    format!("GPU detectada pero desactivada en Ajustes: se recodifica con la CPU. ({detail})")
                }
            }
        }
    }

    /// Detecta qué codificadores de GPU funcionan (unos segundos, en un hilo) y lo guarda.
    /// Sin `force`, solo se hace la primera vez. `Ok(false)` = no hacía falta; requiere FFmpeg.
    pub fn probe_hardware<D>(&self, force: bool, on_done: D) -> Result<bool, String>
    where
        D: FnOnce(HwSupport) + Send + 'static,
    {
        if !force && self.hardware_probed() {
            return Ok(false);
        }
        let ffmpeg = self
            .refresh_tools()
            .ffmpeg
            .ok_or_else(|| "Hace falta FFmpeg para detectar la aceleración por GPU.".to_string())?;
        let core = self.clone();
        thread::Builder::new()
            .name("umd-hwprobe".to_string())
            .spawn(move || {
                let hw = umd_engine::detect_hardware(&ffmpeg);
                let _ = core.update_settings(|s| {
                    s.hw_probed = true;
                    s.hw_h264 = hw.h264.map(|a| a.id().to_string());
                    s.hw_h265 = hw.h265.map(|a| a.id().to_string());
                });
                on_done(hw);
            })
            .map_err(|e| format!("No se pudo iniciar la detección de la GPU: {e}"))?;
        Ok(true)
    }

    // ------------------------------------------------ actualizaciones de dependencias

    /// Actualización pendiente de `dep`, si se detectó una.
    pub fn update_for(&self, dep: Dependency) -> Option<UpdateInfo> {
        lock(&self.shared.updates).iter().find(|u| u.dep == dep).cloned()
    }

    /// Busca versiones nuevas de yt-dlp y FFmpeg en un hilo (solo consulta GitHub). `Ok(false)` si
    /// está desactivado en Ajustes. Los fallos de red son silenciosos: devuelven una lista vacía.
    pub fn check_updates<D>(&self, on_done: D) -> Result<bool, String>
    where
        D: FnOnce(Vec<UpdateInfo>) + Send + 'static,
    {
        if !lock(&self.shared.settings).check_updates {
            return Ok(false);
        }
        let core = self.clone();
        thread::Builder::new()
            .name("umd-updates".to_string())
            .spawn(move || {
                let found = core.find_updates();
                *lock(&core.shared.updates) = found.clone();
                on_done(found);
            })
            .map_err(|e| format!("No se pudo iniciar la búsqueda de actualizaciones: {e}"))?;
        Ok(true)
    }

    fn find_updates(&self) -> Vec<UpdateInfo> {
        let Ok(system) = SystemTools::locate() else { return Vec::new() };
        let control = DownloadControl::new();
        let work = self.shared.paths.cache_dir.join("updates");
        let status = self.probe_tool_versions();
        let mut found = Vec::new();
        if let (Some(_), Some(version)) = (&status.yt_dlp, &status.yt_dlp_version) {
            if let Ok(Some(latest)) = umd_engine::check_ytdlp(&system, version, &work, &control) {
                found.push(UpdateInfo { dep: Dependency::YtDlp, installed: Some(version.clone()), latest: Some(latest) });
            }
        }
        if status.ffmpeg.is_some() {
            if let Ok(true) = umd_engine::check_ffmpeg(&system, &self.shared.paths.tools_dir, &work, &control) {
                found.push(UpdateInfo { dep: Dependency::Ffmpeg, installed: status.ffmpeg_version.clone(), latest: None });
            }
        }
        let _ = std::fs::remove_dir_all(&work);
        found
    }

    // ------------------------------------------------- instalador de dependencias

    /// ¿Debe mostrarse el asistente de dependencias? Solo en el primer arranque.
    pub fn needs_setup(&self) -> bool {
        !lock(&self.shared.settings).setup_done
    }

    /// Qué dependencias ya están instaladas (en `tools` o en el `PATH`).
    pub fn installed(&self, dep: Dependency) -> bool {
        let tools = self.refresh_tools();
        match dep {
            Dependency::YtDlp => tools.yt_dlp.is_some(),
            Dependency::Ffmpeg => tools.ffmpeg.is_some() && tools.ffprobe.is_some(),
        }
    }

    /// Descarga e instala una dependencia en la carpeta `tools`, en un hilo de trabajo.
    /// `on_phase` y `on_done` se llaman desde ese hilo. Solo hay una instalación a la vez.
    pub fn install_dependency<P, D>(&self, dep: Dependency, on_phase: P, on_done: D) -> Result<(), String>
    where
        P: Fn(InstallPhase) + Send + 'static,
        D: FnOnce(Result<(), String>) + Send + 'static,
    {
        let control = DownloadControl::new();
        {
            let mut slot = lock(&self.shared.installing);
            if slot.is_some() {
                return Err("Ya hay una instalación en curso. Espera a que termine.".to_string());
            }
            *slot = Some(control.clone());
        }
        let core = self.clone();
        let spawned = thread::Builder::new().name("umd-install".to_string()).spawn(move || {
            let result = SystemTools::locate().and_then(|system| {
                install(
                    dep,
                    &default_package(dep),
                    &system,
                    &core.shared.paths.tools_dir,
                    &core.shared.paths.cache_dir.join("install"),
                    &control,
                    on_phase,
                )
            });
            *lock(&core.shared.installing) = None;
            if result.is_ok() {
                lock(&core.shared.updates).retain(|u| u.dep != dep);
            }
            core.refresh_tools();
            on_done(result.map(|_| ()).map_err(|e| e.to_string()));
        });
        if let Err(e) = spawned {
            *lock(&self.shared.installing) = None;
            return Err(format!("No se pudo iniciar la instalación: {e}"));
        }
        Ok(())
    }

    // --------------------------------------------------------------- análisis

    /// Analiza una URL en un hilo de trabajo.
    ///
    /// `on_info` se llama en cuanto se conocen los datos y formatos;
    /// `on_thumbnail` después, con la miniatura si se pudo obtener. Ambos se
    /// invocan desde el hilo de trabajo.
    pub fn analyze<F, G>(&self, url: String, on_info: F, on_thumbnail: G)
    where
        F: FnOnce(Result<Analyzed, String>) + Send + 'static,
        G: FnOnce(Option<PathBuf>) + Send + 'static,
    {
        let core = self.clone();
        thread::spawn(move || core.analyze_blocking(&url, on_info, on_thumbnail));
    }

    fn analyze_blocking<F, G>(&self, url: &str, on_info: F, on_thumbnail: G)
    where
        F: FnOnce(Result<Analyzed, String>),
        G: FnOnce(Option<PathBuf>),
    {
        let normalized = match normalize_url(url) {
            Ok(n) => n,
            Err(e) => return on_info(Err(e.to_string())),
        };
        self.refresh_tools();
        let tools = lock(&self.shared.tools).clone();
        let cache = self.shared.paths.ytdlp_cache_dir();

        if normalized.kind() == UrlKind::Playlist {
            return match analyze_playlist(&tools, &cache, &normalized) {
                Ok(info) => {
                    on_info(Ok(Analyzed::Playlist(PlaylistAnalysis { info })));
                    on_thumbnail(None);
                }
                Err(e) => on_info(Err(e.to_string())),
            };
        }

        let info = match umd_engine::analyze(&tools, &cache, &normalized) {
            Ok(info) => info,
            Err(e) => return on_info(Err(e.to_string())),
        };
        let initial = Selection {
            mode: match lock(&self.shared.settings).default_mode {
                DefaultMode::AudioOnly => DownloadMode::AudioOnly,
                DefaultMode::VideoAudio => DownloadMode::VideoAudio,
            },
            ..Selection::default()
        };
        let choices = choose(&info, &initial);
        if choices.option.is_none() {
            return on_info(Err(format!(
                "{} no ofrece formatos descargables para este vídeo con la configuración actual.",
                normalized.provider().name()
            )));
        }
        let video_id = info.id.clone();
        on_info(Ok(Analyzed::Video(Box::new(Analysis { info, choices }))));

        let thumbs = self.shared.paths.thumbnails_dir();
        on_thumbnail(fetch_thumbnail(&tools, &cache, &thumbs, &normalized, &video_id));
    }

    // ------------------------------------------------------------------ cola

    /// Recalcula las listas en cascada para una selección. Es una operación
    /// pura y rápida (no ejecuta herramientas externas): se puede llamar desde la interfaz.
    pub fn choices(&self, info: &MediaInfo, selection: &Selection) -> Choices {
        choose(info, selection)
    }

    /// Nombre de archivo sugerido para un vídeo (su título, saneado).
    pub fn suggested_file_stem(&self, info: &MediaInfo) -> String {
        sanitize_file_stem(&info.title)
    }

    /// Comprueba si el nombre elegido ya está ocupado en `dest_dir` (por un archivo o por otra
    /// descarga pendiente) y propone una alternativa libre. No empieza ninguna descarga.
    pub fn check_output(&self, dest_dir: &Path, stem: &str, option: &DownloadOption) -> Result<OutputCheck, String> {
        validate_dest_dir(dest_dir)?;
        let stem = sanitize_file_stem(stem);
        let ext = &option.output_container;
        let pending = self.pending_targets();
        let taken = |s: &str| {
            let path = dest_dir.join(format!("{s}.{ext}"));
            path.exists() || pending.contains(&path_key(&path))
        };
        let path = dest_dir.join(format!("{stem}.{ext}"));
        let exists = taken(&stem);
        let unique_stem = if exists {
            (1..=9999)
                .map(|n| numbered_stem(&stem, n))
                .find(|candidate| !taken(candidate))
                .ok_or_else(|| "No se encontró un nombre libre en esa carpeta.".to_string())?
        } else {
            stem.clone()
        };
        Ok(OutputCheck { stem, path, exists, unique_stem })
    }

    /// Rutas de destino de las descargas aún no terminadas (comparables sin distinguir mayúsculas).
    fn pending_targets(&self) -> Vec<String> {
        lock(&self.shared.queue)
            .jobs
            .iter()
            .filter(|j| !j.snapshot.state.is_finished())
            .map(|j| path_key(&j.plan.final_path))
            .collect()
    }

    /// Añade una descarga a la cola. Valida destino, nombre y herramientas antes de aceptarla.
    /// `file_stem` es el nombre del archivo sin extensión (se sanea de nuevo aquí).
    pub fn enqueue(
        &self,
        info: &MediaInfo,
        option: &DownloadOption,
        dest_dir: &Path,
        file_stem: &str,
        overwrite: bool,
    ) -> Result<JobId, String> {
        let url = normalize_url(&info.source_url).map_err(|e| e.to_string())?;
        if url.kind() != UrlKind::Video {
            return Err("Solo se pueden descargar vídeos sueltos; las listas se añaden con «Descargar lista».".to_string());
        }
        if !is_valid_selector(&option.format_selector) {
            return Err("La opción de descarga seleccionada no es válida.".to_string());
        }
        let recode = match option.recode_video.as_deref() {
            None => None,
            Some(label) => {
                let encoder = VideoEncoder::from_label(label)
                    .ok_or_else(|| format!("No se sabe recodificar el vídeo a {label}."))?;
                Some(RecodePlan {
                    encoder,
                    container: option.output_container.clone(),
                    duration_secs: info.duration_secs,
                    accel: self.effective_accel(encoder),
                })
            }
        };
        validate_dest_dir(dest_dir)?;

        let tools = self.refresh_tools();
        if tools.yt_dlp.is_none() {
            return Err(EngineError::ToolMissing("yt-dlp").to_string());
        }
        if option.needs_ffmpeg() && tools.ffmpeg.is_none() {
            return Err(
                "Esta opción necesita FFmpeg (combinar vídeo y audio, cambiar de contenedor o recodificar) y no se ha encontrado. Copia ffmpeg.exe y ffprobe.exe en la carpeta «tools», o elige una combinación que no lo necesite."
                    .to_string(),
            );
        }

        let stem = sanitize_file_stem(file_stem);
        let final_path = dest_dir.join(format!("{stem}.{}", option.output_container));
        if lock(&self.shared.queue)
            .jobs
            .iter()
            .any(|j| !j.snapshot.state.is_finished() && path_key(&j.plan.final_path) == path_key(&final_path))
        {
            return Err("Ya hay una descarga en cola o en curso con ese nombre. Cambia el nombre del archivo.".to_string());
        }
        if !overwrite && final_path.exists() {
            return Err("Ya existe un archivo con ese nombre en la carpeta de destino.".to_string());
        }

        let plan = JobPlan {
            url: url.as_str().to_string(),
            selector: option.format_selector.clone(),
            // Con recodificación, las pistas se combinan en un MKV temporal (admite cualquier códec).
            merge_container: option
                .needs_merge
                .then(|| if recode.is_some() { "mkv".to_string() } else { option.output_container.clone() }),
            remux_container: option.needs_remux.then(|| option.output_container.clone()),
            recode,
            dest_dir: dest_dir.to_path_buf(),
            stem: stem.clone(),
            final_path,
            overwrite,
            multi_audio: option.multi_audio,
            resume: false,
        };
        // Una pista de vídeo + una de audio por idioma.
        let stream_count = if option.needs_merge { option.format_selector.split('+').count() as u32 } else { 1 };

        let (id, snapshot) = {
            let mut queue = lock(&self.shared.queue);
            queue.next_id += 1;
            let id = JobId(queue.next_id);
            let snapshot = JobSnapshot {
                id,
                title: stem,
                state: JobState::Queued,
                fraction: 0.0,
                stream_index: 0,
                stream_count,
                recoding: false,
                recode_accel: None,
                downloaded: None,
                total: None,
                speed: None,
                eta_secs: None,
                output_path: None,
                error: None,
            };
            queue.jobs.push(Job { plan, control: DownloadControl::new(), snapshot: snapshot.clone() });
            (id, snapshot)
        };
        self.shared.emit(CoreEvent::JobChanged(snapshot));
        pump(&self.shared);
        Ok(id)
    }

    /// Añade a la cola los vídeos marcados de una lista, en una subcarpeta con el nombre de la lista.
    ///
    /// Los que tienen configuración propia (`custom`) se añaden tal cual, con lo que eligió el usuario
    /// (incluida la recodificación). Los demás se analizan justo antes de añadirlos (así las primeras
    /// descargas empiezan enseguida) y reciben la configuración general `sel` (de
    /// [`umd_compat::playlist_choices`]): contenedor, resolución máxima y el idioma por defecto, sin
    /// recodificar; lo que no se pueda guardar así se omite y se cuenta en el resumen.
    /// Nunca se sobrescribe nada (los nombres repetidos llevan « (1)»).
    /// `on_progress` se llama desde el hilo de trabajo; la última llamada tiene `finished`.
    pub fn enqueue_playlist(
        &self,
        playlist: &PlaylistInfo,
        picks: Vec<PlaylistPick>,
        sel: &Selection,
        numbered: bool,
        dest_dir: &Path,
        on_progress: impl Fn(PlaylistProgress) + Send + 'static,
    ) -> Result<(), String> {
        let tools = self.refresh_tools();
        if tools.yt_dlp.is_none() {
            return Err(EngineError::ToolMissing("yt-dlp").to_string());
        }
        if picks.is_empty() {
            return Err("Marca al menos un vídeo de la lista.".to_string());
        }
        let needs_ffmpeg = picks.iter().any(|p| match &p.custom {
            Some((_, option)) => option.needs_ffmpeg(),
            None => sel.mode != DownloadMode::AudioOnly,
        });
        if needs_ffmpeg && tools.ffmpeg.is_none() {
            return Err(
                "Para descargar vídeos de una lista hace falta FFmpeg (une las pistas de vídeo y audio, cambia de contenedor o recodifica). Instálalo desde «Instalar dependencias…» o elige «Solo audio»."
                    .to_string(),
            );
        }
        let folder = dest_dir.join(sanitize_file_stem(&playlist.title));
        validate_dest_dir(&folder)?;
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut run = lock(&self.shared.playlist_run);
            if run.is_some() {
                return Err("Ya se está añadiendo otra lista a la cola. Espera a que termine o detenla.".to_string());
            }
            *run = Some(Arc::clone(&cancel));
        }
        let core = self.clone();
        let (playlist, sel) = (playlist.clone(), sel.clone());
        let spawned = thread::Builder::new().name("umd-playlist".to_string()).spawn(move || {
            let summary = core.run_playlist(&playlist, &picks, &sel, numbered, &folder, &cancel, &on_progress);
            *lock(&core.shared.playlist_run) = None;
            on_progress(summary);
        });
        if let Err(e) = spawned {
            *lock(&self.shared.playlist_run) = None;
            return Err(format!("No se pudo iniciar el hilo de la lista: {e}"));
        }
        Ok(())
    }

    /// Detiene la incorporación de una lista en curso. Lo ya añadido a la cola sigue su curso
    /// (se cancela desde la lista de descargas).
    pub fn cancel_playlist(&self) {
        if let Some(flag) = lock(&self.shared.playlist_run).as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_playlist(
        &self,
        playlist: &PlaylistInfo,
        picks: &[PlaylistPick],
        sel: &Selection,
        numbered: bool,
        folder: &Path,
        cancel: &AtomicBool,
        on_progress: &dyn Fn(PlaylistProgress),
    ) -> PlaylistProgress {
        let tools = lock(&self.shared.tools).clone();
        let cache = self.shared.paths.ytdlp_cache_dir();
        let total = picks.len();
        let width = playlist.entries.len().to_string().len().max(2);
        let mut p = PlaylistProgress { total, ..PlaylistProgress::default() };
        let mut notes: Vec<String> = Vec::new();
        let mut note = |text: String| {
            if notes.len() < 5 {
                notes.push(text);
            }
        };
        let mut cancelled = false;
        for pick in picks {
            let entry = &pick.entry;
            if cancel.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            p.message = format!("Añadiendo «{}»…", entry.title);
            on_progress(p.clone());
            let result = (|| -> Result<(), String> {
                let (info, option) = match &pick.custom {
                    Some((info, option)) => (info.clone(), option.clone()),
                    None => {
                        let url = NormalizedUrl::youtube_video(&entry.id).ok_or("identificador no válido")?;
                        let info = umd_engine::analyze(&tools, &cache, &url).map_err(|e| e.to_string())?;
                        let option = playlist_item_option(&info, sel)?;
                        (info, option)
                    }
                };
                let title = sanitize_file_stem(&info.title);
                let stem = if numbered {
                    sanitize_file_stem(&format!("{:0width$} - {title}", pick.index + 1))
                } else {
                    title
                };
                let check = self.check_output(folder, &stem, &option)?;
                self.enqueue(&info, &option, folder, &check.unique_stem, false)?;
                Ok(())
            })();
            match result {
                Ok(()) => p.queued += 1,
                Err(reason) => {
                    p.skipped += 1;
                    note(format!("«{}»: {}", entry.title, reason));
                }
            }
            p.processed += 1;
        }
        let mut parts = vec![format!("{} de {} vídeos añadidos a la cola", p.queued, total)];
        if cancelled {
            parts.insert(0, "Detenido.".to_string());
        }
        if p.skipped > 0 {
            parts.push(format!("{} omitidos", p.skipped));
        }
        if playlist.unavailable > 0 {
            parts.push(format!("{} no disponibles (privados o eliminados)", playlist.unavailable));
        }
        if playlist.truncated {
            parts.push(format!("la lista tiene más vídeos: solo se leen los primeros {}", umd_engine::MAX_PLAYLIST_ITEMS));
        }
        let mut message = parts.join(" · ");
        if !notes.is_empty() {
            message.push_str("\nOmitidos: ");
            message.push_str(&notes.join(" | "));
        }
        p.finished = true;
        p.message = message;
        p
    }

    /// Muestra en el explorador el archivo de una descarga **completada**, con el archivo
    /// seleccionado. Solo acepta identificadores de la cola, nunca rutas arbitrarias.
    pub fn reveal(&self, id: JobId) -> Result<(), String> {
        let path = lock(&self.shared.queue)
            .jobs
            .iter()
            .find(|j| j.snapshot.id == id && j.snapshot.state == JobState::Completed)
            .and_then(|j| j.snapshot.output_path.clone())
            .ok_or_else(|| "Esa descarga no tiene un archivo que mostrar.".to_string())?;
        if !path.is_file() {
            return Err("El archivo ya no existe en esa ubicación: puede que se haya movido o borrado.".to_string());
        }
        reveal_file(&path).map_err(|e| e.to_string())
    }

    pub fn jobs(&self) -> Vec<JobSnapshot> {
        lock(&self.shared.queue).jobs.iter().map(|j| j.snapshot.clone()).collect()
    }

    /// Pausa una descarga que está descargando (o en cola). Se termina el proceso de yt-dlp,
    /// que conserva lo ya descargado; [`resume`](Self::resume) continúa desde ahí.
    /// No se puede pausar mientras se combina o recodifica: eso no es reanudable.
    pub fn pause(&self, id: JobId) -> Result<(), String> {
        let changed = {
            let mut queue = lock(&self.shared.queue);
            let Some(job) = queue.jobs.iter_mut().find(|j| j.snapshot.id == id) else {
                return Err("Esa descarga ya no existe.".to_string());
            };
            match job.snapshot.state {
                JobState::Queued => {
                    job.snapshot.state = JobState::Paused;
                    Some(job.snapshot.clone())
                }
                JobState::Starting | JobState::Downloading => {
                    // El hilo de trabajo verá la pausa y publicará el estado «en pausa».
                    job.control.pause();
                    None
                }
                JobState::Processing => {
                    return Err("No se puede pausar mientras se combinan las pistas o se recodifica.".to_string());
                }
                _ => return Err("Esta descarga no se puede pausar.".to_string()),
            }
        };
        if let Some(snapshot) = changed {
            self.shared.emit(CoreEvent::JobChanged(snapshot));
        }
        Ok(())
    }

    /// Reanuda una descarga en pausa: vuelve a la cola y continúa donde se quedó.
    pub fn resume(&self, id: JobId) -> Result<(), String> {
        let snapshot = {
            let mut queue = lock(&self.shared.queue);
            let Some(job) = queue.jobs.iter_mut().find(|j| j.snapshot.id == id) else {
                return Err("Esa descarga ya no existe.".to_string());
            };
            if job.snapshot.state != JobState::Paused {
                return Err("Esa descarga no está en pausa.".to_string());
            }
            job.control.clear_pause();
            job.plan.resume = job.snapshot.fraction > 0.0;
            job.snapshot.state = JobState::Queued;
            job.snapshot.clone()
        };
        self.shared.emit(CoreEvent::JobChanged(snapshot));
        pump(&self.shared);
        Ok(())
    }

    /// Cancela una descarga: en cola o en pausa, se descarta; en marcha, se termina el proceso.
    pub fn cancel(&self, id: JobId) {
        let mut changed = None;
        {
            let mut queue = lock(&self.shared.queue);
            if let Some(job) = queue.jobs.iter_mut().find(|j| j.snapshot.id == id) {
                if matches!(job.snapshot.state, JobState::Queued | JobState::Paused) {
                    // Sin hilo en marcha: se limpia aquí lo temporal de una recodificación pausada.
                    let _ = fs::remove_dir_all(self.shared.paths.jobs_dir().join(format!("job-{}", id.0)));
                    job.snapshot.state = JobState::Cancelled;
                    job.snapshot.speed = None;
                    job.snapshot.eta_secs = None;
                    job.control.cancel();
                    changed = Some(job.snapshot.clone());
                } else if job.snapshot.state.is_active() {
                    // El hilo de trabajo verá la cancelación y publicará el estado final.
                    job.control.cancel();
                }
            }
        }
        if let Some(snapshot) = changed {
            self.shared.emit(CoreEvent::JobChanged(snapshot));
        }
    }

    /// Quita de la lista una descarga terminada (no borra el archivo).
    pub fn remove(&self, id: JobId) {
        let removed = {
            let mut queue = lock(&self.shared.queue);
            let before = queue.jobs.len();
            queue.jobs.retain(|j| !(j.snapshot.id == id && j.snapshot.state.is_finished()));
            queue.jobs.len() != before
        };
        if removed {
            self.shared.emit(CoreEvent::JobRemoved(id));
        }
    }

    /// Quita todas las descargas terminadas de la lista.
    pub fn clear_finished(&self) {
        let removed: Vec<JobId> = {
            let mut queue = lock(&self.shared.queue);
            let ids = queue
                .jobs
                .iter()
                .filter(|j| j.snapshot.state.is_finished())
                .map(|j| j.snapshot.id)
                .collect();
            queue.jobs.retain(|j| !j.snapshot.state.is_finished());
            ids
        };
        for id in removed {
            self.shared.emit(CoreEvent::JobRemoved(id));
        }
    }

    /// Termina todos los procesos en curso. Llamar al cerrar la aplicación.
    pub fn shutdown(&self) {
        let controls: Vec<DownloadControl> = {
            let queue = lock(&self.shared.queue);
            queue
                .jobs
                .iter()
                .filter(|j| !j.snapshot.state.is_finished())
                .map(|j| j.control.clone())
                .collect()
        };
        for control in controls {
            control.cancel();
        }
        if let Some(control) = lock(&self.shared.installing).clone() {
            control.cancel();
        }
        self.cancel_playlist();
    }
}

/// Clave para comparar rutas: Windows no distingue mayúsculas en nombres de archivo.
fn path_key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn validate_dest_dir(dir: &Path) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Err("Elige una carpeta de destino.".to_string());
    }
    if dir.to_string_lossy().contains('\0') {
        return Err("La carpeta de destino contiene caracteres no válidos.".to_string());
    }
    if !dir.is_absolute() {
        return Err("La carpeta de destino debe ser una ruta completa.".to_string());
    }
    fs::create_dir_all(dir).map_err(|e| format!("No se pudo crear la carpeta de destino: {e}"))?;
    if !dir.is_dir() {
        return Err("La ruta de destino no es una carpeta.".to_string());
    }
    let probe = dir.join(format!(".umd-write-test-{}", std::process::id()));
    fs::File::create(&probe)
        .map_err(|e| format!("No hay permiso de escritura en la carpeta de destino: {e}"))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

/// Aplica un cambio a una descarga y avisa a la interfaz (con los cerrojos ya liberados).
fn update_job(shared: &Shared, id: JobId, change: impl FnOnce(&mut JobSnapshot)) {
    let snapshot = {
        let mut queue = lock(&shared.queue);
        let Some(job) = queue.jobs.iter_mut().find(|j| j.snapshot.id == id) else {
            return;
        };
        change(&mut job.snapshot);
        job.snapshot.clone()
    };
    shared.emit(CoreEvent::JobChanged(snapshot));
}

/// Arranca descargas en cola mientras haya hueco según «descargas simultáneas».
fn pump(shared: &Arc<Shared>) {
    let max = usize::from(lock(&shared.settings).max_concurrent.max(1));
    let mut started: Vec<(JobSnapshot, JobPlan, DownloadControl)> = Vec::new();
    {
        let mut queue = lock(&shared.queue);
        let mut running = queue.jobs.iter().filter(|j| j.snapshot.state.is_active()).count();
        for job in queue.jobs.iter_mut() {
            if running >= max {
                break;
            }
            if job.snapshot.state == JobState::Queued {
                job.snapshot.state = JobState::Starting;
                running += 1;
                started.push((job.snapshot.clone(), job.plan.clone(), job.control.clone()));
            }
        }
    }
    for (snapshot, plan, control) in started {
        let id = snapshot.id;
        let stream_count = snapshot.stream_count;
        shared.emit(CoreEvent::JobChanged(snapshot));
        let worker_shared = Arc::clone(shared);
        let spawned = thread::Builder::new()
            .name(format!("umd-download-{}", id.0))
            .spawn(move || run_job(worker_shared, id, plan, stream_count, control));
        if let Err(e) = spawned {
            update_job(shared, id, |s| {
                s.state = JobState::Failed;
                s.error = Some(format!("No se pudo crear el hilo de descarga: {e}"));
            });
        }
    }
}

fn run_job(shared: Arc<Shared>, id: JobId, plan: JobPlan, stream_count: u32, control: DownloadControl) {
    match execute(&shared, id, &plan, stream_count, &control) {
        Ok(outcome) => update_job(&shared, id, |s| {
            s.state = JobState::Completed;
            s.recoding = false;
            s.fraction = 1.0;
            s.speed = None;
            s.eta_secs = None;
            s.output_path = outcome.output_path;
        }),
        Err(EngineError::Paused) => update_job(&shared, id, |s| {
            s.state = JobState::Paused;
            s.speed = None;
            s.eta_secs = None;
        }),
        Err(EngineError::Cancelled) => update_job(&shared, id, |s| {
            s.state = JobState::Cancelled;
            s.recoding = false;
            s.speed = None;
            s.eta_secs = None;
        }),
        Err(e) => update_job(&shared, id, |s| {
            s.state = JobState::Failed;
            s.recoding = false;
            s.speed = None;
            s.eta_secs = None;
            s.error = Some(e.to_string());
        }),
    }
    pump(&shared);
}

/// Parte de la barra de progreso que ocupa la descarga cuando después se recodifica.
const DOWNLOAD_SHARE: f32 = 0.35;

/// Carpeta temporal de un trabajo; se borra al soltarla (también si falla o se cancela).
/// Si el trabajo se pausa, se conserva (`keep`) para poder reanudar con lo ya descargado.
struct JobDir {
    path: PathBuf,
    keep: bool,
}

impl JobDir {
    /// Con `resume` se reutiliza la carpeta de la pausa; si no, se empieza limpia.
    fn create(base: &Path, id: JobId, resume: bool) -> Result<Self, EngineError> {
        let dir = base.join(format!("job-{}", id.0));
        if !resume {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir)
            .map_err(|e| EngineError::Failed(format!("No se pudo crear la carpeta temporal de la descarga: {e}")))?;
        Ok(Self { path: dir, keep: false })
    }
}

impl Drop for JobDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Una ejecución de yt-dlp dentro de un trabajo.
struct DownloadStage<'a> {
    url: &'a str,
    selector: &'a str,
    merge_container: Option<&'a str>,
    remux_container: Option<&'a str>,
    dest_dir: &'a Path,
    stem: &'a str,
    overwrite: bool,
    multi_audio: bool,
    resume: bool,
    /// Tramo de la barra de progreso global que ocupa esta etapa: `offset .. offset + weight`.
    offset: f32,
    weight: f32,
}

fn execute(
    shared: &Arc<Shared>,
    id: JobId,
    plan: &JobPlan,
    stream_count: u32,
    control: &DownloadControl,
) -> Result<DownloadOutcome, EngineError> {
    match &plan.recode {
        None => run_download_stage(
            shared,
            id,
            &DownloadStage {
                url: &plan.url,
                selector: &plan.selector,
                merge_container: plan.merge_container.as_deref(),
                remux_container: plan.remux_container.as_deref(),
                dest_dir: &plan.dest_dir,
                stem: &plan.stem,
                overwrite: plan.overwrite,
                multi_audio: plan.multi_audio,
                resume: plan.resume,
                offset: 0.0,
                weight: 1.0,
            },
            stream_count,
            control,
        ),
        Some(recode) => execute_recode(shared, id, plan, recode, stream_count, control),
    }
}

/// Descarga a una carpeta temporal y recodifica el vídeo con FFmpeg hacia el destino final.
/// El archivo final solo aparece al terminar (se escribe con un nombre parcial y se renombra).
fn execute_recode(
    shared: &Arc<Shared>,
    id: JobId,
    plan: &JobPlan,
    recode: &RecodePlan,
    stream_count: u32,
    control: &DownloadControl,
) -> Result<DownloadOutcome, EngineError> {
    let ffmpeg = lock(&shared.tools).ffmpeg.clone().ok_or(EngineError::ToolMissing("ffmpeg"))?;
    let mut work = JobDir::create(&shared.paths.jobs_dir(), id, plan.resume)?;

    // Etapa 1: descargar (y combinar en MKV si son dos pistas) en la carpeta temporal.
    let downloaded = run_download_stage(
        shared,
        id,
        &DownloadStage {
            url: &plan.url,
            selector: &plan.selector,
            merge_container: plan.merge_container.as_deref(),
            remux_container: None,
            dest_dir: &work.path,
            stem: "source",
            overwrite: true,
            multi_audio: plan.multi_audio,
            resume: plan.resume,
            offset: 0.0,
            weight: DOWNLOAD_SHARE,
        },
        stream_count,
        control,
    );
    let downloaded = match downloaded {
        Ok(d) => d,
        Err(EngineError::Paused) => {
            work.keep = true;
            return Err(EngineError::Paused);
        }
        Err(e) => return Err(e),
    };
    let input = find_source(&work.path, downloaded.output_path.as_deref()).ok_or_else(|| {
        EngineError::Failed("yt-dlp no dejó el archivo descargado para recodificar.".to_string())
    })?;

    // Etapa 2: recodificar.
    update_job(shared, id, |s| {
        s.state = JobState::Processing;
        s.recoding = true;
        s.recode_accel = recode.accel.map(|a| a.label().to_string());
        s.fraction = s.fraction.max(DOWNLOAD_SHARE);
        s.downloaded = None;
        s.total = None;
        s.speed = None;
        s.eta_secs = None;
    });
    let partial = plan.dest_dir.join(format!("{}.umd-partial.{}", plan.stem, recode.container));
    let _ = fs::remove_file(&partial);
    let spec = TranscodeSpec {
        input: &input,
        output: &partial,
        encoder: recode.encoder,
        container: &recode.container,
        overwrite: true,
        accel: recode.accel,
    };
    let mut last_emit: Option<Instant> = None;
    let result = run_transcode(&ffmpeg, &spec, recode.duration_secs, control, |p| {
        if last_emit.is_some_and(|t| t.elapsed() < PROGRESS_INTERVAL) {
            return;
        }
        last_emit = Some(Instant::now());
        update_job(shared, id, |s| {
            if let Some(f) = p.fraction {
                let overall = DOWNLOAD_SHARE + (1.0 - DOWNLOAD_SHARE) * f.min(0.99);
                s.fraction = overall.max(s.fraction);
            }
            s.eta_secs = p.eta_secs;
        });
    });
    if let Err(e) = result {
        let _ = fs::remove_file(&partial);
        return Err(e);
    }

    // Publicar el resultado: nunca se deja un archivo a medias con el nombre final.
    if !plan.overwrite && plan.final_path.exists() {
        let _ = fs::remove_file(&partial);
        return Err(EngineError::Failed("Ya existe un archivo con ese nombre; no se ha sobrescrito.".to_string()));
    }
    if let Err(e) = fs::rename(&partial, &plan.final_path) {
        let _ = fs::remove_file(&partial);
        return Err(EngineError::Failed(format!("No se pudo guardar el archivo final: {e}")));
    }
    Ok(DownloadOutcome { output_path: Some(plan.final_path.clone()) })
}

/// Archivo descargado en la carpeta temporal: el que indicó yt-dlp si está dentro de ella,
/// y si no, el primer `source.*` que no sea parcial.
fn find_source(work: &Path, reported: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = reported.filter(|p| p.starts_with(work) && p.is_file()) {
        return Some(p.to_path_buf());
    }
    fs::read_dir(work).ok()?.flatten().map(|e| e.path()).find(|p| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        p.is_file() && name.starts_with("source.") && !name.ends_with(".part") && !name.ends_with(".ytdl")
    })
}

fn run_download_stage(
    shared: &Arc<Shared>,
    id: JobId,
    stage: &DownloadStage<'_>,
    stream_count: u32,
    control: &DownloadControl,
) -> Result<DownloadOutcome, EngineError> {
    let tools = lock(&shared.tools).clone();
    let program = tools.require_yt_dlp()?.to_path_buf();
    let cache = shared.paths.ytdlp_cache_dir();
    let spec = DownloadSpec {
        url: stage.url,
        format_selector: stage.selector,
        merge_container: stage.merge_container,
        remux_container: stage.remux_container,
        dest_dir: stage.dest_dir,
        file_stem: stage.stem,
        overwrite: stage.overwrite,
        multi_audio: stage.multi_audio,
        resume: stage.resume,
        ffmpeg_dir: tools.ffmpeg_dir(),
        cache_dir: &cache,
    };
    let args = download_args(&spec)?;
    // Progreso global de la etapa → barra del trabajo.
    let global = |stage_fraction: f32| stage.offset + stage.weight * stage_fraction;

    let mut stream_index = 0u32;
    let mut last_emit: Option<Instant> = None;
    run_download(&program, &args, control, |event| match event {
        DownloadEvent::Started => {}
        DownloadEvent::StreamStarted(index) => {
            stream_index = index.min(stream_count.saturating_sub(1));
            update_job(shared, id, |s| {
                s.state = JobState::Downloading;
                s.stream_index = stream_index;
                s.fraction = s.fraction.max(global(stream_index as f32 / stream_count as f32));
                s.downloaded = None;
                s.total = None;
            });
        }
        DownloadEvent::Progress(p) => {
            let due = last_emit.map_or(true, |t| t.elapsed() >= PROGRESS_INTERVAL);
            if !due {
                return;
            }
            last_emit = Some(Instant::now());
            let current = p.fraction().unwrap_or(0.0);
            update_job(shared, id, |s| {
                s.state = JobState::Downloading;
                let overall = (stream_index as f32 + current) / stream_count as f32;
                // El progreso global nunca retrocede aunque yt-dlp reinicie la cuenta.
                s.fraction = global(overall.clamp(0.0, 0.99)).max(s.fraction);
                s.downloaded = p.downloaded;
                s.total = p.total;
                s.speed = p.speed;
                s.eta_secs = p.eta_secs;
            });
        }
        DownloadEvent::Processing => update_job(shared, id, |s| {
            s.state = JobState::Processing;
            s.fraction = s.fraction.max(global(0.99));
            s.speed = None;
            s.eta_secs = None;
        }),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use umd_compat::OptionKind;

    struct Fixture {
        root: PathBuf,
        core: Core,
        events: Arc<Mutex<Vec<CoreEvent>>>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.core.shutdown();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// Core con un «yt-dlp» falso (script de shell) en la carpeta `tools`.
    fn fixture(name: &str, script_body: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("umd-core-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = AppPaths::from_root(root.clone()).unwrap();
        fs::create_dir_all(&paths.tools_dir).unwrap();
        let tool = paths.tools_dir.join("yt-dlp");
        fs::write(&tool, format!("#!/bin/sh\n{script_body}\n")).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let core = Core::new(paths, move |e| sink.lock().unwrap().push(e));
        Fixture { root, core, events }
    }

    fn info() -> MediaInfo {
        MediaInfo {
            provider: "youtube".into(),
            id: "dQw4w9WgXcQ".into(),
            source_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            title: "Prueba \u{202E}rara".into(),
            uploader: None,
            duration_secs: Some(10),
            thumbnail_url: None,
            formats: vec![],
        }
    }

    fn option() -> DownloadOption {
        DownloadOption {
            kind: OptionKind::VideoWithAudio,
            label: "360p".into(),
            detail: String::new(),
            warning: None,
            video_format_id: Some("18".into()),
            audio_format_id: None,
            format_selector: "18".into(),
            output_container: "mp4".into(),
            needs_merge: false,
            needs_remux: false,
            recode_video: None,
            multi_audio: false,
            height: Some(360),
            estimated_size: None,
        }
    }

    fn wait_for(core: &Core, id: JobId, pred: impl Fn(&JobSnapshot) -> bool) -> JobSnapshot {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(s) = core.jobs().into_iter().find(|j| j.id == id) {
                if pred(&s) {
                    return s;
                }
            }
            assert!(Instant::now() < deadline, "tiempo de espera agotado esperando al trabajo");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn dest(f: &Fixture) -> PathBuf {
        f.root.join("destino")
    }

    #[test]
    fn download_runs_to_completion_with_progress() {
        let f = fixture(
            "ok",
            "echo '[download] Destination: /x/v.mp4'\necho 'UMDP|downloading|50|100|NA|1048576|5'\nsleep 0.3\necho 'UMDP|downloading|100|100|NA|1048576|0'",
        );
        let id = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba \u{202E}rara", false).unwrap();
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Completed);
        assert_eq!(done.fraction, 1.0);
        assert_eq!(done.output_path, Some(PathBuf::from("/x/v.mp4")));
        assert_eq!(done.title, "Prueba rara"); // el nombre se sanea
        let events = f.events.lock().unwrap();
        let saw_progress = events.iter().any(|e| {
            matches!(e, CoreEvent::JobChanged(s) if s.state == JobState::Downloading && s.fraction > 0.0 && s.speed.is_some())
        });
        assert!(saw_progress, "no se vio progreso intermedio");
    }

    #[test]
    fn failing_tool_marks_job_failed_with_friendly_message() {
        let f = fixture("fail", "echo 'ERROR: [youtube] x: Private video' >&2\nexit 1");
        let id = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", false).unwrap();
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().contains("privado"));
    }

    #[test]
    fn cancel_stops_running_job_and_removes_process() {
        let f = fixture("cancel", "echo '[download] Destination: /x/v.mp4'\nsleep 30");
        let id = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", false).unwrap();
        wait_for(&f.core, id, |s| s.state == JobState::Downloading);
        f.core.cancel(id);
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Cancelled);
    }

    #[test]
    fn pause_stops_the_process_and_resume_continues_the_same_job() {
        let f = fixture(
            "pause",
            r#"echo "$@" >> "$0.args"
M="$0.ran"
echo '[download] Destination: /x/v.mp4'
if [ -f "$M" ]; then echo 'UMDP|downloading|100|100|NA|1|0'; exit 0; fi
touch "$M"
echo 'UMDP|downloading|40|100|NA|1|5'
sleep 30"#,
        );
        let id = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", true).unwrap();
        let running = wait_for(&f.core, id, |s| s.state == JobState::Downloading && s.fraction > 0.0);
        f.core.pause(id).unwrap();
        let paused = wait_for(&f.core, id, |s| s.state == JobState::Paused);
        assert!(paused.fraction >= running.fraction && paused.speed.is_none());
        assert!(!paused.state.is_finished() && !paused.state.is_active());
        // Pausada: el nombre sigue reservado y no se puede pausar otra vez.
        assert!(f.core.check_output(&dest(&f), "Prueba", &option()).unwrap().exists);
        assert!(f.core.pause(id).is_err());

        f.core.resume(id).unwrap();
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Completed);
        assert!(done.fraction >= paused.fraction);
        let log = fs::read_to_string(f.core.shared.paths.tools_dir.join("yt-dlp.args")).unwrap();
        let runs: Vec<&str> = log.lines().collect();
        assert_eq!(runs.len(), 2);
        assert!(runs[0].contains("--force-overwrites") && !runs[0].contains("--continue"));
        assert!(runs[1].contains("--force-overwrites") && runs[1].contains("--continue"), "{}", runs[1]);
        assert!(f.core.resume(id).is_err(), "solo se reanuda lo que está en pausa");
    }

    #[test]
    fn a_paused_job_can_be_cancelled_and_a_queued_one_can_be_paused() {
        let f = fixture("pause-cancel", "echo '[download] Destination: /x/v.mp4'\nsleep 30");
        f.core.update_settings(|s| s.max_concurrent = 1).unwrap();
        let first = f.core.enqueue(&info(), &option(), &dest(&f), "Uno", false).unwrap();
        let second = f.core.enqueue(&info(), &option(), &dest(&f), "Dos", false).unwrap();
        wait_for(&f.core, first, |s| s.state == JobState::Downloading);
        // La segunda sigue en cola: pausarla no lanza nada.
        f.core.pause(second).unwrap();
        assert_eq!(wait_for(&f.core, second, |s| s.state == JobState::Paused).state, JobState::Paused);
        f.core.pause(first).unwrap();
        wait_for(&f.core, first, |s| s.state == JobState::Paused);
        f.core.cancel(first);
        f.core.cancel(second);
        assert_eq!(wait_for(&f.core, first, |s| s.state.is_finished()).state, JobState::Cancelled);
        assert_eq!(wait_for(&f.core, second, |s| s.state.is_finished()).state, JobState::Cancelled);
    }

    #[test]
    fn multi_audio_selector_reaches_yt_dlp_with_the_multistreams_flag() {
        let f = fixture("multi", "echo \"$@\" > \"$0.args\"\necho '[download] Destination: /x/v.mkv'");
        let mut o = option();
        o.format_selector = "137+140-0+140-1".into();
        o.needs_merge = true;
        o.multi_audio = true;
        o.output_container = "mkv".into();
        // Sin FFmpeg propio solo se puede comprobar cuando el sistema no lo tiene.
        if f.core.refresh_tools().ffmpeg.is_some() {
            let id = f.core.enqueue(&info(), &o, &dest(&f), "Multi", false).unwrap();
            wait_for(&f.core, id, |s| s.state.is_finished());
            let args = fs::read_to_string(f.core.shared.paths.tools_dir.join("yt-dlp.args")).unwrap();
            assert!(args.contains("--audio-multistreams") && args.contains("137+140-0+140-1"), "{args}");
        }
    }

    #[test]
    fn hardware_probe_runs_once_saves_the_result_and_respects_the_switch() {
        let f = fixture("hw", "exit 0");
        let ffmpeg = f.core.shared.paths.tools_dir.join("ffmpeg");
        fs::write(
            &ffmpeg,
            "#!/bin/sh\ncase \"$*\" in *-encoders*) printf ' V....D h264_nvenc NVENC\\n V....D hevc_nvenc NVENC\\n'; exit 0;; esac\ncase \"$*\" in *h264_nvenc*) exit 0;; esac\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&ffmpeg, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(!f.core.hardware_probed());
        assert!(f.core.hardware_summary().contains("sin detectar"));
        let (tx, rx) = std::sync::mpsc::channel();
        assert_eq!(f.core.probe_hardware(false, move |hw| tx.send(hw).unwrap()), Ok(true));
        let hw = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!((hw.h264, hw.h265), (Some(Accel::Nvenc), None));
        assert!(f.core.hardware_probed());
        let settings = f.core.settings();
        assert_eq!((settings.hw_h264.as_deref(), settings.hw_h265.as_deref()), (Some("nvenc"), None));
        // La detección es de la primera vez: sin «forzar» no se repite.
        assert_eq!(f.core.probe_hardware(false, |_| {}), Ok(false));
        assert!(f.core.hardware_summary().contains("NVIDIA"));
        assert_eq!(f.core.effective_accel(VideoEncoder::H264), Some(Accel::Nvenc));
        assert_eq!(f.core.effective_accel(VideoEncoder::H265), None);
        // Desactivarla en Ajustes la deja de usar.
        f.core.update_settings(|s| s.hw_enabled = false).unwrap();
        assert_eq!(f.core.effective_accel(VideoEncoder::H264), None);
        assert!(f.core.hardware_summary().contains("desactivada"));
        // Un valor extraño en los ajustes nunca llega a FFmpeg.
        f.core.update_settings(|s| {
            s.hw_enabled = true;
            s.hw_h264 = Some("libx264 -f evil".into());
        })
        .unwrap();
        assert_eq!(f.core.effective_accel(VideoEncoder::H264), None);
    }

    #[test]
    fn updates_are_not_checked_when_switched_off() {
        let f = fixture("noupd", "exit 0");
        f.core.update_settings(|s| s.check_updates = false).unwrap();
        assert_eq!(f.core.check_updates(|_| panic!("no debe consultar")), Ok(false));
        assert!(f.core.update_for(Dependency::YtDlp).is_none());
    }

    #[test]
    fn respects_max_concurrent_and_queues_the_rest() {
        let f = fixture("queue", "echo '[download] Destination: /x/v.mp4'\nsleep 1");
        let a = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", false).unwrap();
        let b = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba 2", false).unwrap();
        let jobs = f.core.jobs();
        assert!(jobs.iter().find(|j| j.id == a).unwrap().state.is_active());
        assert_eq!(jobs.iter().find(|j| j.id == b).unwrap().state, JobState::Queued);
        // Cancelar el que está en cola no lanza ningún proceso.
        f.core.cancel(b);
        assert_eq!(f.core.jobs().iter().find(|j| j.id == b).unwrap().state, JobState::Cancelled);
        wait_for(&f.core, a, |s| s.state == JobState::Completed);
    }

    #[test]
    fn second_job_starts_when_first_finishes() {
        let f = fixture("chain", "echo '[download] Destination: /x/v.mp4'\nsleep 0.3");
        let a = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", false).unwrap();
        let b = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba 2", false).unwrap();
        wait_for(&f.core, a, |s| s.state == JobState::Completed);
        wait_for(&f.core, b, |s| s.state == JobState::Completed);
    }

    #[test]
    fn remove_and_clear_only_affect_finished_jobs() {
        let f = fixture("clear", "echo '[download] Destination: /x/v.mp4'\nsleep 0.2");
        let a = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", false).unwrap();
        f.core.remove(a); // aún activo: no se quita
        assert_eq!(f.core.jobs().len(), 1);
        wait_for(&f.core, a, |s| s.state == JobState::Completed);
        f.core.clear_finished();
        assert!(f.core.jobs().is_empty());
        assert!(f.events.lock().unwrap().iter().any(|e| matches!(e, CoreEvent::JobRemoved(id) if *id == a)));
    }

    #[test]
    fn rejects_bad_destination_and_bad_selector() {
        let f = fixture("bad", "exit 0");
        let err = f.core.enqueue(&info(), &option(), Path::new("relativa/carpeta"), "x", false).unwrap_err();
        assert!(err.contains("ruta completa"), "{err}");
        let err = f.core.enqueue(&info(), &option(), Path::new(""), "x", false).unwrap_err();
        assert!(err.contains("carpeta"), "{err}");
        let mut bad = option();
        bad.format_selector = "18; calc".into();
        assert!(f.core.enqueue(&info(), &bad, &dest(&f), "x", false).is_err());
        let mut hostile = info();
        hostile.source_url = "https://evil.example/x".into();
        assert!(f.core.enqueue(&hostile, &option(), &dest(&f), "x", false).is_err());
        assert!(f.core.jobs().is_empty());
    }

    #[test]
    fn check_output_detects_taken_names_and_numbers_the_alternative() {
        let f = fixture("names", "exit 0");
        let d = dest(&f);
        fs::create_dir_all(&d).unwrap();
        let free = f.core.check_output(&d, "Mi vídeo", &option()).unwrap();
        assert!(!free.exists);
        assert_eq!((free.stem.as_str(), free.unique_stem.as_str()), ("Mi vídeo", "Mi vídeo"));
        assert_eq!(free.path, d.join("Mi vídeo.mp4"));

        fs::write(d.join("Mi vídeo.mp4"), b"x").unwrap();
        let taken = f.core.check_output(&d, "Mi vídeo", &option()).unwrap();
        assert!(taken.exists);
        assert_eq!(taken.unique_stem, "Mi vídeo (1)");
        fs::write(d.join("Mi vídeo (1).mp4"), b"x").unwrap();
        assert_eq!(f.core.check_output(&d, "Mi vídeo", &option()).unwrap().unique_stem, "Mi vídeo (2)");

        // Otra extensión (otro contenedor) no choca; los nombres se sanean.
        let mut mkv = option();
        mkv.output_container = "mkv".into();
        assert!(!f.core.check_output(&d, "Mi vídeo", &mkv).unwrap().exists);
        assert_eq!(f.core.check_output(&d, "a/b:c", &option()).unwrap().stem, "a_b_c");
        assert_eq!(f.core.suggested_file_stem(&info()), "Prueba rara");
    }

    #[test]
    fn existing_file_needs_overwrite_and_flag_reaches_yt_dlp() {
        // El «yt-dlp» falso guarda los argumentos que recibe.
        let f = fixture("overwrite", "printf '%s\\n' \"$@\" > \"$0.args\"\necho '[download] Destination: /x/v.mp4'");
        let d = dest(&f);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("Mi vídeo.mp4"), b"viejo").unwrap();

        let err = f.core.enqueue(&info(), &option(), &d, "Mi vídeo", false).unwrap_err();
        assert!(err.contains("Ya existe"), "{err}");
        assert!(f.core.jobs().is_empty());

        let id = f.core.enqueue(&info(), &option(), &d, "Mi vídeo", true).unwrap();
        wait_for(&f.core, id, |s| s.state == JobState::Completed);
        let args = fs::read_to_string(f.root.join("tools").join("yt-dlp.args")).unwrap();
        assert!(args.lines().any(|l| l == "--force-overwrites"), "{args}");
        assert!(args.lines().any(|l| l == "Mi vídeo.%(ext)s"), "{args}");

        // Con un nombre alternativo libre no hace falta sobrescribir.
        let alt = f.core.check_output(&d, "Mi vídeo", &option()).unwrap().unique_stem;
        let id = f.core.enqueue(&info(), &option(), &d, &alt, false).unwrap();
        wait_for(&f.core, id, |s| s.state == JobState::Completed);
        let args = fs::read_to_string(f.root.join("tools").join("yt-dlp.args")).unwrap();
        assert!(args.lines().any(|l| l == "--no-overwrites") && args.contains("Mi vídeo (1).%(ext)s"), "{args}");
    }

    #[test]
    fn two_pending_jobs_cannot_target_the_same_file() {
        let f = fixture("pending", "echo '[download] Destination: /x/v.mp4'\nsleep 1");
        let d = dest(&f);
        let a = f.core.enqueue(&info(), &option(), &d, "Igual", false).unwrap();
        // Ni siquiera con «sobrescribir»: otro trabajo va a escribir ese archivo.
        assert!(f.core.enqueue(&info(), &option(), &d, "igual", true).is_err());
        let check = f.core.check_output(&d, "Igual", &option()).unwrap();
        assert!(check.exists && check.unique_stem == "Igual (1)");
        f.core.cancel(a);
        wait_for(&f.core, a, |s| s.state.is_finished());
        assert!(!f.core.check_output(&d, "Igual", &option()).unwrap().exists);
    }

    /// «yt-dlp» falso que crea de verdad un vídeo con FFmpeg en la carpeta que recibe con `-P`.
    fn recode_fixture(name: &str, ffmpeg: &Path) -> Fixture {
        let body = format!(
            r#"while [ $# -gt 0 ]; do case "$1" in -P) dir="$2";; esac; shift; done
"{ff}" -v error -y -f lavfi -i testsrc=d=2:s=320x180:r=30 -f lavfi -i sine=d=2 -c:v libvpx-vp9 -c:a aac "$dir/source.mkv"
echo "[download] Destination: $dir/source.mkv"
echo 'UMDP|finished|100|100|NA|NA|NA'"#,
            ff = ffmpeg.display()
        );
        let f = fixture(name, &body);
        std::os::unix::fs::symlink(ffmpeg, f.root.join("tools").join("ffmpeg")).unwrap();
        f
    }

    fn system_ffmpeg() -> Option<PathBuf> {
        std::env::var_os("PATH")?.to_str()?.split(':').map(|d| Path::new(d).join("ffmpeg")).find(|p| p.is_file())
    }

    fn recode_option() -> DownloadOption {
        DownloadOption { recode_video: Some("H.264".into()), ..option() }
    }

    #[test]
    fn recode_job_downloads_to_temp_then_publishes_the_final_file() {
        let Some(ffmpeg) = system_ffmpeg() else {
            eprintln!("ffmpeg no disponible: prueba omitida");
            return;
        };
        let f = recode_fixture("recode", &ffmpeg);
        let d = dest(&f);
        let id = f.core.enqueue(&info(), &recode_option(), &d, "Mi vídeo", false).unwrap();
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Completed, "{:?}", done.error);
        assert_eq!(done.output_path, Some(d.join("Mi vídeo.mp4")));
        assert!(d.join("Mi vídeo.mp4").metadata().unwrap().len() > 0);
        assert!(!done.recoding && done.fraction == 1.0);
        // En destino solo queda el archivo final; el temporal se ha borrado.
        let names: Vec<String> = fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["Mi vídeo.mp4"]);
        let temp = f.root.join("cache").join("jobs");
        assert!(!temp.exists() || fs::read_dir(&temp).unwrap().next().is_none());
        // La fase de recodificación se notificó a la interfaz y el progreso nunca retrocedió.
        let events = f.events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(e, CoreEvent::JobChanged(s) if s.recoding && s.state == JobState::Processing)));
        let fractions: Vec<f32> = events.iter().filter_map(|e| if let CoreEvent::JobChanged(s) = e { Some(s.fraction) } else { None }).collect();
        assert!(fractions.windows(2).all(|w| w[0] <= w[1]), "{fractions:?}");
    }

    #[test]
    fn cancelling_a_recode_job_leaves_no_temporary_files() {
        let f = fixture("recode-cancel", "while [ $# -gt 0 ]; do case \"$1\" in -P) dir=\"$2\";; esac; shift; done\ntouch \"$dir/source.mkv.part\"\necho \"[download] Destination: $dir/source.mkv\"\nsleep 30");
        std::os::unix::fs::symlink("/bin/true", f.root.join("tools").join("ffmpeg")).unwrap();
        let d = dest(&f);
        let id = f.core.enqueue(&info(), &recode_option(), &d, "Mi vídeo", false).unwrap();
        wait_for(&f.core, id, |s| s.state == JobState::Downloading);
        f.core.cancel(id);
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Cancelled);
        assert!(fs::read_dir(&d).unwrap().next().is_none(), "no debe quedar nada en destino");
        let temp = f.root.join("cache").join("jobs");
        assert!(!temp.exists() || fs::read_dir(&temp).unwrap().next().is_none());
    }

    #[test]
    fn recode_requires_ffmpeg_and_a_known_target() {
        let f = fixture("recode-missing", "exit 0");
        // La búsqueda de herramientas también mira el PATH: solo se puede comprobar la ausencia
        // de FFmpeg en una máquina que no lo tenga instalado.
        if system_ffmpeg().is_none() {
            let err = f.core.enqueue(&info(), &recode_option(), &dest(&f), "x", false).unwrap_err();
            assert!(err.contains("FFmpeg"), "{err}");
        }
        let weird = DownloadOption { recode_video: Some("VP9".into()), ..option() };
        assert!(f.core.enqueue(&info(), &weird, &dest(&f), "x", false).is_err());
    }

    #[test]
    fn reveal_only_works_for_completed_jobs_whose_file_still_exists() {
        let f = fixture("reveal", "echo '[download] Destination: /x/no-existe.mp4'");
        assert!(f.core.reveal(JobId(99)).unwrap_err().contains("no tiene un archivo"));
        let id = f.core.enqueue(&info(), &option(), &dest(&f), "Prueba", false).unwrap();
        wait_for(&f.core, id, |s| s.state == JobState::Completed);
        // El archivo que indicó yt-dlp no existe: se explica en lugar de abrir nada.
        assert!(f.core.reveal(id).unwrap_err().contains("ya no existe"));
    }

    #[test]
    fn settings_persist_and_download_dir_falls_back() {
        let f = fixture("settings", "exit 0");
        let chosen = f.root.join("elegida");
        f.core
            .update_settings(|s| {
                s.theme = umd_storage::Theme::Dark;
                s.download_dir = Some(chosen.clone());
            })
            .unwrap();
        assert_eq!(f.core.effective_download_dir(), chosen);
        let reloaded = Settings::load(&f.root.join("data").join("settings.conf")).settings;
        assert_eq!(reloaded.theme, umd_storage::Theme::Dark);
        assert_eq!(reloaded.download_dir, Some(chosen));
    }

    #[test]
    fn tool_status_reports_problems_when_missing() {
        let status = ToolStatus::default();
        assert_eq!(status.problems().len(), 2);
        assert!(status.summary().contains("no encontrado"));
    }

    // ---------------------------------------------------------- listas y Facebook

    const FAKE_SITE: &str = r##"last=""; for a in "$@"; do last="$a"; done
case "$*" in
  *--flat-playlist*)
    echo '{"_type":"playlist","id":"PLtest123","title":"Mi lista","playlist_count":3,"entries":[{"id":"aaaaaaaaaaa","title":"Uno","duration":5},{"id":"[x]","title":"[Private video]"},{"id":"ccccccccccc","title":"Tres"}]}';;
  *facebook.com*--dump-single-json*|*--dump-single-json*facebook.com*)
    echo '{"id":"1234567890123","title":"Vídeo de Facebook","uploader":"Página","formats":[{"format_id":"sd","ext":"mp4"},{"format_id":"hd","ext":"mp4","height":720}]}';;
  *--dump-single-json*)
    id="${last##*v=}"
    sleep "${UMD_TEST_SLEEP:-0}"
    if [ "$id" = "bbbbbbbbbbb" ]; then echo 'ERROR: [youtube] x: Private video' >&2; exit 1; fi
    echo "{\"id\":\"$id\",\"title\":\"Titulo $id\",\"duration\":10,\"formats\":[{\"format_id\":\"140\",\"ext\":\"m4a\",\"vcodec\":\"none\",\"acodec\":\"mp4a.40.2\",\"abr\":128}]}";;
  *) echo '[download] Destination: /x/a.m4a';;
esac"##;

    fn analyzed(f: &Fixture, url: &str) -> Result<Analyzed, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        f.core.analyze(url.to_string(), move |r| drop(tx.send(r)), |_| {});
        rx.recv_timeout(Duration::from_secs(15)).expect("el análisis no terminó")
    }

    fn playlist_of(ids: &[&str]) -> PlaylistInfo {
        PlaylistInfo {
            id: "PLtest123".into(),
            title: "Mi lista".into(),
            uploader: None,
            entries: ids
                .iter()
                .map(|id| umd_engine::PlaylistEntry { id: id.to_string(), title: format!("Vídeo {id}"), duration_secs: None })
                .collect(),
            unavailable: 0,
            truncated: false,
        }
    }

    fn audio_sel() -> Selection {
        Selection { mode: DownloadMode::AudioOnly, container: Some("m4a".into()), ..Selection::default() }
    }

    fn all_picks(p: &PlaylistInfo) -> Vec<PlaylistPick> {
        p.entries.iter().cloned().enumerate().map(|(index, entry)| PlaylistPick { index, entry, custom: None }).collect()
    }

    fn run_playlist_to_end(f: &Fixture, p: &PlaylistInfo, numbered: bool) -> Vec<PlaylistProgress> {
        run_picks_to_end(f, p, all_picks(p), numbered)
    }

    fn run_picks_to_end(f: &Fixture, p: &PlaylistInfo, picks: Vec<PlaylistPick>, numbered: bool) -> Vec<PlaylistProgress> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        f.core.enqueue_playlist(p, picks, &audio_sel(), numbered, &dest(f), move |x| sink.lock().unwrap().push(x)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !seen.lock().unwrap().last().is_some_and(|x| x.finished) {
            assert!(Instant::now() < deadline, "la lista no terminó");
            thread::sleep(Duration::from_millis(25));
        }
        let out = seen.lock().unwrap().clone();
        out
    }

    #[test]
    fn a_playlist_url_is_analyzed_into_its_available_videos_without_formats() {
        let f = fixture("pl-analyze", FAKE_SITE);
        let Ok(Analyzed::Playlist(p)) = analyzed(&f, "https://www.youtube.com/playlist?list=PLtest123&si=x") else {
            panic!("se esperaba una lista");
        };
        assert_eq!((p.info.title.as_str(), p.info.entries.len(), p.info.unavailable), ("Mi lista", 2, 1));
        assert!(!p.info.truncated);
    }

    #[test]
    fn a_facebook_video_is_analyzed_with_codec_less_formats() {
        let f = fixture("fb-analyze", FAKE_SITE);
        let Ok(Analyzed::Video(a)) = analyzed(&f, "https://www.facebook.com/SomePage/videos/1234567890123/") else {
            panic!("se esperaba un vídeo");
        };
        assert_eq!((a.info.provider.as_str(), a.info.title.as_str()), ("facebook", "Vídeo de Facebook"));
        assert_eq!(a.choices.option.as_ref().unwrap().format_selector, "hd");
        assert_eq!(a.choices.modes.values, vec!["video_audio"]);
        // Y se encola como cualquier otro vídeo.
        let id = f.core.enqueue(&a.info, a.choices.option.as_ref().unwrap(), &dest(&f), "fb", false).unwrap();
        assert_eq!(wait_for(&f.core, id, |s| s.state.is_finished()).state, JobState::Completed);
    }

    #[test]
    fn unsupported_or_malformed_links_fail_before_running_anything() {
        let f = fixture("bad-link", "touch \"$0.ran\"");
        for url in ["https://vimeo.com/1", "https://www.facebook.com/SomePage", "https://www.youtube.com/playlist"] {
            assert!(analyzed(&f, url).is_err(), "{url}");
        }
        assert!(!f.core.shared.paths.tools_dir.join("yt-dlp.ran").exists());
        let mut i = info();
        i.source_url = "https://www.youtube.com/playlist?list=PLtest123".into();
        assert!(f.core.enqueue(&i, &option(), &dest(&f), "x", false).is_err());
    }

    #[test]
    fn playlist_videos_go_to_a_subfolder_with_unique_numbered_names_and_failures_are_skipped() {
        let f = fixture("pl-run", FAKE_SITE);
        let folder = dest(&f).join("Mi lista");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("02 - Titulo bbbbbbbbbbb.m4a"), b"x").unwrap();
        fs::write(folder.join("01 - Titulo aaaaaaaaaaa.m4a"), b"x").unwrap(); // ya existe: no se sobrescribe
        let p = playlist_of(&["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"]);
        let seen = run_playlist_to_end(&f, &p, true);
        let last = seen.last().unwrap();
        assert_eq!((last.queued, last.skipped, last.processed, last.total), (2, 1, 3, 3));
        assert!(last.message.contains("2 de 3") && last.message.contains("1 omitidos"), "{}", last.message);
        assert!(last.message.contains("Vídeo bbbbbbbbbbb"), "{}", last.message); // el motivo se cuenta
        let mut titles: Vec<String> = f.core.jobs().into_iter().map(|j| j.title).collect();
        titles.sort();
        assert_eq!(titles, ["01 - Titulo aaaaaaaaaaa (1)", "03 - Titulo ccccccccccc"]);
        assert!(f.core.jobs().iter().all(|j| j.id.0 > 0));
        assert!(seen.iter().any(|x| !x.finished && x.message.starts_with("Añadiendo")));
    }

    #[test]
    fn only_one_playlist_runs_at_a_time_and_it_can_be_stopped() {
        let f = fixture("pl-stop", &format!("UMD_TEST_SLEEP=0.4\nexport UMD_TEST_SLEEP\n{FAKE_SITE}"));
        let p = playlist_of(&["aaaaaaaaaaa", "ccccccccccc", "ddddddddddd", "eeeeeeeeeee"]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        f.core.enqueue_playlist(&p, all_picks(&p), &audio_sel(), false, &dest(&f), move |x| sink.lock().unwrap().push(x)).unwrap();
        let second = f.core.enqueue_playlist(&p, all_picks(&p), &audio_sel(), false, &dest(&f), |_| {});
        assert!(second.unwrap_err().contains("otra lista"));
        thread::sleep(Duration::from_millis(600));
        f.core.cancel_playlist();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !seen.lock().unwrap().last().is_some_and(|x| x.finished) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(25));
        }
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert!(last.message.starts_with("Detenido."), "{}", last.message);
        assert!(last.queued < 4);
        // Terminada la anterior se puede añadir otra.
        assert!(f.core.enqueue_playlist(&p, all_picks(&p), &audio_sel(), false, &dest(&f), |_| {}).is_ok());
    }

    #[test]
    fn video_playlists_need_ffmpeg_and_a_destination() {
        let f = fixture("pl-checks", FAKE_SITE);
        let p = playlist_of(&["aaaaaaaaaaa"]);
        if f.core.refresh_tools().ffmpeg.is_none() {
            let err = f.core.enqueue_playlist(&p, all_picks(&p), &Selection::default(), false, &dest(&f), |_| {}).unwrap_err();
            assert!(err.contains("FFmpeg"), "{err}");
        }
        let err = f.core.enqueue_playlist(&p, all_picks(&p), &audio_sel(), false, Path::new("relativa"), |_| {}).unwrap_err();
        assert!(err.contains("ruta completa"), "{err}");
        let none = f.core.enqueue_playlist(&p, vec![], &audio_sel(), false, &dest(&f), |_| {}).unwrap_err();
        assert!(none.contains("al menos un vídeo"), "{none}");
    }

    #[test]
    fn only_marked_videos_are_added_keeping_their_position_and_custom_choices_skip_the_analysis() {
        let f = fixture("pl-picks", FAKE_SITE);
        let p = playlist_of(&["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc", "ddddddddddd"]);
        // «bbbbbbbbbbb» falla al analizarse, pero con configuración propia (ya analizado) se añade igual.
        let mut custom_info = info();
        custom_info.id = "bbbbbbbbbbb".into();
        custom_info.title = "A mi manera".into();
        let mut custom_option = option();
        custom_option.output_container = "mp4".into();
        let picks = vec![
            PlaylistPick { index: 1, entry: p.entries[1].clone(), custom: Some((custom_info, custom_option)) },
            PlaylistPick { index: 3, entry: p.entries[3].clone(), custom: None },
        ];
        let seen = run_picks_to_end(&f, &p, picks, true);
        let last = seen.last().unwrap();
        assert_eq!((last.queued, last.skipped, last.total), (2, 0, 2));
        assert!(last.message.contains("2 de 2"), "{}", last.message);
        let mut titles: Vec<String> = f.core.jobs().into_iter().map(|j| j.title).collect();
        titles.sort();
        // El número es la posición en la lista, no en la selección.
        assert_eq!(titles, ["02 - A mi manera", "04 - Titulo ddddddddddd"]);
        // Con la opción propia la descarga usa su selector («18»), no el de la configuración general («140»).
        let selectors: Vec<String> =
            f.core.shared.queue.lock().unwrap().jobs.iter().map(|j| j.plan.selector.clone()).collect();
        assert!(selectors.contains(&"18".to_string()) && selectors.contains(&"140".to_string()), "{selectors:?}");
    }
}
