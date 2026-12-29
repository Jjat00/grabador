//! Ventana del editor y sus comandos. La edición vive en ui/editor.js; aquí se
//! preparan los archivos, se guardan los proyectos y se exporta.

use crate::{blocking, explorer, Res};
use grabador_core::looks::{self, LookInfo};
use grabador_core::{self as core, editor, editor::ExportJob, editor::Media};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::ipc::{Channel, InvokeBody, Request, Response};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

#[derive(Default)]
pub struct EditorState {
    /// Archivos que debe abrir la ventana al cargar.
    open: Mutex<Vec<String>>,
    exporting: AtomicBool,
    cancel: Arc<AtomicBool>,
    /// Último video exportado: se puede abrir aunque esté fuera de la carpeta.
    exported: Mutex<Option<String>>,
}

/// Una grabación completa: la pantalla y, si la hay, su cámara. Un video ya
/// exportado (`_editado`) lleva a la grabación de la que salió, si sigue ahí.
fn recording_files(path: &str) -> Vec<String> {
    let p = Path::new(path);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let find = |name: String| ["mp4", "mov", "mkv"].iter().map(|e| p.with_file_name(format!("{name}.{e}"))).find(|f| f.is_file());
    let base = match stem.strip_suffix("_editado") {
        Some(original) if find(original.into()).is_some() => original,
        _ => stem.strip_suffix("_camara").unwrap_or(&stem),
    };
    let files: Vec<String> = [find(base.to_string()), find(format!("{base}_camara"))]
        .into_iter()
        .flatten()
        .map(|f| f.to_string_lossy().into())
        .collect();
    if files.is_empty() { vec![path.into()] } else { files }
}

/// Abre el editor con una grabación (o vacío). Si ya está abierto, se la pasa.
#[tauri::command]
pub async fn open_editor(app: AppHandle, state: State<'_, EditorState>, path: Option<String>) -> Res<()> {
    let files = path.map(|p| recording_files(&p)).unwrap_or_default();
    if let Some(w) = app.get_webview_window("editor") {
        let _ = w.unminimize();
        let _ = w.set_focus();
        return if files.is_empty() { Ok(()) } else { w.emit("abrir", files).map_err(|e| e.to_string()) };
    }
    *state.open.lock().unwrap() = files;
    let window = WebviewWindowBuilder::new(&app, "editor", WebviewUrl::App("editor.html".into()))
        .title("Grabador · Editor")
        .inner_size(1280.0, 800.0)
        .min_inner_size(960.0, 600.0)
        .center()
        .decorations(false)
        .background_color(tauri::window::Color(10, 10, 10, 255))
        .build()
        .map_err(|e| e.to_string())?;
    // La vista previa de la grabadora usa la cámara y la GPU: se pausa minimizada.
    let main = app.get_webview_window("main");
    if let Some(m) = &main {
        let _ = m.minimize();
    }
    let app = app.clone();
    window.on_window_event(move |e| {
        if let tauri::WindowEvent::Destroyed = e {
            app.state::<EditorState>().cancel.store(true, Ordering::Relaxed);
            if let Some(m) = &main {
                let _ = m.unminimize();
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub fn editor_files(state: State<EditorState>) -> Vec<String> {
    std::mem::take(&mut *state.open.lock().unwrap())
}

/// Analiza un archivo y deja que la ventana lo reproduzca.
#[tauri::command]
pub async fn editor_media(app: AppHandle, path: String, progress: Channel<f64>) -> Res<Media> {
    let media = blocking(move || {
        editor::prepare(&path, &mut |p| {
            let _ = progress.send(p);
        })
    })
    .await?;
    let scope = app.asset_protocol_scope();
    for file in [Some(&media.proxy), media.thumbs.as_ref()].into_iter().flatten() {
        scope.allow_file(file).map_err(|e| e.to_string())?;
    }
    Ok(media)
}

/// Filtros disponibles: los incluidos y los de `Videos/LUTs`.
#[tauri::command]
pub async fn list_looks() -> Res<Vec<LookInfo>> {
    blocking(|| Ok(looks::list())).await
}

/// Tabla de un filtro para la GPU: el tamaño y luego los valores, todo en f32.
#[tauri::command]
pub async fn look_data(id: String) -> Res<Response> {
    let lut = blocking(move || looks::load(&id)).await?;
    let mut bytes = (lut.size as f32).to_le_bytes().to_vec();
    bytes.extend(lut.data.iter().flatten().flat_map(|v| v.to_le_bytes()));
    Ok(Response::new(bytes))
}

// ---------- proyectos ----------

#[derive(Serialize)]
pub struct ProjectInfo {
    name: String,
    modified: u64,
}

fn projects_dir() -> PathBuf {
    core::app_dir().join("proyectos")
}

/// El nombre viene de la interfaz: sin rutas ni caracteres que Windows no acepta.
fn project_file(name: &str) -> Res<PathBuf> {
    if name.trim().is_empty() || name.starts_with('.') || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
        return Err(format!("Nombre de proyecto no válido: {name}"));
    }
    Ok(projects_dir().join(format!("{name}.json")))
}

#[tauri::command]
pub fn list_projects() -> Vec<ProjectInfo> {
    let mut list: Vec<ProjectInfo> = fs::read_dir(projects_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
            Some(ProjectInfo { name: e.path().file_stem()?.to_string_lossy().into(), modified })
        })
        .collect();
    list.sort_by_key(|p| std::cmp::Reverse(p.modified));
    list
}

#[tauri::command]
pub fn load_project(name: String) -> Res<Option<String>> {
    let file = project_file(&name)?;
    if !file.is_file() {
        return Ok(None);
    }
    fs::read_to_string(file).map(Some).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn save_project(name: String, json: String) -> Res<()> {
    let file = project_file(&name)?;
    fs::create_dir_all(projects_dir()).map_err(|e| e.to_string())?;
    let tmp = file.with_extension("tmp");
    fs::write(&tmp, json).and_then(|_| fs::rename(&tmp, &file)).map_err(|e| format!("No se pudo guardar el proyecto: {e}"))
}

// ---------- exportar ----------

fn assets_dir() -> PathBuf {
    std::env::temp_dir().join("grabador-editor")
}

/// Guarda un PNG hecho por la ventana (textos, máscaras) y devuelve su ruta.
#[tauri::command]
pub fn save_asset(request: Request) -> Res<String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let InvokeBody::Raw(data) = request.body() else { return Err("Se esperaba una imagen".into()) };
    fs::create_dir_all(assets_dir()).map_err(|e| e.to_string())?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let file = assets_dir().join(format!("{stamp}-{}.png", NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::write(&file, data).map_err(|e| e.to_string())?;
    Ok(file.to_string_lossy().into())
}

#[tauri::command]
pub async fn export_video(state: State<'_, EditorState>, job: ExportJob, progress: Channel<f64>) -> Res<()> {
    if state.exporting.swap(true, Ordering::Relaxed) {
        return Err("Ya se está exportando un video".into());
    }
    state.cancel.store(false, Ordering::Relaxed);
    let cancel = state.cancel.clone();
    let output = job.output.clone();
    let result = blocking(move || {
        let r = editor::export(&job, &cancel, &|p| {
            let _ = progress.send(p);
        });
        let _ = fs::remove_dir_all(assets_dir());
        r
    })
    .await;
    state.exporting.store(false, Ordering::Relaxed);
    if result.is_ok() {
        *state.exported.lock().unwrap() = Some(output);
    }
    result
}

#[tauri::command]
pub fn cancel_export(state: State<EditorState>) {
    state.cancel.store(true, Ordering::Relaxed);
}

/// Muestra el último video exportado en su carpeta, o lo reproduce.
#[tauri::command]
pub fn show_exported(state: State<EditorState>, play: bool) -> Res<()> {
    let file = state.exported.lock().unwrap().clone().ok_or("Aún no se ha exportado nada")?;
    explorer(if play { format!("\"{file}\"") } else { format!("/select,\"{file}\"") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_whole_recording() {
        let dir = std::env::temp_dir().join("grabador-prueba-archivos");
        fs::create_dir_all(&dir).unwrap();
        for f in ["a.mp4", "a_camara.mov", "a_editado.mp4", "b_editado.mp4"] {
            fs::write(dir.join(f), "").unwrap();
        }
        let names = |f: &str| {
            let files = recording_files(&dir.join(f).to_string_lossy());
            files.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        for f in ["a.mp4", "a_camara.mov", "a_editado.mp4"] {
            assert_eq!(names(f), ["a.mp4", "a_camara.mov"], "{f}");
        }
        assert_eq!(names("b_editado.mp4"), ["b_editado.mp4"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn project_names_stay_in_their_folder() {
        assert!(project_file("grabacion_2026-12-28").is_ok());
        for bad in ["", "..", "../x", "a\\b", "c:x"] {
            assert!(project_file(bad).is_err(), "{bad}");
        }
    }
}
