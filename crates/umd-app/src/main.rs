//! Universal Media Downloader (UMD) v0.0.1 Alpha: interfaz de escritorio.
//!
//! Este crate solo contiene la interfaz. Nunca ejecuta yt-dlp ni gestiona
//! procesos: todo pasa por `umd_core::Core`, que trabaja en hilos propios y
//! avisa con eventos que aquí se reenvían al bucle de la interfaz.

// En release para Windows no se abre una ventana de consola.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use umd_core::fmt::{format_bytes, format_duration, format_eta, format_speed};
use umd_core::{
    Analysis, AppPaths, ChoiceList, Choices, Core, CoreEvent, DefaultMode, JobId, JobSnapshot, JobState, Level,
    MediaInfo, Theme, ToolStatus, MAX_CONCURRENT_LIMIT,
};

slint::include_modules!();

/// Contenido analizado y estado actual de los selectores en cascada.
struct Session {
    info: MediaInfo,
    choices: Choices,
    /// FFmpeg disponible en el momento del análisis (para avisar de opciones que lo necesitan).
    ffmpeg: bool,
}

type SharedAnalysis = Arc<Mutex<Option<Session>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn main() {
    if let Err(e) = run() {
        // Sin consola en release: se muestra un cuadro de diálogo.
        rfd::MessageDialog::new()
            .set_title("Universal Media Downloader")
            .set_description(format!("No se pudo iniciar la aplicación:\n\n{e}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let paths = AppPaths::detect()?;
    let ui = MainWindow::new()?;
    let weak = ui.as_weak();

    ui.set_jobs(ModelRc::from(Rc::new(VecModel::<JobItem>::default())));

    // Los eventos del núcleo llegan desde hilos de trabajo y se reenvían al hilo de la interfaz.
    let event_target = Mutex::new(weak.clone());
    let core = Core::new(paths, move |event| {
        let target = lock(&event_target).clone();
        let _ = target.upgrade_in_event_loop(move |ui| apply_event(&ui, event));
    });
    let current: SharedAnalysis = Arc::new(Mutex::new(None));

    init_state(&ui, &core);
    connect_analyze(&ui, &core, &current);
    connect_selectors(&ui, &core, &current);
    connect_download(&ui, &core, &current);
    connect_folder(&ui, &core);
    connect_queue(&ui, &core);
    connect_settings(&ui, &core);

    ui.window().on_close_requested({
        let core = core.clone();
        move || {
            // Termina descargas en curso para no dejar procesos huérfanos.
            core.shutdown();
            slint::CloseRequestResponse::HideWindow
        }
    });

    ui.run()?;
    Ok(())
}

// ------------------------------------------------------------------ arranque

fn init_state(ui: &MainWindow, core: &Core) {
    let settings = core.settings();
    ui.global::<Palette>().set_dark(settings.theme == Theme::Dark);
    ui.set_default_mode(match settings.default_mode {
        DefaultMode::VideoAudio => 0,
        DefaultMode::AudioOnly => 1,
    });
    ui.set_max_concurrent(i32::from(settings.max_concurrent));
    ui.set_dest_dir(core.effective_download_dir().display().to_string().into());
    apply_tool_status(ui, &core.refresh_tools());
    if let Some(warning) = core.startup_warning() {
        ui.set_status_message(warning.into());
    }

    // Las versiones se consultan en segundo plano: ejecutar las herramientas tarda.
    let core = core.clone();
    let weak = ui.as_weak();
    thread::spawn(move || {
        let status = core.probe_tool_versions();
        let _ = weak.upgrade_in_event_loop(move |ui| apply_tool_status(&ui, &status));
    });
}

fn apply_tool_status(ui: &MainWindow, status: &ToolStatus) {
    ui.set_tools_info(status.summary().into());
    ui.set_tools_warning(status.problems().join("\n").into());
}

// ----------------------------------------------------------------- análisis

fn connect_analyze(ui: &MainWindow, core: &Core, current: &SharedAnalysis) {
    let core = core.clone();
    let current = Arc::clone(current);
    let weak = ui.as_weak();
    ui.on_analyze_clicked(move |url| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_busy() {
            return;
        }
        ui.set_busy(true);
        ui.set_error_message(SharedString::new());
        ui.set_status_message("Analizando el contenido con yt-dlp…".into());
        ui.set_has_info(false);
        ui.set_has_thumb(false);
        *lock(&current) = None;

        let info_weak = weak.clone();
        let info_current = Arc::clone(&current);
        let info_core = core.clone();
        let thumb_weak = weak.clone();
        let thumb_current = Arc::clone(&current);
        core.analyze(
            url.to_string(),
            move |result| {
                let _ = info_weak.upgrade_in_event_loop(move |ui| {
                    ui.set_busy(false);
                    match result {
                        Ok(analysis) => {
                            let ffmpeg = info_core.refresh_tools().ffmpeg.is_some();
                            show_analysis(&ui, &analysis, ffmpeg);
                            ui.set_status_message("Análisis completado.".into());
                            let Analysis { info, choices } = analysis;
                            *lock(&info_current) = Some(Session { info, choices, ffmpeg });
                        }
                        Err(message) => {
                            ui.set_status_message(SharedString::new());
                            ui.set_error_message(message.into());
                        }
                    }
                });
            },
            move |thumbnail| {
                let Some(path) = thumbnail else { return };
                let _ = thumb_weak.upgrade_in_event_loop(move |ui| {
                    // Descarta miniaturas tardías de un análisis anterior.
                    let current_id = lock(&thumb_current).as_ref().map(|s| s.info.id.clone());
                    let stem = path.file_stem().and_then(|s| s.to_str()).map(String::from);
                    if current_id.is_none() || current_id != stem {
                        return;
                    }
                    if let Ok(image) = slint::Image::load_from_path(&path) {
                        ui.set_info_thumb(image);
                        ui.set_has_thumb(true);
                    }
                });
            },
        );
    });
}

fn show_analysis(ui: &MainWindow, analysis: &Analysis, ffmpeg_available: bool) {
    apply_choices(ui, &analysis.choices, ffmpeg_available);

    let info = &analysis.info;
    ui.set_info_title(info.title.clone().into());
    ui.set_info_channel(info.uploader.clone().unwrap_or_else(|| "desconocido".to_string()).into());
    ui.set_info_duration(
        info.duration_secs
            .map(format_duration)
            .unwrap_or_else(|| "desconocida".to_string())
            .into(),
    );
    ui.set_has_info(true);
}

fn labels_model(list: &ChoiceList) -> ModelRc<SharedString> {
    let items: Vec<SharedString> = list.labels.iter().map(|l| SharedString::from(l.as_str())).collect();
    ModelRc::from(Rc::new(VecModel::from(items)))
}

fn index_of(list: &ChoiceList) -> i32 {
    list.selected.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1)
}

/// Vuelca a la interfaz las listas válidas de cada selector y la descarga resultante.
fn apply_choices(ui: &MainWindow, choices: &Choices, ffmpeg_available: bool) {
    ui.set_mode_labels(labels_model(&choices.modes));
    ui.set_mode_index(index_of(&choices.modes));
    ui.set_container_labels(labels_model(&choices.containers));
    ui.set_container_index(index_of(&choices.containers));
    ui.set_height_labels(labels_model(&choices.heights));
    ui.set_height_index(index_of(&choices.heights));
    ui.set_fps_labels(labels_model(&choices.fps));
    ui.set_fps_index(index_of(&choices.fps));
    ui.set_vcodec_labels(labels_model(&choices.vcodecs));
    ui.set_vcodec_index(index_of(&choices.vcodecs));
    ui.set_acodec_labels(labels_model(&choices.acodecs));
    ui.set_acodec_index(index_of(&choices.acodecs));

    match &choices.option {
        Some(option) => {
            let mut warning = option.warning.clone().unwrap_or_default();
            if option.needs_ffmpeg() && !ffmpeg_available {
                let note = "Requiere FFmpeg y no se ha encontrado en «tools»: no podrá descargarse hasta instalarlo.";
                warning = if warning.is_empty() { note.to_string() } else { format!("{warning} {note}") };
            }
            ui.set_has_option(true);
            ui.set_option_label(option.label.clone().into());
            ui.set_option_detail(option.detail.clone().into());
            ui.set_option_warning(warning.into());
        }
        None => {
            ui.set_has_option(false);
            ui.set_option_label(SharedString::new());
            ui.set_option_detail(SharedString::new());
            ui.set_option_warning(SharedString::new());
        }
    }
}

// --------------------------------------------------------- selectores en cascada

fn connect_selectors(ui: &MainWindow, core: &Core, current: &SharedAnalysis) {
    let core = core.clone();
    let current = Arc::clone(current);
    let weak = ui.as_weak();
    ui.on_selection_changed(move |level, index| {
        let Some(ui) = weak.upgrade() else { return };
        let (Some(level), Ok(index)) = (Level::from_index(level), usize::try_from(index)) else {
            return;
        };
        let mut guard = lock(&current);
        let Some(session) = guard.as_mut() else { return };
        // Operación pura y rápida: recalcula qué opciones siguen siendo válidas.
        let selection = session.choices.selection_with(level, index);
        session.choices = core.choices(&session.info, &selection);
        apply_choices(&ui, &session.choices, session.ffmpeg);
    });
}

// ---------------------------------------------------------------- descargas

fn connect_download(ui: &MainWindow, core: &Core, current: &SharedAnalysis) {
    let core = core.clone();
    let current = Arc::clone(current);
    let weak = ui.as_weak();
    ui.on_download_clicked(move || {
        let Some(ui) = weak.upgrade() else { return };
        let guard = lock(&current);
        let Some(session) = guard.as_ref() else { return };
        let Some(option) = session.choices.option.as_ref() else { return };
        let dest = PathBuf::from(ui.get_dest_dir().to_string());
        match core.enqueue(&session.info, option, &dest) {
            Ok(_) => {
                ui.set_error_message(SharedString::new());
                ui.set_status_message("Descarga añadida a la cola.".into());
            }
            Err(message) => ui.set_error_message(message.into()),
        }
    });
}

fn connect_folder(ui: &MainWindow, core: &Core) {
    let core = core.clone();
    let weak = ui.as_weak();
    ui.on_choose_folder_clicked(move || {
        let Some(ui) = weak.upgrade() else { return };
        let start = PathBuf::from(ui.get_dest_dir().to_string());
        let core = core.clone();
        let weak = weak.clone();
        // El diálogo es modal; se abre fuera del hilo de la interfaz.
        thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Elige la carpeta de descarga");
            if start.is_dir() {
                dialog = dialog.set_directory(&start);
            }
            let Some(dir) = dialog.pick_folder() else { return };
            let saved = core.update_settings(|s| s.download_dir = Some(dir.clone()));
            let shown = dir.display().to_string();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_dest_dir(shown.into());
                if let Err(message) = saved {
                    ui.set_error_message(message.into());
                }
            });
        });
    });
}

fn connect_queue(ui: &MainWindow, core: &Core) {
    let c = core.clone();
    ui.on_cancel_job(move |id| c.cancel(JobId(id as u64)));
    let c = core.clone();
    ui.on_remove_job(move |id| c.remove(JobId(id as u64)));
    let c = core.clone();
    ui.on_clear_finished(move || c.clear_finished());
}

// ------------------------------------------------------------------- ajustes

fn connect_settings(ui: &MainWindow, core: &Core) {
    let c = core.clone();
    let weak = ui.as_weak();
    ui.on_settings_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mode = if ui.get_default_mode() == 1 {
            DefaultMode::AudioOnly
        } else {
            DefaultMode::VideoAudio
        };
        let max = ui.get_max_concurrent().clamp(1, i32::from(MAX_CONCURRENT_LIMIT)) as u8;
        if let Err(message) = c.update_settings(|s| {
            s.default_mode = mode;
            s.max_concurrent = max;
        }) {
            ui.set_error_message(message.into());
        }
    });

    let c = core.clone();
    let weak = ui.as_weak();
    ui.on_theme_changed(move |dark| {
        let theme = if dark { Theme::Dark } else { Theme::Light };
        if let Err(message) = c.update_settings(|s| s.theme = theme) {
            if let Some(ui) = weak.upgrade() {
                ui.set_error_message(message.into());
            }
        }
    });
}

// ------------------------------------------------------- eventos de la cola

fn apply_event(ui: &MainWindow, event: CoreEvent) {
    let model = ui.get_jobs();
    let Some(rows) = model.as_any().downcast_ref::<VecModel<JobItem>>() else {
        return;
    };
    match event {
        CoreEvent::JobChanged(snapshot) => {
            let item = job_item(&snapshot);
            match rows.iter().position(|row| row.id == item.id) {
                Some(position) => rows.set_row_data(position, item),
                None => rows.insert(0, item), // las más recientes arriba
            }
        }
        CoreEvent::JobRemoved(id) => {
            if let Some(position) = rows.iter().position(|row| row.id == id.0 as i32) {
                rows.remove(position);
            }
        }
    }
}

fn job_item(s: &JobSnapshot) -> JobItem {
    let percent = (s.fraction.clamp(0.0, 1.0) * 100.0) as u32;
    let (state, status) = match s.state {
        JobState::Queued => (0, "En cola".to_string()),
        JobState::Starting => (1, "Iniciando".to_string()),
        JobState::Downloading => (1, format!("Descargando {percent}%")),
        JobState::Processing => (1, "Procesando".to_string()),
        JobState::Completed => (2, "Completada".to_string()),
        JobState::Failed => (3, "Fallida".to_string()),
        JobState::Cancelled => (4, "Cancelada".to_string()),
    };
    JobItem {
        id: s.id.0 as i32,
        title: s.title.clone().into(),
        state,
        status: status.into(),
        fraction: s.fraction.clamp(0.0, 1.0),
        detail: job_detail(s).into(),
    }
}

fn job_detail(s: &JobSnapshot) -> String {
    match s.state {
        JobState::Queued => "Esperando turno en la cola…".to_string(),
        JobState::Starting => "Iniciando yt-dlp…".to_string(),
        JobState::Downloading => {
            let mut parts = Vec::new();
            if s.stream_count > 1 {
                parts.push(format!("Pista {}/{}", s.stream_index + 1, s.stream_count));
            }
            match (s.downloaded, s.total) {
                (Some(d), Some(t)) => parts.push(format!("{} / {}", format_bytes(d), format_bytes(t))),
                (Some(d), None) => parts.push(format_bytes(d)),
                _ => {}
            }
            if let Some(speed) = s.speed {
                parts.push(format_speed(speed));
            }
            if let Some(eta) = s.eta_secs {
                parts.push(format!("quedan {}", format_eta(eta)));
            }
            if parts.is_empty() {
                "Descargando…".to_string()
            } else {
                parts.join(" · ")
            }
        }
        JobState::Processing => "Combinando vídeo y audio con FFmpeg…".to_string(),
        JobState::Completed => match &s.output_path {
            Some(path) => format!("Guardado en {}", path.display()),
            None => "Descarga completada.".to_string(),
        },
        JobState::Failed => s.error.clone().unwrap_or_else(|| "La descarga falló.".to_string()),
        JobState::Cancelled => "Descarga cancelada. Los archivos parciales (.part) se conservan por si la repites.".to_string(),
    }
}
