use grabador_core::{self as core, Camera, Config, Monitor, Options, PreviewStream, PreviewTarget, Recording, State};
use serde::Serialize;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

mod editor;
mod stream;

type Res<T> = Result<T, String>;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// Solo se abren archivos de la carpeta de grabaciones.
fn checked(path: &str) -> Res<&str> {
    if Path::new(path).starts_with(core::get_config().out_dir) {
        Ok(path)
    } else {
        Err("Ruta fuera de la carpeta de grabaciones".into())
    }
}

fn explorer(arg: String) -> Res<()> {
    Command::new("explorer").raw_arg(arg).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Mantiene la vista previa en vivo mientras no se graba: sigue a la fuente
/// elegida (pantalla, cámara o ambas) y se pausa con la ventana minimizada.
/// Al empezar a grabar suelta la cámara, que solo la puede abrir un proceso.
fn keep_preview(app: AppHandle) {
    let mut stream: Option<PreviewStream> = None;
    let mut cameras: Vec<String> = vec![];
    let mut cameras_at: Option<Instant> = None;
    loop {
        if cameras_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            cameras = core::camera::camera_names().unwrap_or_default();
            cameras_at = Some(Instant::now());
        }
        let minimized = app.get_webview_window("main").is_some_and(|w| w.is_minimized().unwrap_or(false));
        let wanted = (!minimized && !core::status().is_active()).then(|| PreviewTarget::current(&cameras));
        if stream.as_mut().is_some_and(|s| Some(s.target()) != wanted.as_ref() || !s.alive()) {
            stream = None;
        }
        if let (None, Some(target)) = (&stream, wanted) {
            stream = PreviewStream::start(target).ok();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[derive(Serialize)]
struct AppStatus {
    #[serde(flatten)]
    state: State,
    /// Monitor que se está grabando, o el que se grabaría ahora.
    target: u32,
}

#[tauri::command]
fn status() -> AppStatus {
    let state = core::status();
    let target = state.monitor.filter(|_| state.is_active()).unwrap_or_else(core::target_monitor);
    AppStatus { state, target }
}

#[tauri::command]
fn get_config() -> Config {
    core::get_config()
}

#[tauri::command]
fn set_config(config: Config) -> Config {
    core::save_config(&config);
    config
}

#[tauri::command]
fn monitors() -> Vec<Monitor> {
    core::monitors()
}

#[tauri::command]
async fn devices() -> Res<Vec<String>> {
    blocking(core::audio_devices).await
}

/// Cámaras conectadas con el modo en que se grabarían (tarda ~0,5 s: sondea cada una).
#[tauri::command]
async fn cameras() -> Res<Vec<Camera>> {
    blocking(core::camera::cameras).await
}

#[tauri::command]
async fn start() -> Res<State> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    blocking(move || core::start(Options::default(), &exe)).await
}

#[tauri::command]
async fn stop() -> Res<State> {
    blocking(core::stop).await
}

#[tauri::command]
async fn screenshot() -> Res<String> {
    blocking(|| core::screenshot(None)).await
}

/// URL base del stream MJPEG de la vista previa (ver [`stream`]); se le agrega
/// `/screen` o `/camera`.
#[tauri::command]
fn preview_url(url: tauri::State<PreviewUrl>) -> Res<String> {
    url.0.clone().ok_or_else(|| "No se pudo iniciar la vista previa".into())
}

struct PreviewUrl(Option<String>);

#[tauri::command]
fn recordings(limit: usize) -> Vec<Recording> {
    core::list_recordings(limit)
}

#[tauri::command]
fn open_file(path: String) -> Res<()> {
    explorer(format!("\"{}\"", checked(&path)?))
}

#[tauri::command]
fn reveal(path: String) -> Res<()> {
    explorer(format!("/select,\"{}\"", checked(&path)?))
}

#[tauri::command]
fn open_folder() -> Res<()> {
    let dir = core::get_config().out_dir;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    explorer(format!("\"{dir}\""))
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(editor::EditorState::default())
        .setup(|app| {
            let handle = app.handle().clone();
            // Antes de la vista previa: ffmpeg necesita saber a qué puertos mandarla.
            app.manage(PreviewUrl(stream::start().ok()));
            std::thread::spawn(move || keep_preview(handle));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            status, get_config, set_config, monitors, devices, cameras, start, stop, screenshot, preview_url, recordings,
            open_file, reveal, open_folder, editor::open_editor, editor::editor_files, editor::editor_media,
            editor::list_projects, editor::load_project, editor::save_project, editor::save_asset,
            editor::export_video, editor::cancel_export, editor::show_exported, editor::list_looks, editor::look_data
        ])
        .build(tauri::generate_context!())
        .expect("error al iniciar Grabador")
        .run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                stream::stop();
            }
        });
}
