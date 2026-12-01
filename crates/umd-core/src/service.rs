//! Servicio principal: análisis, cola de descargas y ajustes.
//!
//! Reglas de concurrencia:
//! - Ninguna operación larga corre en el hilo de la interfaz.
//! - Los eventos (`notify`) se emiten siempre *después* de soltar los
//!   cerrojos internos, así la interfaz puede llamar de vuelta sin bloquearse.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use umd_compat::{
    choose, is_valid_selector, sanitize_text, Choices, DownloadMode, DownloadOption, MediaInfo, Selection,
};
use umd_engine::args::download_args;
use umd_engine::{
    fetch_thumbnail, normalize_youtube_url, probe_version, run_download, DownloadControl,
    DownloadEvent, DownloadOutcome, DownloadSpec, EngineError, ToolPaths,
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
    /// Título ya saneado.
    pub title: String,
    pub state: JobState,
    /// Progreso global de la descarga, 0.0 – 1.0.
    pub fraction: f32,
    /// Pista actual (0-based) y número total de pistas.
    pub stream_index: u32,
    pub stream_count: u32,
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

/// Resultado de analizar una URL.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub info: MediaInfo,
    /// Listas en cascada con la selección inicial (según los ajustes).
    pub choices: Choices,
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
struct JobPlan {
    url: String,
    selector: String,
    merge_container: Option<String>,
    remux_container: Option<String>,
    dest_dir: PathBuf,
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
        Core {
            shared: Arc::new(Shared {
                paths,
                tools: Mutex::new(tools),
                settings: Mutex::new(loaded.settings),
                queue: Mutex::new(Queue::default()),
                notify: Box::new(notify),
                startup_warning: loaded.warning,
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

    // --------------------------------------------------------------- análisis

    /// Analiza una URL en un hilo de trabajo.
    ///
    /// `on_info` se llama en cuanto se conocen los datos y formatos;
    /// `on_thumbnail` después, con la miniatura si se pudo obtener. Ambos se
    /// invocan desde el hilo de trabajo.
    pub fn analyze<F, G>(&self, url: String, on_info: F, on_thumbnail: G)
    where
        F: FnOnce(Result<Analysis, String>) + Send + 'static,
        G: FnOnce(Option<PathBuf>) + Send + 'static,
    {
        let core = self.clone();
        thread::spawn(move || core.analyze_blocking(&url, on_info, on_thumbnail));
    }

    fn analyze_blocking<F, G>(&self, url: &str, on_info: F, on_thumbnail: G)
    where
        F: FnOnce(Result<Analysis, String>),
        G: FnOnce(Option<PathBuf>),
    {
        let normalized = match normalize_youtube_url(url) {
            Ok(n) => n,
            Err(e) => return on_info(Err(e.to_string())),
        };
        self.refresh_tools();
        let tools = lock(&self.shared.tools).clone();
        let cache = self.shared.paths.ytdlp_cache_dir();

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
            return on_info(Err(
                "YouTube no ofrece formatos descargables para este vídeo con la configuración actual."
                    .to_string(),
            ));
        }
        let video_id = info.id.clone();
        on_info(Ok(Analysis { info, choices }));

        let thumbs = self.shared.paths.thumbnails_dir();
        on_thumbnail(fetch_thumbnail(&tools, &cache, &thumbs, &normalized, &video_id));
    }

    // ------------------------------------------------------------------ cola

    /// Recalcula las listas en cascada para una selección. Es una operación
    /// pura y rápida (no ejecuta herramientas externas): se puede llamar desde la interfaz.
    pub fn choices(&self, info: &MediaInfo, selection: &Selection) -> Choices {
        choose(info, selection)
    }

    /// Añade una descarga a la cola. Valida destino y herramientas antes de aceptarla.
    pub fn enqueue(&self, info: &MediaInfo, option: &DownloadOption, dest_dir: &Path) -> Result<JobId, String> {
        let url = normalize_youtube_url(&info.source_url).map_err(|e| e.to_string())?;
        if !is_valid_selector(&option.format_selector) {
            return Err("La opción de descarga seleccionada no es válida.".to_string());
        }
        validate_dest_dir(dest_dir)?;

        let tools = self.refresh_tools();
        if tools.yt_dlp.is_none() {
            return Err(EngineError::ToolMissing("yt-dlp").to_string());
        }
        if option.needs_ffmpeg() && tools.ffmpeg.is_none() {
            return Err(
                "Esta opción necesita FFmpeg (combinar vídeo y audio o cambiar de contenedor) y no se ha encontrado. Copia ffmpeg.exe y ffprobe.exe en la carpeta «tools», o elige una combinación que no lo necesite."
                    .to_string(),
            );
        }

        let title = {
            let t = sanitize_text(&info.title, 200);
            if t.is_empty() { "Sin título".to_string() } else { t }
        };
        let plan = JobPlan {
            url: url.as_str().to_string(),
            selector: option.format_selector.clone(),
            merge_container: option.needs_merge.then(|| option.output_container.clone()),
            remux_container: option.needs_remux.then(|| option.output_container.clone()),
            dest_dir: dest_dir.to_path_buf(),
        };
        let stream_count = if option.needs_merge { 2 } else { 1 };

        let (id, snapshot) = {
            let mut queue = lock(&self.shared.queue);
            queue.next_id += 1;
            let id = JobId(queue.next_id);
            let snapshot = JobSnapshot {
                id,
                title,
                state: JobState::Queued,
                fraction: 0.0,
                stream_index: 0,
                stream_count,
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

    pub fn jobs(&self) -> Vec<JobSnapshot> {
        lock(&self.shared.queue).jobs.iter().map(|j| j.snapshot.clone()).collect()
    }

    /// Cancela una descarga: en cola, se descarta; en marcha, se termina el proceso.
    pub fn cancel(&self, id: JobId) {
        let mut changed = None;
        {
            let mut queue = lock(&self.shared.queue);
            if let Some(job) = queue.jobs.iter_mut().find(|j| j.snapshot.id == id) {
                if job.snapshot.state == JobState::Queued {
                    job.snapshot.state = JobState::Cancelled;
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
    }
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
            s.fraction = 1.0;
            s.speed = None;
            s.eta_secs = None;
            s.output_path = outcome.output_path;
        }),
        Err(EngineError::Cancelled) => update_job(&shared, id, |s| {
            s.state = JobState::Cancelled;
            s.speed = None;
            s.eta_secs = None;
        }),
        Err(e) => update_job(&shared, id, |s| {
            s.state = JobState::Failed;
            s.speed = None;
            s.eta_secs = None;
            s.error = Some(e.to_string());
        }),
    }
    pump(&shared);
}

fn execute(
    shared: &Arc<Shared>,
    id: JobId,
    plan: &JobPlan,
    stream_count: u32,
    control: &DownloadControl,
) -> Result<DownloadOutcome, EngineError> {
    let tools = lock(&shared.tools).clone();
    let program = tools.require_yt_dlp()?.to_path_buf();
    let cache = shared.paths.ytdlp_cache_dir();
    let spec = DownloadSpec {
        url: &plan.url,
        format_selector: &plan.selector,
        merge_container: plan.merge_container.as_deref(),
        remux_container: plan.remux_container.as_deref(),
        dest_dir: &plan.dest_dir,
        ffmpeg_dir: tools.ffmpeg_dir(),
        cache_dir: &cache,
    };
    let args = download_args(&spec)?;

    let mut stream_index = 0u32;
    let mut last_emit: Option<Instant> = None;
    run_download(&program, &args, control, |event| match event {
        DownloadEvent::Started => {}
        DownloadEvent::StreamStarted(index) => {
            stream_index = index.min(stream_count.saturating_sub(1));
            update_job(shared, id, |s| {
                s.state = JobState::Downloading;
                s.stream_index = stream_index;
                s.fraction = s.fraction.max(stream_index as f32 / stream_count as f32);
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
                s.fraction = overall.clamp(0.0, 0.99).max(s.fraction);
                s.downloaded = p.downloaded;
                s.total = p.total;
                s.speed = p.speed;
                s.eta_secs = p.eta_secs;
            });
        }
        DownloadEvent::Processing => update_job(shared, id, |s| {
            s.state = JobState::Processing;
            s.fraction = s.fraction.max(0.99);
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
        let id = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Completed);
        assert_eq!(done.fraction, 1.0);
        assert_eq!(done.output_path, Some(PathBuf::from("/x/v.mp4")));
        assert_eq!(done.title, "Prueba rara"); // el título se sanea
        let events = f.events.lock().unwrap();
        let saw_progress = events.iter().any(|e| {
            matches!(e, CoreEvent::JobChanged(s) if s.state == JobState::Downloading && s.fraction > 0.0 && s.speed.is_some())
        });
        assert!(saw_progress, "no se vio progreso intermedio");
    }

    #[test]
    fn failing_tool_marks_job_failed_with_friendly_message() {
        let f = fixture("fail", "echo 'ERROR: [youtube] x: Private video' >&2\nexit 1");
        let id = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().contains("privado"));
    }

    #[test]
    fn cancel_stops_running_job_and_removes_process() {
        let f = fixture("cancel", "echo '[download] Destination: /x/v.mp4'\nsleep 30");
        let id = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
        wait_for(&f.core, id, |s| s.state == JobState::Downloading);
        f.core.cancel(id);
        let done = wait_for(&f.core, id, |s| s.state.is_finished());
        assert_eq!(done.state, JobState::Cancelled);
    }

    #[test]
    fn respects_max_concurrent_and_queues_the_rest() {
        let f = fixture("queue", "echo '[download] Destination: /x/v.mp4'\nsleep 1");
        let a = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
        let b = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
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
        let a = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
        let b = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
        wait_for(&f.core, a, |s| s.state == JobState::Completed);
        wait_for(&f.core, b, |s| s.state == JobState::Completed);
    }

    #[test]
    fn remove_and_clear_only_affect_finished_jobs() {
        let f = fixture("clear", "echo '[download] Destination: /x/v.mp4'\nsleep 0.2");
        let a = f.core.enqueue(&info(), &option(), &dest(&f)).unwrap();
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
        let err = f.core.enqueue(&info(), &option(), Path::new("relativa/carpeta")).unwrap_err();
        assert!(err.contains("ruta completa"), "{err}");
        let err = f.core.enqueue(&info(), &option(), Path::new("")).unwrap_err();
        assert!(err.contains("carpeta"), "{err}");
        let mut bad = option();
        bad.format_selector = "18; calc".into();
        assert!(f.core.enqueue(&info(), &bad, &dest(&f)).is_err());
        let mut hostile = info();
        hostile.source_url = "https://evil.example/x".into();
        assert!(f.core.enqueue(&hostile, &option(), &dest(&f)).is_err());
        assert!(f.core.jobs().is_empty());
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
}
