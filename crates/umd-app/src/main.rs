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
    playlist_choices, playlist_item_choices, Analysis, Analyzed, AppPaths, ChoiceList, Choices, Core, CoreEvent,
    DefaultMode, Dependency, DownloadMode, InstallPhase, JobId, JobSnapshot, JobState, Level, MediaInfo,
    PlaylistAnalysis, PlaylistInfo, PlaylistPick, PlaylistProgress, Selection, Theme, ToolStatus,
    MAX_CONCURRENT_LIMIT, PLAYLIST_BEST,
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

/// Configuración propia de un vídeo de la lista: ya analizado, con su cascada completa de selectores.
struct Custom {
    info: MediaInfo,
    choices: Choices,
    ffmpeg: bool,
}

/// Lista de reproducción analizada. `choices` es la configuración general (vale para todos los
/// vídeos); `custom[i]` es la configuración propia del vídeo `i`, si el usuario la hizo.
struct PlaylistSession {
    info: PlaylistInfo,
    choices: Choices,
    custom: Vec<Option<Custom>>,
    /// Vídeo cuyos selectores se están editando ahora.
    editing: Option<usize>,
}

type SharedPlaylist = Arc<Mutex<Option<PlaylistSession>>>;

/// Descarga en espera de que el usuario decida qué hacer con un nombre repetido.
struct Pending {
    /// Nombre elegido (saneado).
    stem: String,
    /// Alternativa libre: «nombre (1)»…
    unique_stem: String,
}

type SharedPending = Arc<Mutex<Option<Pending>>>;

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
    let playlist: SharedPlaylist = Arc::new(Mutex::new(None));

    init_state(&ui, &core);
    connect_analyze(&ui, &core, &current, &playlist);
    connect_selectors(&ui, &core, &current, &playlist);
    connect_languages(&ui, &core, &current, &playlist);
    connect_playlist(&ui, &core, &playlist);
    let pending: SharedPending = Arc::new(Mutex::new(None));
    connect_download(&ui, &core, &current, &playlist, &pending);
    connect_folder(&ui, &core);
    connect_queue(&ui, &core);
    connect_reveal(&ui, &core);
    connect_settings(&ui, &core);
    connect_setup(&ui, &core, &current);
    connect_hardware(&ui, &core);
    start_background_checks(&ui, &core);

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
    ui.set_hw_enabled(settings.hw_enabled);
    ui.set_check_updates(settings.check_updates);
    show_hardware_summary(ui, core);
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

fn connect_analyze(ui: &MainWindow, core: &Core, current: &SharedAnalysis, playlist: &SharedPlaylist) {
    let core = core.clone();
    let current = Arc::clone(current);
    let playlist = Arc::clone(playlist);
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
        ui.set_is_playlist(false);
        ui.set_playlist_editing(false);
        ui.set_playlist_rows(ModelRc::default());
        *lock(&current) = None;
        *lock(&playlist) = None;

        let info_weak = weak.clone();
        let info_current = Arc::clone(&current);
        let info_playlist = Arc::clone(&playlist);
        let info_core = core.clone();
        let thumb_weak = weak.clone();
        let thumb_current = Arc::clone(&current);
        core.analyze(
            url.to_string(),
            move |result| {
                let _ = info_weak.upgrade_in_event_loop(move |ui| {
                    ui.set_busy(false);
                    match result {
                        Ok(Analyzed::Video(analysis)) => {
                            let ffmpeg = info_core.refresh_tools().ffmpeg.is_some();
                            let stem = info_core.suggested_file_stem(&analysis.info);
                            ui.set_is_playlist(false);
                            show_analysis(&ui, &analysis, ffmpeg, &stem);
                            ui.set_status_message("Análisis completado.".into());
                            let Analysis { info, choices } = *analysis;
                            *lock(&info_current) = Some(Session { info, choices, ffmpeg });
                        }
                        Ok(Analyzed::Playlist(analysis)) => {
                            let choices = playlist_choices(&Selection::default());
                            show_playlist(&ui, &analysis, &choices);
                            ui.set_status_message("Lista analizada: elige cómo descargarla.".into());
                            let custom = analysis.info.entries.iter().map(|_| None).collect();
                            *lock(&info_playlist) =
                                Some(PlaylistSession { info: analysis.info, choices, custom, editing: None });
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

fn show_analysis(ui: &MainWindow, analysis: &Analysis, ffmpeg_available: bool, file_stem: &str) {
    apply_choices(ui, &analysis.choices, ffmpeg_available);
    // El título del vídeo se propone como nombre de archivo; el usuario puede cambiarlo.
    ui.set_file_name(file_stem.into());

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

/// Muestra una lista de reproducción: los mismos selectores que un vídeo, pero solo con lo que
/// vale para todos sus vídeos.
fn show_playlist(ui: &MainWindow, analysis: &PlaylistAnalysis, choices: &Choices) {
    let info = &analysis.info;
    ui.set_is_playlist(true);
    ui.set_playlist_editing(false);
    ui.set_has_thumb(false);
    ui.set_info_title(info.title.clone().into());
    ui.set_info_channel(info.uploader.clone().unwrap_or_else(|| "desconocido".to_string()).into());
    ui.set_info_duration(info.entries.len().to_string().into());
    ui.set_file_name(SharedString::new());
    // Todos los vídeos empiezan marcados y con la configuración general.
    let rows: Vec<PlaylistRow> = info
        .entries
        .iter()
        .map(|e| PlaylistRow {
            title: e.title.clone().into(),
            meta: e.duration_secs.map(format_duration).unwrap_or_default().into(),
            checked: true,
            custom: SharedString::new(),
        })
        .collect();
    ui.set_playlist_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    refresh_playlist_counts(ui);
    ui.set_has_info(true);
    apply_playlist(ui, info, choices);
}

/// Cuántos vídeos hay marcados (resumen, botón de descarga).
fn refresh_playlist_counts(ui: &MainWindow) {
    let rows = ui.get_playlist_rows();
    let total = rows.row_count();
    let checked = (0..total).filter(|i| rows.row_data(*i).is_some_and(|r| r.checked)).count();
    ui.set_playlist_any(checked > 0);
    ui.set_playlist_count(checked.to_string().into());
    ui.set_playlist_summary(format!("{checked} de {total} vídeos marcados").into());
}

/// Cambia una fila de la checklist sin reconstruir el modelo (así la lista no vuelve al principio).
fn change_row(ui: &MainWindow, index: usize, change: impl FnOnce(&mut PlaylistRow)) {
    let rows = ui.get_playlist_rows();
    if let Some(mut row) = rows.row_data(index) {
        change(&mut row);
        rows.set_row_data(index, row);
    }
}

/// Selectores de la lista y resumen de lo que se va a descargar.
fn apply_playlist(ui: &MainWindow, info: &PlaylistInfo, choices: &Choices) {
    apply_choices(ui, choices, true);
    let sel = &choices.selection;
    let container = sel.container.clone().unwrap_or_default().to_uppercase();
    let what = if sel.mode == DownloadMode::AudioOnly {
        format!("Solo audio · {container}")
    } else {
        let height = match sel.height {
            Some(h) if h != PLAYLIST_BEST => format!("hasta {h}p"),
            _ => "mejor resolución".to_string(),
        };
        format!("Vídeo + audio · {container} · {height}")
    };
    let mut notes: Vec<String> = Vec::new();
    if info.unavailable > 0 {
        notes.push(format!("{} vídeos no disponibles (privados o eliminados) se omiten.", info.unavailable));
    }
    if info.truncated {
        notes.push(format!(
            "La lista tiene más vídeos: UMD solo lee los primeros {}.",
            umd_core::MAX_PLAYLIST_ITEMS
        ));
    }
    ui.set_has_option(true);
    ui.set_option_recode(false);
    ui.set_option_label(format!("Configuración general: {what}").into());
    ui.set_option_detail(
        "Se guardan en una subcarpeta con el nombre de la lista. Si un nombre ya existe se añade « (1)»: nunca se sobrescribe nada."
            .into(),
    );
    ui.set_option_warning(notes.join(" ").into());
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
    ui.set_vcodec_labels(labels_model(&choices.vcodecs));
    ui.set_vcodec_index(index_of(&choices.vcodecs));
    ui.set_acodec_labels(labels_model(&choices.acodecs));
    ui.set_acodec_index(index_of(&choices.acodecs));
    let langs = &choices.languages;
    ui.set_lang_labels(ModelRc::from(Rc::new(VecModel::from(
        langs.labels.iter().map(|l| SharedString::from(l.as_str())).collect::<Vec<_>>(),
    ))));
    ui.set_lang_checked(ModelRc::from(Rc::new(VecModel::from(langs.checked.clone()))));
    ui.set_lang_multi(langs.multi);
    // Sin varios idiomas no aparece la checklist: se explica por qué para que no parezca un fallo.
    let note = if langs.is_empty() && choices.selection.mode != DownloadMode::VideoOnly && choices.option.is_some() {
        "Este vídeo no ofrece varias pistas de audio (idiomas) compatibles con este contenedor: se guarda la pista original. Cuando la fuente publica doblajes (en YouTube, por ejemplo), aquí aparecerá la lista para marcar los que quieras."
    } else {
        ""
    };
    ui.set_lang_note(note.into());

    match &choices.option {
        Some(option) => {
            let mut warning = option.warning.clone().unwrap_or_default();
            if option.needs_ffmpeg() && !ffmpeg_available {
                let note = "Requiere FFmpeg y no se ha encontrado en «tools»: no podrá descargarse hasta instalarlo.";
                warning = if warning.is_empty() { note.to_string() } else { format!("{warning} {note}") };
            }
            ui.set_has_option(true);
            ui.set_option_recode(option.recode_video.is_some());
            ui.set_option_label(option.label.clone().into());
            ui.set_option_detail(option.detail.clone().into());
            ui.set_option_warning(warning.into());
        }
        None => {
            ui.set_has_option(false);
            ui.set_option_recode(false);
            ui.set_option_label(SharedString::new());
            ui.set_option_detail(SharedString::new());
            ui.set_option_warning(SharedString::new());
        }
    }
}

// --------------------------------------------------------- selectores en cascada

fn connect_selectors(ui: &MainWindow, core: &Core, current: &SharedAnalysis, playlist: &SharedPlaylist) {
    let core = core.clone();
    let current = Arc::clone(current);
    let playlist = Arc::clone(playlist);
    let weak = ui.as_weak();
    ui.on_selection_changed(move |level, index| {
        let Some(ui) = weak.upgrade() else { return };
        let (Some(level), Ok(index)) = (Level::from_index(level), usize::try_from(index)) else {
            return;
        };
        if let Some(list) = lock(&playlist).as_mut() {
            match list.editing.and_then(|i| list.custom.get_mut(i)).and_then(Option::as_mut) {
                // Configurando un vídeo: cascada completa, solo para él.
                Some(custom) => {
                    let selection = custom.choices.selection_with(level, index);
                    custom.choices = core.choices(&custom.info, &selection);
                    apply_choices(&ui, &custom.choices, custom.ffmpeg);
                }
                // Configuración general de la lista.
                None => {
                    let selection = list.choices.selection_with(level, index);
                    list.choices = playlist_choices(&selection);
                    apply_playlist(&ui, &list.info, &list.choices);
                }
            }
            return;
        }
        let mut guard = lock(&current);
        let Some(session) = guard.as_mut() else { return };
        // Operación pura y rápida: recalcula qué opciones siguen siendo válidas.
        let selection = session.choices.selection_with(level, index);
        session.choices = core.choices(&session.info, &selection);
        apply_choices(&ui, &session.choices, session.ffmpeg);
    });
}

/// Marcar o desmarcar un idioma de audio de la checklist.
fn connect_languages(ui: &MainWindow, core: &Core, current: &SharedAnalysis, playlist: &SharedPlaylist) {
    let core = core.clone();
    let current = Arc::clone(current);
    let playlist = Arc::clone(playlist);
    let weak = ui.as_weak();
    ui.on_language_toggled(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(index) = usize::try_from(index) else { return };
        if let Some(list) = lock(&playlist).as_mut() {
            if let Some(custom) = list.editing.and_then(|i| list.custom.get_mut(i)).and_then(Option::as_mut) {
                let selection = custom.choices.toggle_language(index);
                custom.choices = core.choices(&custom.info, &selection);
                apply_choices(&ui, &custom.choices, custom.ffmpeg);
            }
            return;
        }
        let mut guard = lock(&current);
        let Some(session) = guard.as_mut() else { return };
        let selection = session.choices.toggle_language(index);
        session.choices = core.choices(&session.info, &selection);
        apply_choices(&ui, &session.choices, session.ffmpeg);
    });
}

// ------------------------------------------------- lista: marcar y configurar vídeos

fn connect_playlist(ui: &MainWindow, core: &Core, playlist: &SharedPlaylist) {
    let weak = ui.as_weak();
    ui.on_playlist_toggled(move |index| {
        let (Some(ui), Ok(index)) = (weak.upgrade(), usize::try_from(index)) else { return };
        change_row(&ui, index, |row| row.checked = !row.checked);
        refresh_playlist_counts(&ui);
    });

    let weak = ui.as_weak();
    ui.on_playlist_mark_all(move |marked| {
        let Some(ui) = weak.upgrade() else { return };
        for index in 0..ui.get_playlist_rows().row_count() {
            change_row(&ui, index, |row| row.checked = marked);
        }
        refresh_playlist_counts(&ui);
    });

    // «Configurar»: se analiza el vídeo (una sola vez) y se abre la cascada completa solo para él.
    let (c, weak, list) = (core.clone(), ui.as_weak(), Arc::clone(playlist));
    ui.on_playlist_configure(move |index| {
        let (Some(ui), Ok(index)) = (weak.upgrade(), usize::try_from(index)) else { return };
        if ui.get_busy() {
            return;
        }
        let url = {
            let mut guard = lock(&list);
            let Some(session) = guard.as_mut() else { return };
            let Some(entry) = session.info.entries.get(index) else { return };
            if let Some(custom) = session.custom.get(index).and_then(Option::as_ref) {
                // Ya analizado: se reabre con lo que había elegido.
                apply_choices(&ui, &custom.choices, custom.ffmpeg);
                ui.set_playlist_edit_title(entry.title.clone().into());
                ui.set_playlist_editing(true);
                session.editing = Some(index);
                return;
            }
            format!("https://www.youtube.com/watch?v={}", entry.id)
        };
        ui.set_busy(true);
        ui.set_error_message(SharedString::new());
        ui.set_status_message("Analizando el vídeo para configurarlo…".into());
        let (done_weak, done_core, done_list) = (weak.clone(), c.clone(), Arc::clone(&list));
        c.analyze(
            url,
            move |result| {
                let _ = done_weak.upgrade_in_event_loop(move |ui| {
                    ui.set_busy(false);
                    let mut guard = lock(&done_list);
                    let Some(session) = guard.as_mut() else { return };
                    match result {
                        Ok(Analyzed::Video(analysis)) if index < session.custom.len() => {
                            let ffmpeg = done_core.refresh_tools().ffmpeg.is_some();
                            // Punto de partida: lo de la configuración general, ya adaptado a este vídeo.
                            let choices = playlist_item_choices(&analysis.info, &session.choices.selection);
                            apply_choices(&ui, &choices, ffmpeg);
                            ui.set_playlist_edit_title(session.info.entries[index].title.clone().into());
                            ui.set_playlist_editing(true);
                            ui.set_status_message(SharedString::new());
                            session.custom[index] = Some(Custom { info: analysis.info, choices, ffmpeg });
                            session.editing = Some(index);
                        }
                        Ok(_) => ui.set_error_message("No se pudo analizar ese vídeo.".into()),
                        Err(message) => {
                            ui.set_status_message(SharedString::new());
                            ui.set_error_message(message.into());
                        }
                    }
                });
            },
            |_| {},
        );
    });

    // «Listo» / «Usar la general»: se vuelve a la lista.
    for reset in [false, true] {
        let (weak, list) = (ui.as_weak(), Arc::clone(playlist));
        let leave = move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut guard = lock(&list);
            let Some(session) = guard.as_mut() else { return };
            if let Some(index) = session.editing.take() {
                if reset {
                    session.custom[index] = None;
                }
                let summary = session
                    .custom
                    .get(index)
                    .and_then(Option::as_ref)
                    .and_then(|c| c.choices.option.as_ref())
                    .map(|o| o.label.clone())
                    .unwrap_or_default();
                // Configurar un vídeo equivale a querer descargarlo: se marca.
                change_row(&ui, index, |row| {
                    row.custom = summary.into();
                    if !reset {
                        row.checked = true;
                    }
                });
            }
            ui.set_playlist_editing(false);
            apply_playlist(&ui, &session.info, &session.choices);
            refresh_playlist_counts(&ui);
        };
        if reset {
            ui.on_playlist_edit_reset(leave);
        } else {
            ui.on_playlist_edit_done(leave);
        }
    }
}

// ---------------------------------------------------------------- descargas

fn connect_download(
    ui: &MainWindow,
    core: &Core,
    current: &SharedAnalysis,
    playlist: &SharedPlaylist,
    pending: &SharedPending,
) {
    // Detener la incorporación de una lista (lo ya añadido a la cola sigue su curso).
    {
        let (core, weak) = (core.clone(), ui.as_weak());
        ui.on_stop_playlist(move || {
            core.cancel_playlist();
            if let Some(ui) = weak.upgrade() {
                ui.set_status_message("Deteniendo la lista…".into());
            }
        });
    }
    // Pulsar «Descargar»: comprueba el nombre y, si ya existe, pregunta antes de seguir.
    {
        let core = core.clone();
        let current = Arc::clone(current);
        let playlist = Arc::clone(playlist);
        let pending = Arc::clone(pending);
        let weak = ui.as_weak();
        ui.on_download_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(list) = lock(&playlist).as_ref() {
                start_playlist(&ui, &core, list);
                return;
            }
            let guard = lock(&current);
            let Some(session) = guard.as_ref() else { return };
            let Some(option) = session.choices.option.as_ref() else { return };
            let dest = PathBuf::from(ui.get_dest_dir().to_string());
            let wanted = ui.get_file_name().to_string();
            match core.check_output(&dest, &wanted, option) {
                Err(message) => ui.set_error_message(message.into()),
                Ok(check) if check.exists => {
                    let ext = &option.output_container;
                    ui.set_conflict_name(format!("{}.{ext}", check.stem).into());
                    ui.set_conflict_alt(format!("{}.{ext}", check.unique_stem).into());
                    *lock(&pending) = Some(Pending { stem: check.stem, unique_stem: check.unique_stem });
                    ui.set_show_conflict(true);
                }
                Ok(check) => start_download(&ui, &core, session, &check.stem, false),
            }
        });
    }
    // Respuesta al diálogo de nombre repetido.
    let core = core.clone();
    let current = Arc::clone(current);
    let pending = Arc::clone(pending);
    let weak = ui.as_weak();
    ui.on_conflict_choice(move |choice| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_show_conflict(false);
        let Some(pending) = lock(&pending).take() else { return };
        let guard = lock(&current);
        let Some(session) = guard.as_ref() else { return };
        match choice {
            0 => start_download(&ui, &core, session, &pending.stem, true),
            1 => start_download(&ui, &core, session, &pending.unique_stem, false),
            _ => ui.set_status_message("Descarga cancelada: no se ha guardado nada.".into()),
        }
    });
}

/// Añade a la cola todos los vídeos de la lista; el avance llega por `show_playlist_progress`.
fn start_playlist(ui: &MainWindow, core: &Core, list: &PlaylistSession) {
    if ui.get_playlist_busy() {
        return;
    }
    let dest = PathBuf::from(ui.get_dest_dir().to_string());
    let weak = ui.as_weak();
    ui.set_error_message(SharedString::new());
    ui.set_playlist_busy(true);
    ui.set_status_message("Añadiendo la lista a la cola…".into());
    // Solo los vídeos marcados; los que tienen configuración propia llevan su opción ya elegida.
    let rows = ui.get_playlist_rows();
    let picks: Vec<PlaylistPick> = list
        .info
        .entries
        .iter()
        .enumerate()
        .filter(|(index, _)| rows.row_data(*index).is_some_and(|r| r.checked))
        .map(|(index, entry)| PlaylistPick {
            index,
            entry: entry.clone(),
            custom: list
                .custom
                .get(index)
                .and_then(Option::as_ref)
                .and_then(|c| c.choices.option.clone().map(|option| (c.info.clone(), option))),
        })
        .collect();
    let started = core.enqueue_playlist(
        &list.info,
        picks,
        &list.choices.selection,
        ui.get_playlist_numbered(),
        &dest,
        move |progress| {
            let _ = weak.upgrade_in_event_loop(move |ui| show_playlist_progress(&ui, &progress));
        },
    );
    if let Err(message) = started {
        ui.set_playlist_busy(false);
        ui.set_status_message(SharedString::new());
        ui.set_error_message(message.into());
    }
}

fn show_playlist_progress(ui: &MainWindow, p: &PlaylistProgress) {
    if p.finished {
        ui.set_playlist_busy(false);
        ui.set_status_message(p.message.clone().into());
    } else {
        let skipped = if p.skipped > 0 { format!(" · {} omitidos", p.skipped) } else { String::new() };
        ui.set_status_message(format!("Lista: {} de {} · {} añadidos{skipped} · {}", p.processed, p.total, p.queued, p.message).into());
    }
}

/// Encola la descarga de la opción elegida con el nombre indicado y lo comunica en pantalla.
fn start_download(ui: &MainWindow, core: &Core, session: &Session, stem: &str, overwrite: bool) {
    let Some(option) = session.choices.option.as_ref() else { return };
    let dest = PathBuf::from(ui.get_dest_dir().to_string());
    match core.enqueue(&session.info, option, &dest, stem, overwrite) {
        Ok(_) => {
            ui.set_error_message(SharedString::new());
            let note = if option.recode_video.is_some() { " Se recodificará al terminar de descargar." } else { "" };
            ui.set_status_message(format!("Descarga añadida a la cola.{note}").into());
        }
        Err(message) => ui.set_error_message(message.into()),
    }
}

// ------------------------------------------------- mostrar archivo en el explorador

fn connect_reveal(ui: &MainWindow, core: &Core) {
    let core = core.clone();
    let weak = ui.as_weak();
    ui.on_reveal_job(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        // Solo se pasa el identificador de la descarga; el núcleo decide qué archivo abrir.
        match u64::try_from(id).map(JobId).map_err(|_| "Descarga no válida.".to_string()).and_then(|id| core.reveal(id)) {
            Ok(()) => ui.set_error_message(SharedString::new()),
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
    let (c, weak) = (core.clone(), ui.as_weak());
    ui.on_pause_job(move |id| {
        if let Err(message) = c.pause(JobId(id as u64)) {
            if let Some(ui) = weak.upgrade() {
                ui.set_error_message(message.into());
            }
        }
    });
    let (c, weak) = (core.clone(), ui.as_weak());
    ui.on_resume_job(move |id| {
        if let Err(message) = c.resume(JobId(id as u64)) {
            if let Some(ui) = weak.upgrade() {
                ui.set_error_message(message.into());
            }
        }
    });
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
        let (hw, updates) = (ui.get_hw_enabled(), ui.get_check_updates());
        if let Err(message) = c.update_settings(|s| {
            s.default_mode = mode;
            s.max_concurrent = max;
            s.hw_enabled = hw;
            s.check_updates = updates;
        }) {
            ui.set_error_message(message.into());
        }
        show_hardware_summary(&ui, &c);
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
        JobState::Processing if s.recoding => (1, format!("Recodificando {percent}%")),
        JobState::Processing => (1, "Procesando".to_string()),
        JobState::Completed => (2, "Completada".to_string()),
        JobState::Failed => (3, "Fallida".to_string()),
        JobState::Cancelled => (4, "Cancelada".to_string()),
        JobState::Paused => (5, format!("En pausa {percent}%")),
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
        JobState::Processing if s.recoding => {
            let engine = s.recode_accel.as_deref().map_or("la CPU".to_string(), |a| a.to_string());
            match s.eta_secs {
                Some(eta) => format!("Recodificando con {engine}… quedan {}", format_eta(eta)),
                None => format!("Recodificando con {engine}…"),
            }
        }
        JobState::Processing => "Combinando vídeo y audio con FFmpeg…".to_string(),
        JobState::Completed => match &s.output_path {
            Some(path) => format!("Guardado en {}. Pulsa la carpeta para mostrarlo.", path.display()),
            None => "Descarga completada.".to_string(),
        },
        JobState::Failed => s.error.clone().unwrap_or_else(|| "La descarga falló.".to_string()),
        JobState::Paused => "En pausa. Pulsa «Reanudar» para continuar desde donde se quedó.".to_string(),
        JobState::Cancelled => "Descarga cancelada. Los archivos parciales (.part) se conservan por si la repites.".to_string(),
    }
}

// ------------------------------------------------ instalador de dependencias

fn dep_item(core: &Core, dep: Dependency) -> DepItem {
    let installed = core.installed(dep);
    let update = installed.then(|| core.update_for(dep)).flatten();
    let status = match (&update, installed) {
        (Some(u), _) => match (&u.installed, &u.latest) {
            (Some(old), Some(new)) => format!("Actualización disponible: {old} → {new}."),
            _ => "Hay una versión más reciente disponible.".to_string(),
        },
        (None, true) => "Instalado.".to_string(),
        (None, false) => "No instalado.".to_string(),
    };
    DepItem {
        name: dep.name().into(),
        status: status.into(),
        installed,
        update: update.is_some(),
        busy: false,
        progress: 0.0,
    }
}

fn show_setup(ui: &MainWindow, core: &Core) {
    let items: Vec<DepItem> = Dependency::ALL.iter().map(|d| dep_item(core, *d)).collect();
    ui.set_deps(ModelRc::from(Rc::new(VecModel::from(items))));
    ui.set_show_setup(true);
}

fn update_dep(ui: &MainWindow, index: usize, change: impl FnOnce(&mut DepItem)) {
    let model = ui.get_deps();
    if let Some(mut item) = model.row_data(index) {
        change(&mut item);
        model.set_row_data(index, item);
    }
}

fn connect_setup(ui: &MainWindow, core: &Core, current: &SharedAnalysis) {
    // Primer arranque: el asistente aparece solo una vez.
    if core.needs_setup() {
        show_setup(ui, core);
    }

    let (c, weak) = (core.clone(), ui.as_weak());
    ui.on_open_setup(move || {
        if let Some(ui) = weak.upgrade() {
            show_setup(&ui, &c);
        }
    });

    let (c, weak, current) = (core.clone(), ui.as_weak(), Arc::clone(current));
    ui.on_install_dependency(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(dep) = usize::try_from(index).ok().and_then(|i| Dependency::ALL.get(i).copied()) else { return };
        let index = index as usize;
        let started = {
            let (phase_weak, done_weak, done_core, done_current) =
                (weak.clone(), weak.clone(), c.clone(), Arc::clone(&current));
            c.install_dependency(
                dep,
                move |phase| {
                    let _ = phase_weak.upgrade_in_event_loop(move |ui| {
                        update_dep(&ui, index, |d| {
                            d.busy = true;
                            match phase {
                                InstallPhase::Downloading(p) => {
                                    d.status = match p {
                                        Some(p) => format!("Descargando… {}%", (p * 100.0) as u32),
                                        None => "Descargando…".to_string(),
                                    }
                                    .into();
                                    d.progress = p.unwrap_or(0.0);
                                }
                                InstallPhase::Verifying => d.status = "Comprobando la suma SHA-256…".into(),
                                InstallPhase::Extracting => d.status = "Extrayendo el paquete…".into(),
                                InstallPhase::Installing => d.status = "Instalando en «tools»…".into(),
                            }
                        });
                    });
                },
                move |result| {
                    let _ = done_weak.upgrade_in_event_loop(move |ui| {
                        let status = done_core.refresh_tools();
                        apply_tool_status(&ui, &status);
                        // El análisis actual puede haber quedado con el aviso de «falta FFmpeg».
                        if let Some(session) = lock(&done_current).as_mut() {
                            session.ffmpeg = status.ffmpeg.is_some();
                            apply_choices(&ui, &session.choices, session.ffmpeg);
                        }
                        let installed = done_core.installed(dep);
                        refresh_update_notice(&ui, &done_core);
                        // Con FFmpeg recién instalado se detecta la GPU (solo la primera vez).
                        if result.is_ok() && dep == Dependency::Ffmpeg {
                            start_hardware_probe(&ui, &done_core, false);
                        }
                        update_dep(&ui, index, |d| {
                            d.busy = false;
                            d.installed = installed;
                            d.update = false;
                            d.progress = 0.0;
                            d.status = match &result {
                                Ok(()) => "Instalado correctamente.".to_string(),
                                Err(message) => message.clone(),
                            }
                            .into();
                        });
                    });
                },
            )
        };
        match started {
            Ok(()) => update_dep(&ui, index, |d| {
                d.busy = true;
                d.status = "Preparando la descarga…".into();
            }),
            Err(message) => update_dep(&ui, index, |d| d.status = message.into()),
        }
    });

    let (c, weak) = (core.clone(), ui.as_weak());
    ui.on_setup_finished(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_show_setup(false);
        if let Err(message) = c.update_settings(|s| s.setup_done = true) {
            ui.set_error_message(message.into());
        }
        apply_tool_status(&ui, &c.refresh_tools());
        start_hardware_probe(&ui, &c, false);
        start_update_check(&ui, &c);
    });
}

// ------------------------------------------------ GPU y actualizaciones

fn show_hardware_summary(ui: &MainWindow, core: &Core) {
    let summary = core.hardware_summary();
    ui.set_hw_summary(summary.clone().into());
    ui.set_recode_engine(summary.into());
}

/// Detecta la GPU en segundo plano. Sin `force`, solo la primera vez (y si hay FFmpeg).
fn start_hardware_probe(ui: &MainWindow, core: &Core, force: bool) {
    let weak = ui.as_weak();
    let done_core = core.clone();
    let result = core.probe_hardware(force, move |hw| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_hw_detecting(false);
            show_hardware_summary(&ui, &done_core);
            let message = if hw.is_empty() {
                "No se detectó una GPU compatible para recodificar: se usará la CPU.".to_string()
            } else {
                format!("Aceleración por GPU detectada. {}", done_core.hardware_summary())
            };
            ui.set_status_message(message.into());
        });
    });
    match result {
        Ok(true) => ui.set_hw_detecting(true),
        Ok(false) => {}
        // Sin FFmpeg no hay nada que detectar todavía: no es un error que mostrar.
        Err(message) if force => ui.set_error_message(message.into()),
        Err(_) => {}
    }
}

fn connect_hardware(ui: &MainWindow, core: &Core) {
    let (c, weak) = (core.clone(), ui.as_weak());
    ui.on_detect_hardware(move || {
        if let Some(ui) = weak.upgrade() {
            start_hardware_probe(&ui, &c, true);
        }
    });
}

/// Aviso de actualizaciones pendientes bajo la cabecera.
fn refresh_update_notice(ui: &MainWindow, core: &Core) {
    let names: Vec<&str> =
        Dependency::ALL.iter().filter(|d| core.update_for(**d).is_some()).map(|d| d.name()).collect();
    let notice = if names.is_empty() {
        String::new()
    } else {
        format!("Hay actualizaciones disponibles: {}.", names.join(" y "))
    };
    ui.set_update_notice(notice.into());
}

fn start_update_check(ui: &MainWindow, core: &Core) {
    let weak = ui.as_weak();
    let done_core = core.clone();
    // Si está desactivado o falla la red, no se muestra nada.
    let _ = core.check_updates(move |_| {
        let _ = weak.upgrade_in_event_loop(move |ui| refresh_update_notice(&ui, &done_core));
    });
}

/// Al abrir: detección de GPU pendiente y búsqueda de actualizaciones (no en el primer arranque,
/// donde primero se instalan las dependencias).
fn start_background_checks(ui: &MainWindow, core: &Core) {
    if core.needs_setup() {
        return;
    }
    start_hardware_probe(ui, core, false);
    start_update_check(ui, core);
}
