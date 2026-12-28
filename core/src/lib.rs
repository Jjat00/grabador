//! Motor de grabación compartido por la app, la CLI y el servidor MCP.
//!
//! Graba con ffmpeg + ddagrab (Desktop Duplication API) a resolución nativa y
//! codifica por GPU cuando hay. El estado vive en `%LOCALAPPDATA%\tech.jaimeaza.grabador`,
//! así cualquier interfaz ve (y puede detener) una grabación iniciada por otra.

pub mod camera;
mod overlay;
mod preview;

pub use camera::{Camera, CameraMode};
pub use preview::{PreviewStream, PreviewTarget};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, String>;

/// Qué se graba.
pub const SOURCES: [&str; 3] = ["pantalla", "camara", "ambas"];

const NO_WINDOW: u32 = 0x0800_0000;
const DETACHED: u32 = 0x0000_0008 | 0x0000_0200; // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP

/// Argumento con el que los binarios se relanzan como proceso de grabación.
pub const WORKER_ARG: &str = "__worker";

// encoder, argumentos ({q} = calidad), formato de píxel. Orden = preferencia.
const ENCODERS: &[(&str, &[&str], &str)] = &[
    ("h264_nvenc", &["-preset", "p5", "-rc", "vbr", "-cq", "{q}", "-b:v", "0"], "yuv420p"),
    ("h264_qsv", &["-preset", "faster", "-global_quality", "{q}"], "nv12"),
    ("h264_amf", &["-quality", "quality", "-rc", "cqp", "-qp_i", "{q}", "-qp_p", "{q}"], "yuv420p"),
    ("libx264", &["-preset", "veryfast", "-crf", "{q}"], "yuv420p"),
];

// ---------- rutas ----------

fn env_path(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn app_dir() -> PathBuf {
    env_path("LOCALAPPDATA").join("tech.jaimeaza.grabador")
}
fn state_file() -> PathBuf {
    app_dir().join("state.json")
}
fn config_file() -> PathBuf {
    app_dir().join("config.json")
}
fn stop_flag() -> PathBuf {
    app_dir().join("stop.flag")
}
fn log_file() -> PathBuf {
    app_dir().join("ffmpeg.log")
}
/// JPEG de la vista previa de una fuente (pantalla o cámara), durante la
/// grabación o en reposo (ver [`PreviewStream`]).
fn preview_file(recording: bool, camera: bool) -> PathBuf {
    let name = format!("preview{}{}.jpg", if recording { "" } else { "_idle" }, if camera { "_cam" } else { "" });
    app_dir().join(name)
}

// Vista previa: JPEG de 480 px a 30 fps que ffmpeg sobrescribe de forma atómica
// y la app lee en bucle. Barato (480 px), y fluido para encuadrarse con la cámara.
const PREVIEW_FPS: u32 = 30;
const PREVIEW_SCALE: &str = "fps=30,scale=480:-2:flags=fast_bilinear,format=yuvj420p";
const PREVIEW_OUTPUT: [&str; 10] = ["-c:v", "mjpeg", "-q:v", "5", "-f", "image2", "-update", "1", "-atomic_writing", "1"];

// ---------- tipos ----------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub fps: u32,
    /// "maxima" (mejor imagen) o "alta" (archivo más ligero)
    pub quality: String,
    pub monitor: u32,
    /// Grabar el monitor donde está el puntero (ignora `monitor`)
    pub follow_mouse: bool,
    /// Dispositivos de audio dshow (sistema y/o micrófono)
    pub audio: Vec<String>,
    pub out_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// "pantalla", "camara" o "ambas" (dos archivos sincronizados)
    pub source: String,
    /// Nombre DirectShow de la cámara; vacío = la primera conectada
    pub camera: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fps: 60,
            quality: "maxima".into(),
            monitor: 0,
            follow_mouse: true,
            audio: vec![],
            out_dir: env_path("USERPROFILE").join("Videos").join("Grabador").to_string_lossy().into(),
            encoder: None,
            source: "pantalla".into(),
            camera: String::new(),
        }
    }
}

/// Opciones de una grabación; lo que falte se toma de la configuración.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Options {
    pub fps: Option<u32>,
    pub quality: Option<String>,
    pub monitor: Option<u32>,
    pub audio: Option<Vec<String>>,
    pub out_dir: Option<String>,
    pub duration: Option<f64>,
    pub name: Option<String>,
    /// "pantalla", "camara" o "ambas"
    pub source: Option<String>,
    pub camera: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Job {
    fps: u32,
    quality: String,
    /// `None` = no se graba la pantalla
    monitor: Option<u32>,
    camera: Option<(String, CameraMode)>,
    audio: Vec<String>,
    out_dir: String,
    duration: Option<f64>,
    name: String,
    encoder: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct State {
    /// idle | starting | recording | finishing
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_mode: Option<CameraMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_camera_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_size_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_duration_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl State {
    fn idle(last_file: Option<String>, last_error: Option<String>) -> Self {
        Self { status: "idle".into(), last_file, last_error, ..Default::default() }
    }
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "starting" | "recording" | "finishing")
    }
}

/// Una salida de video tal como la ve ddagrab (`output_idx`), en píxeles físicos.
#[derive(Serialize, Clone, Debug)]
pub struct Monitor {
    pub index: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Serialize, Clone, Debug)]
pub struct Recording {
    pub file: String,
    pub size_mb: f64,
    pub modified: String,
}

// ---------- utilidades ----------

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn size_mb(path: &Path) -> f64 {
    fs::metadata(path).map(|m| round1(m.len() as f64 / 1_048_576.0)).unwrap_or(0.0)
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn write_json<T: Serialize>(path: &Path, data: &T) {
    let _ = fs::create_dir_all(app_dir());
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, serde_json::to_vec_pretty(data).unwrap_or_default()).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn hidden(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(NO_WINDOW);
    cmd
}

fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == 259 // STILL_ACTIVE
    }
}

/// Evita que el worker herede stdin/stdout: si heredara el pipe de la terminal o
/// del cliente MCP, éstos esperarían a que terminara la grabación.
fn detach_std_handles() {
    use windows::Win32::Foundation::{SetHandleInformation, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
    use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    unsafe {
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(h) = GetStdHandle(id) {
                if !h.is_invalid() {
                    let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                }
            }
        }
    }
}

pub fn ffmpeg() -> Result<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.push(env_path("LOCALAPPDATA").join("Microsoft").join("WinGet").join("Links"));
    dirs.into_iter()
        .map(|d| d.join("ffmpeg.exe"))
        .find(|p| p.is_file())
        .ok_or_else(|| "No se encontró ffmpeg. Instálalo con: winget install ffmpeg".into())
}

// ---------- monitores ----------

/// Ejecuta `f` con este hilo en modo DPI por monitor, para que Windows dé
/// coordenadas en píxeles físicos (si no, con escala 150% 1920×1200 sale 1280×800).
fn physical_pixels<T>(f: impl FnOnce() -> T) -> T {
    use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let out = f();
        if !prev.is_invalid() {
            SetThreadDpiAwarenessContext(prev);
        }
        out
    }
}

pub fn monitors() -> Vec<Monitor> {
    physical_pixels(dxgi_outputs)
}

fn dxgi_outputs() -> Vec<Monitor> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return vec![] };
        let Ok(adapter) = factory.EnumAdapters1(0) else { return vec![] };
        (0..)
            .map_while(|i| adapter.EnumOutputs(i).ok().and_then(|o| o.GetDesc().ok()).map(|d| (i, d.DesktopCoordinates)))
            .map(|(index, r)| Monitor {
                index,
                x: r.left,
                y: r.top,
                width: (r.right - r.left) as u32,
                height: (r.bottom - r.top) as u32,
            })
            .collect()
    }
}

/// Monitor donde está el puntero del mouse.
pub fn cursor_monitor() -> Option<u32> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT::default();
    physical_pixels(|| unsafe { GetCursorPos(&mut p) }).ok()?;
    monitors()
        .into_iter()
        .find(|m| p.x >= m.x && p.x < m.x + m.width as i32 && p.y >= m.y && p.y < m.y + m.height as i32)
        .map(|m| m.index)
}

/// Monitor a grabar: el del puntero si `follow_mouse`, si no el configurado.
pub fn target_monitor() -> u32 {
    let cfg = get_config();
    if cfg.follow_mouse {
        cursor_monitor().unwrap_or(cfg.monitor)
    } else {
        cfg.monitor
    }
}

// ---------- configuración ----------

pub fn get_config() -> Config {
    read_json(&config_file())
}

pub fn save_config(cfg: &Config) {
    write_json(&config_file(), cfg)
}

/// Prueba los encoders por hardware y cachea el primero que funcione.
pub fn detect_encoder() -> Result<String> {
    let mut cfg = get_config();
    if let Some(enc) = &cfg.encoder {
        return Ok(enc.clone());
    }
    let ff = ffmpeg()?;
    let found = ENCODERS
        .iter()
        .find(|(name, _, pix)| {
            hidden(&ff)
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=1280x720:r=30"])
                .args(["-frames:v", "10", "-pix_fmt", pix, "-c:v", name, "-f", "null", "-"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
        .map_or("libx264", |(name, _, _)| name);
    cfg.encoder = Some(found.into());
    save_config(&cfg);
    Ok(found.into())
}

pub fn audio_devices() -> Result<Vec<String>> {
    camera::device_names("audio")
}

/// Dispositivos de audio para la grabación. Los que no estén conectados
/// (p. ej. el micrófono de una cámara USB desenchufada) se omiten para que
/// la grabación siga sin ellos en vez de fallar.
fn resolve_audio(wanted: Vec<String>) -> Vec<String> {
    match audio_devices() {
        Ok(connected) if !wanted.is_empty() => wanted.into_iter().filter(|d| connected.contains(d)).collect(),
        _ => wanted,
    }
}

fn check_source(source: &str) -> Result<String> {
    let s = source.to_lowercase().replace('á', "a");
    SOURCES
        .contains(&s.as_str())
        .then_some(s)
        .ok_or_else(|| format!("Fuente no válida «{source}»: usa pantalla, camara o ambas"))
}

// ---------- ffmpeg ----------

/// Captura de pantalla como filtro fuente. Va dentro de `-filter_complex` y no
/// como entrada `-f lavfi`: como entrada, ffmpeg la frena para sincronizarla con
/// el audio o la cámara y se pierden cuadros (de 60 a ~8 FPS).
fn screen_source(monitor: u32, fps: u32) -> String {
    format!("{},hwdownload,format=bgra", ddagrab(monitor, fps))
}

/// Pantalla por GPU de punta a punta para Quick Sync: los cuadros de ddagrab
/// (texturas D3D11) se mapean a QSV, que convierte a NV12 y codifica sin pasar
/// por la CPU. La vista previa también se reduce en la GPU y solo se bajan 480 px.
/// Con `hwdownload` + conversión en CPU, en grabaciones largas la pantalla
/// se iba frenando (de 30 a <1 FPS) y arrastraba al audio.
fn screen_graph_qsv(monitor: u32, fps: u32) -> String {
    let h = monitors()
        .into_iter()
        .find(|m| m.index == monitor)
        .map(|m| ((480.0 * m.height as f64 / m.width.max(1) as f64 / 2.0).round() as u32 * 2).max(2))
        .unwrap_or(270);
    format!(
        "{},hwmap=derive_device=qsv,format=qsv,split=2[gs][qs];[gs]scale_qsv=format=nv12[vs];\
         [qs]scale_qsv=w=480:h={h}:format=nv12,hwdownload,format=nv12,fps={PREVIEW_FPS},format=yuvj420p[ps]",
        ddagrab(monitor, fps)
    )
}

fn ddagrab(monitor: u32, fps: u32) -> String {
    format!("ddagrab=output_idx={monitor}:framerate={fps}:draw_mouse=1")
}

/// Corrige el audio con sus marcas de tiempo: si se pierde un trozo, se rellena
/// con silencio en vez de correr todo lo que sigue (eso desincronizaba la voz).
const AUDIO_SYNC: &str = "aresample=async=1000";

/// Color de las cámaras USB (lo que anuncia la Osmo: matriz BT.601, primarios
/// BT.709). Se marca en el archivo para que todos lo interpreten igual.
const CAMERA_COLOR: [&str; 6] = ["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt470bg"];

fn capture_input(monitor: u32, fps: u32) -> Vec<String> {
    vec!["-f".into(), "lavfi".into(), "-i".into(), screen_source(monitor, fps)]
}

impl Job {
    /// La cámara se guarda tal cual la entrega (MJPEG) en vez de recodificarla:
    /// calidad original y casi sin costo, así la pantalla sigue a 60 FPS aunque
    /// se graben las dos. Solo se recodifica si se pide archivo ligero de la cámara sola.
    fn camera_copy(&self) -> bool {
        self.camera.as_ref().is_some_and(|(_, m)| m.format == "mjpeg") && (self.quality != "alta" || self.monitor.is_some())
    }
}

/// FPS para marcas de tiempo constantes: "60.0002" → "60"; "29.97" se respeta.
fn clean_fps(fps: &str) -> String {
    let f: f64 = fps.parse().unwrap_or(30.0);
    if (f - f.round()).abs() < 0.01 { format!("{}", f.round()) } else { fps.to_string() }
}

fn preview_args(label: &str, file: PathBuf, limit: &[String]) -> Vec<String> {
    let mut a = vec!["-map".into(), label.into()];
    a.extend(PREVIEW_OUTPUT.map(String::from));
    a.extend(limit.iter().cloned());
    a.push(file.to_string_lossy().into());
    a
}

/// Una salida por fuente de video (pantalla y/o cámara, cada una a su resolución
/// y FPS nativos) más un JPEG pequeño por fuente que se sobrescribe (preview en
/// vivo). Cada fuente y el audio van en grafos separados, pero el audio se
/// reparte a las dos salidas: si una se atrasa lo frena, por eso lleva búfer
/// grande y se corrige con sus marcas de tiempo ([`AUDIO_SYNC`]).
/// `gpu` = pantalla por Quick Sync sin pasar por la CPU (ver [`screen_graph_qsv`]).
fn build_args(job: &Job, outputs: &[PathBuf], gpu: bool) -> Vec<String> {
    let (_, enc_args, pix) = ENCODERS.iter().find(|(n, _, _)| *n == job.encoder).unwrap_or(&ENCODERS[3]);
    let q = if job.quality == "alta" { "22" } else { "16" };
    let limit: Vec<String> = job.duration.map(|d| vec!["-t".into(), d.to_string()]).unwrap_or_default();
    let copy = job.camera_copy();
    let encode = |fps: &str| -> Vec<String> {
        let mut e = vec!["-c:v".to_string(), job.encoder.clone()];
        e.extend(enc_args.iter().map(|s| s.replace("{q}", q)));
        let gop = (fps.parse::<f64>().unwrap_or(30.0) * 2.0).round() as u32;
        e.extend(["-g".into(), gop.to_string()]);
        e
    };

    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y"].map(String::from).to_vec();
    if let Some((name, mode)) = &job.camera {
        // Si se copia, solo se decodifica para la vista previa: a 1/4 de resolución.
        a.extend(camera::input_args(name, mode, copy));
    }
    let first_audio = job.camera.is_some() as usize;
    for dev in &job.audio {
        // Sin -rtbufsize, dshow usa ~3 MB y bota audio en cuanto ffmpeg se demora un poco.
        a.extend(["-f", "dshow", "-rtbufsize", "64M", "-thread_queue_size", "4096", "-audio_buffer_size", "50", "-i"].map(String::from));
        a.push(format!("audio={dev}"));
    }

    // (argumentos de salida del video, etiqueta de su vista previa, es la cámara)
    let mut videos: Vec<(Vec<String>, &str, bool)> = vec![];
    if let Some(m) = job.monitor {
        let graph = if gpu {
            screen_graph_qsv(m, job.fps)
        } else {
            format!("{},split=2[rs][qs];[rs]format={pix}[vs];[qs]{PREVIEW_SCALE}[ps]", screen_source(m, job.fps))
        };
        a.extend(["-filter_complex".into(), graph]);
        let mut out = vec!["-map".to_string(), "[vs]".into()];
        out.extend(encode(&job.fps.to_string()));
        videos.push((out, "[ps]", false));
    }
    if let Some((_, mode)) = &job.camera {
        let fps = clean_fps(&mode.fps);
        let mut out;
        if copy {
            a.extend(["-filter_complex".into(), format!("[0:v]{PREVIEW_SCALE}[pc]")]);
            out = vec!["-map".into(), "0:v".into(), "-c:v".into(), "copy".into()];
        } else {
            a.extend(["-filter_complex".into(), format!(
                "[0:v]split=2[rc][qc];[rc]format={pix}[vc];[qc]{PREVIEW_SCALE}[pc]"
            )]);
            out = vec!["-map".into(), "[vc]".into()];
            out.extend(encode(&fps));
            // Las cámaras dan marcas de tiempo irregulares: FPS constante para editar sin tirones.
            out.extend(["-fps_mode".into(), "cfr".into(), "-r".into(), fps]);
            out.extend(CAMERA_COLOR.map(String::from));
        }
        videos.push((out, "[pc]", true));
    }

    let n = job.audio.len();
    if n > 0 {
        // Cada entrada se corrige por separado antes de mezclarla.
        let fixed: String = (0..n).map(|i| format!("[{}:a]{AUDIO_SYNC}[s{i}];", first_audio + i)).collect();
        let ins: String = (0..n).map(|i| format!("[s{i}]")).collect();
        let mix = if n == 1 { format!("{fixed}{ins}anull") } else { format!("{fixed}{ins}amix=inputs={n}:normalize=0") };
        let outs: String = (0..videos.len()).map(|k| format!("[a{k}]")).collect();
        a.extend(["-filter_complex".into(), format!("{mix},asplit={}{outs}", videos.len())]);
    }

    for (k, ((out, _, _), file)) in videos.iter().zip(outputs).enumerate() {
        a.extend(out.iter().cloned());
        if n > 0 {
            a.extend(["-map".into(), format!("[a{k}]"), "-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
        }
        a.extend(limit.clone());
        a.push(file.to_string_lossy().into());
    }
    for (_, label, cam) in &videos {
        a.extend(preview_args(label, preview_file(true, *cam), &limit));
    }
    a
}

// ---------- API pública ----------

pub fn status() -> State {
    let mut st: State = read_json(&state_file());
    let t = now();
    let dead = match st.status.as_str() {
        "recording" | "finishing" => !st.pid.is_some_and(pid_alive),
        "starting" => t - st.started_at.unwrap_or(0.0) > 25.0,
        "idle" => false,
        _ => true,
    };
    if dead {
        let err = (!st.status.is_empty()).then(|| "La grabación terminó inesperadamente".to_string());
        st = State::idle(st.last_file.take(), err);
        write_json(&state_file(), &st);
    }
    if st.status == "recording" {
        st.elapsed_seconds = st.started_at.map(|s| round1(t - s));
    }
    st
}

/// Inicia una grabación en segundo plano. `worker_exe` es el binario que se
/// relanza con [`WORKER_ARG`] para vigilar a ffmpeg.
pub fn start(opts: Options, worker_exe: &Path) -> Result<State> {
    if status().is_active() {
        return Err("Ya hay una grabación en curso".into());
    }
    let cfg = get_config();
    let source = check_source(&opts.source.unwrap_or(cfg.source))?;
    let monitor = (source != "camara").then(|| opts.monitor.unwrap_or_else(target_monitor));
    let camera = match source.as_str() {
        "pantalla" => None,
        _ => {
            let name = camera::resolve(&opts.camera.unwrap_or(cfg.camera))?;
            let mode = camera::best_mode(&name)?;
            Some((name, mode))
        }
    };
    let prefix = if source == "camara" { "camara" } else { "grabacion" };
    let job = Job {
        fps: opts.fps.unwrap_or(cfg.fps).clamp(1, 240),
        quality: opts.quality.unwrap_or(cfg.quality),
        monitor,
        camera,
        audio: resolve_audio(opts.audio.unwrap_or(cfg.audio)),
        out_dir: opts.out_dir.unwrap_or(cfg.out_dir),
        duration: opts.duration,
        name: opts.name.unwrap_or_else(|| chrono::Local::now().format(&format!("{prefix}_%Y-%m-%d_%H-%M-%S")).to_string()),
        encoder: detect_encoder()?,
    };
    let _ = fs::remove_file(stop_flag());
    write_json(&state_file(), &State { status: "starting".into(), started_at: Some(now()), ..Default::default() });

    detach_std_handles();
    Command::new(worker_exe)
        .arg(WORKER_ARG)
        .arg(serde_json::to_string(&job).map_err(|e| e.to_string())?)
        .creation_flags(DETACHED | NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("No se pudo lanzar la grabación: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        sleep(Duration::from_millis(250));
        let st = status();
        match st.status.as_str() {
            "recording" if st.elapsed_seconds.unwrap_or(0.0) >= 1.0 => return Ok(st),
            "idle" => return Err(st.last_error.unwrap_or_else(|| "No se pudo iniciar la grabación".into())),
            _ => {}
        }
    }
    Err("La grabación tardó demasiado en iniciar".into())
}

pub fn wait_until_done(timeout: Duration) -> Result<State> {
    let deadline = Instant::now() + timeout;
    loop {
        let st = status();
        if !st.is_active() {
            return match st.last_error {
                Some(e) => Err(e),
                None => Ok(st),
            };
        }
        if Instant::now() > deadline {
            return Err("Tiempo de espera agotado".into());
        }
        sleep(Duration::from_millis(300));
    }
}

/// Detiene la grabación en curso y espera el MP4 final.
pub fn stop() -> Result<State> {
    if !status().is_active() {
        return Err("No hay ninguna grabación en curso".into());
    }
    let _ = fs::create_dir_all(app_dir());
    File::create(stop_flag()).map_err(|e| e.to_string())?;
    wait_until_done(Duration::from_secs(120))
}

/// Graba `seconds` segundos y bloquea hasta tener el archivo.
pub fn record(seconds: f64, mut opts: Options, worker_exe: &Path) -> Result<State> {
    opts.duration = Some(seconds);
    start(opts, worker_exe)?;
    wait_until_done(Duration::from_secs_f64(seconds + 120.0))
}

/// Captura PNG a resolución completa. Devuelve la ruta.
pub fn screenshot(monitor: Option<u32>) -> Result<String> {
    let cfg = get_config();
    let dir = PathBuf::from(&cfg.out_dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(chrono::Local::now().format("captura_%Y-%m-%d_%H-%M-%S.png").to_string());
    let out = hidden(&ffmpeg()?)
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(capture_input(monitor.unwrap_or_else(target_monitor), 10))
        .args(["-frames:v", "1", "-vf", "format=rgb24", "-update", "1"])
        .arg(&path)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() || !path.exists() {
        return Err(format!("No se pudo tomar la captura: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(path.to_string_lossy().into())
}

/// Versión JPEG reducida de una imagen (para mandarla a un agente sin pesar MB).
pub fn preview_jpeg(path: &str, max_width: u32) -> Result<Vec<u8>> {
    let out = hidden(&ffmpeg()?)
        .args(["-hide_banner", "-loglevel", "error", "-i", path])
        .args(["-vf", &format!("scale='min({max_width},iw)':-2"), "-q:v", "4", "-f", "mjpeg", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.stdout.is_empty() {
        return Err("No se pudo generar la vista previa".into());
    }
    Ok(out.stdout)
}

/// Último cuadro de la vista previa de la pantalla (o de la cámara con
/// `camera`): el de la grabación en curso o, si no se graba, el de [`PreviewStream`].
pub fn live_preview(camera: bool) -> Option<Vec<u8>> {
    fs::read(preview_file(status().status == "recording", camera)).ok()
}

pub fn list_recordings(limit: usize) -> Vec<Recording> {
    let Ok(entries) = fs::read_dir(get_config().out_dir) else { return vec![] };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "mp4" || e == "mov" || e == "mkv"))
        .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .take(limit)
        .map(|(m, p)| Recording {
            size_mb: size_mb(&p),
            modified: chrono::DateTime::<chrono::Local>::from(m).format("%Y-%m-%d %H:%M:%S").to_string(),
            file: p.to_string_lossy().into(),
        })
        .collect()
}

// ---------- proceso de grabación ----------

/// Punto de entrada del worker: lanza ffmpeg, lo detiene con limpieza cuando
/// aparece `stop.flag` y convierte el MKV temporal a MP4.
pub fn run_worker(job_json: &str) {
    let job: Job = match serde_json::from_str(job_json) {
        Ok(j) => j,
        Err(e) => return write_json(&state_file(), &State::idle(None, Some(e.to_string()))),
    };
    if let Err(e) = worker(&job) {
        write_json(&state_file(), &State::idle(None, Some(e)));
    }
}

const ABOVE_NORMAL_PRIORITY: u32 = 0x0000_8000; // ABOVE_NORMAL_PRIORITY_CLASS

fn spawn_ffmpeg(ff: &Path, job: &Job, outputs: &[PathBuf], gpu: bool) -> Result<std::process::Child> {
    use std::os::windows::io::AsRawHandle;
    let log = File::create(log_file()).map_err(|e| e.to_string())?;
    let child = hidden(ff)
        .creation_flags(NO_WINDOW | ABOVE_NORMAL_PRIORITY)
        .args(build_args(job, outputs, gpu))
        .stdin(Stdio::piped())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| e.to_string())?;
    full_speed(windows::Win32::Foundation::HANDLE(child.as_raw_handle()));
    Ok(child)
}

/// Saca a ffmpeg del «modo de eficiencia» (EcoQoS) de Windows 11. Como no tiene
/// ventana, Windows lo trata como proceso de fondo y en CPUs híbridas (Intel
/// Core Ultra: núcleos P, E y LP-E) lo manda a los núcleos lentos y le baja la
/// frecuencia: la grabación se va frenando con el tiempo.
fn full_speed(process: windows::Win32::Foundation::HANDLE) {
    use windows::Win32::System::Threading::{
        ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0, // control explícito, apagado = siempre a velocidad completa
    };
    unsafe {
        let _ = SetProcessInformation(
            process,
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of_val(&state) as u32,
        );
    }
}

fn worker(job: &Job) -> Result<()> {
    let ff = ffmpeg()?;
    let dir = PathBuf::from(&job.out_dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // MKV aguanta cortes bruscos; al terminar se pasa a MP4. Pantalla primero.
    let mut outputs = vec![];
    if job.monitor.is_some() {
        outputs.push(dir.join(format!("{}.mkv", job.name)));
    }
    if job.camera.is_some() {
        let suffix = if job.monitor.is_some() { "_camara" } else { "" };
        outputs.push(dir.join(format!("{}{suffix}.mkv", job.name)));
    }
    // Final de cada salida: MP4, salvo la cámara copiada en MJPEG, que va en MOV
    // (el estándar para MJPEG; en MP4 los editores no lo leen bien).
    let copy = job.camera_copy();
    let finals_planned: Vec<(PathBuf, Option<String>)> = outputs
        .iter()
        .enumerate()
        .map(|(i, mkv)| {
            let is_cam = job.camera.is_some() && i == outputs.len() - 1;
            match (&job.camera, is_cam && copy) {
                (Some((_, mode)), true) => (mkv.with_extension("mov"), Some(clean_fps(&mode.fps))),
                _ => (mkv.with_extension("mp4"), None),
            }
        })
        .collect();
    let mp4s: Vec<PathBuf> = finals_planned.iter().map(|(p, _)| p.clone()).collect();

    // La cámara solo la puede abrir un proceso: si la vista previa de la app aún
    // la tiene, ffmpeg falla al instante. Y si venía de otro modo, algunas cámaras
    // mandan cuadros corruptos al principio. En ambos casos se vuelve a abrir.
    // Pantalla por GPU con Quick Sync; si ffmpeg no logra armarla (driver,
    // monitor en otra GPU...), se cae al instante y se vuelve a la ruta por CPU.
    let mut gpu = job.monitor.is_some() && job.encoder == "h264_qsv";
    let mut child = spawn_ffmpeg(&ff, job, &outputs, gpu)?;
    if job.camera.is_some() || gpu {
        for _ in 0..8 {
            sleep(Duration::from_millis(1200));
            let running = child.try_wait().map_err(|e| e.to_string())?.is_none();
            let log = fs::read_to_string(log_file()).unwrap_or_default();
            let corrupt = log.contains("No JPEG data");
            if running && !corrupt {
                break;
            }
            if running {
                let _ = child.kill();
                let _ = child.wait();
            } else if gpu {
                // Sin cámara, cualquier caída al inicio es de la ruta GPU; con cámara
                // puede ser que la vista previa aún la tenga abierta: solo si el error es de la GPU.
                let l = log.to_lowercase();
                if job.camera.is_none() || ["qsv", "hwmap", "d3d11", "hwdownload"].iter().any(|k| l.contains(k)) {
                    gpu = false;
                }
            }
            sleep(Duration::from_millis(500));
            child = spawn_ffmpeg(&ff, job, &outputs, gpu)?;
        }
    }

    let started = now();
    let mut state = State {
        status: "recording".into(),
        pid: Some(std::process::id()), // el worker vive hasta terminar el MP4
        started_at: Some(started),
        file: mp4s.first().map(|p| p.to_string_lossy().into()),
        camera_file: job.camera.as_ref().and(mp4s.last()).map(|p| p.to_string_lossy().into()),
        source: Some(match (job.monitor, &job.camera) {
            (Some(_), Some(_)) => "ambas",
            (None, Some(_)) => "camara",
            _ => "pantalla",
        }.into()),
        monitor: job.monitor,
        camera: job.camera.as_ref().map(|(n, _)| n.clone()),
        camera_mode: job.camera.as_ref().map(|(_, m)| m.clone()),
        fps: Some(job.fps),
        encoder: Some(job.encoder.clone()),
        audio: Some(job.audio.clone()),
        duration: job.duration,
        ..Default::default()
    };
    write_json(&state_file(), &state);
    let border = job.monitor.map(overlay::Overlay::show);

    let mut stop_sent: Option<Instant> = None;
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if stop_sent.is_none() && stop_flag().exists() {
            let _ = fs::remove_file(stop_flag());
            state.status = "finishing".into();
            write_json(&state_file(), &state);
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(b"q").and_then(|_| stdin.flush()); // cierre limpio
            }
            stop_sent = Some(Instant::now());
        }
        if stop_sent.is_some_and(|t| t.elapsed() > Duration::from_secs(15)) {
            let _ = child.kill();
        }
        sleep(Duration::from_millis(200));
    }
    drop(border);
    let _ = fs::remove_file(preview_file(true, false));
    let _ = fs::remove_file(preview_file(true, true));
    let elapsed = round1(now() - started);

    if !outputs.iter().all(|p| fs::metadata(p).is_ok_and(|m| m.len() > 0)) {
        outputs.iter().for_each(|p| {
            let _ = fs::remove_file(p);
        });
        let log = fs::read_to_string(log_file()).unwrap_or_default();
        return Err(format!("ffmpeg falló: {}", log.trim()));
    }

    state.status = "finishing".into();
    write_json(&state_file(), &state);
    let finals: Vec<PathBuf> =
        outputs.iter().zip(&finals_planned).map(|(mkv, (dest, cfr))| remux(&ff, mkv, dest, cfr.as_deref())).collect();

    let main = &finals[0];
    let mut done = State::idle(Some(main.to_string_lossy().into()), None);
    if job.camera.is_some() && finals.len() > 1 {
        done.last_camera_file = finals.last().map(|p| p.to_string_lossy().into());
    }
    done.last_size_mb = Some(round1(finals.iter().map(|p| size_mb(p)).sum()));
    done.last_duration_seconds = Some(elapsed);
    write_json(&state_file(), &done);
    Ok(())
}

/// Marcas de tiempo de la cámara alineadas a la rejilla de `fps`: cada cuadro va
/// al casillero más cercano a su hora real (quita el temblor de la cámara) y
/// nunca antes que el anterior. Si se pierden cuadros queda el hueco, así la
/// imagen no se adelanta al audio como pasaba con `N/fps` fijo.
fn camera_setts(fps: &str) -> String {
    // Las comas van escapadas: -bsf separa filtros con comas.
    format!("setts=ts=max(round((PTS-STARTPTS)*TB*{fps})/(TB*{fps})\\,if(eq(N\\,0)\\,0\\,PREV_OUTPTS+1/(TB*{fps})))")
}

/// MKV → MP4/MOV sin recodificar. Con `cfr_fps`, alinea las marcas de tiempo de
/// la cámara (ver [`camera_setts`]). Si falla, el MKV sigue siendo válido.
fn remux(ff: &Path, mkv: &Path, dest: &Path, cfr_fps: Option<&str>) -> PathBuf {
    let mut cmd = hidden(ff);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(mkv).args(["-c", "copy"]);
    let mut flags = "+faststart";
    if let Some(fps) = cfr_fps {
        cmd.args(["-bsf:v", &camera_setts(fps)]);
        // Sin esto el MOV dice primarios y gamma «unknown» y cada editor o
        // reproductor adivina distinto: colores y contraste distintos a los de la cámara.
        cmd.args(CAMERA_COLOR).args(["-color_range", "pc"]);
        flags = "+faststart+write_colr";
    }
    let ok = cmd.args(["-movflags", flags]).arg(dest).status().is_ok_and(|s| s.success());
    if ok {
        let _ = fs::remove_file(mkv);
        dest.to_path_buf()
    } else {
        mkv.to_path_buf()
    }
}
