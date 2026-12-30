//! Motor de grabación compartido por la app, la CLI y el servidor MCP.
//!
//! Graba con ffmpeg + ddagrab (Desktop Duplication API) a resolución nativa y
//! codifica por GPU cuando hay. El estado vive en `%LOCALAPPDATA%\tech.jaimeaza.grabador`,
//! así cualquier interfaz ve (y puede detener) una grabación iniciada por otra.

pub mod camera;
pub mod editor;
pub mod looks;
mod mov;
mod overlay;
mod preview;
pub mod vertical;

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
    // Sin retener cuadros (async_depth/bf): si el archivo va >100 ms detrás de la
    // vista previa, ffmpeg frena la captura y llega todo a tirones.
    ("h264_qsv", &["-preset", "faster", "-global_quality", "{q}", "-async_depth", "1", "-bf", "0"], "nv12"),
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
fn log_file(part: Part) -> PathBuf {
    app_dir().join(match part {
        Part::Screen => "ffmpeg.log",
        Part::Camera => "ffmpeg_camara.log",
        Part::Audio => "ffmpeg_audio.log",
    })
}
/// JPEG de la vista previa de una fuente (pantalla o cámara), durante la
/// grabación o en reposo (ver [`PreviewStream`]).
fn preview_file(recording: bool, camera: bool) -> PathBuf {
    let name = format!("preview{}{}.jpg", if recording { "" } else { "_idle" }, if camera { "_cam" } else { "" });
    app_dir().join(name)
}

// Vista previa: JPEG de hasta 1280 px a 30 fps (la cámara, 960), para verla bien
// con la app maximizada.
// Si la app está abierta (dejó sus puertos en `preview_ports.json`), ffmpeg le manda
// cada cuadro por UDP local, sin archivos. Con un archivo que
// ffmpeg reemplazaba y la app leía, Windows hacía fallar el reemplazo mientras la
// app lo tenía abierto y se perdía la mitad de los cuadros (10-15 fps).
// Sin app, se escribe el archivo (lo lee [`live_preview`]).
const PREVIEW_FPS: u32 = 30;
const PREVIEW_SCALE: &str = "fps=30,scale=w='min(1280,iw)':h=-2:flags=fast_bilinear,format=yuvj420p";
/// La de la cámara pierde además unos píxeles a los lados (8 de 960 en la Osmo): así,
/// si la imagen es vertical, las barras terminan justo en el borde de un bloque JPEG
/// de 16 px y se quitan sin recodificar (ver [`vertical`]).
const CAMERA_PREVIEW_SCALE: &str = "fps=30,scale=w='min(1280,iw)':h=-2:flags=fast_bilinear,format=yuvj420p,\
    crop=w='iw-4*max(0,trunc(mod((iw-ih*9/16)/2,16)/2+0.5))':h=ih";
const PREVIEW_CODEC: [&str; 4] = ["-c:v", "mjpeg", "-q:v", "5"];

fn ports_file() -> PathBuf {
    app_dir().join("preview_ports.json")
}

/// Puertos UDP (en 127.0.0.1) donde la app recibe la vista previa.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default)]
#[serde(default)]
pub struct PreviewPorts {
    pub screen: u16,
    pub camera: u16,
}

/// La app anuncia sus puertos; las grabaciones y vistas previas que empiecen
/// después mandan ahí sus cuadros.
pub fn set_preview_ports(ports: PreviewPorts) {
    write_json(&ports_file(), &ports)
}

fn preview_port(camera: bool) -> Option<u16> {
    let p: PreviewPorts = read_json(&ports_file());
    Some(if camera { p.camera } else { p.screen }).filter(|&port| port != 0)
}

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
    /// Filtro de color de la cámara (ver [`looks`]); vacío = ninguno
    pub look: String,
    /// Intensidad del filtro, 0-1
    pub look_strength: f64,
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
            look: String::new(),
            look_strength: 1.0,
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
    /// Queda anotado en el video de la cámara; no cambia la imagen.
    look: Option<looks::Look>,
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
    tool("ffmpeg")
}

/// Un programa de ffmpeg ("ffmpeg" o "ffprobe").
fn tool(name: &str) -> Result<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.push(env_path("LOCALAPPDATA").join("Microsoft").join("WinGet").join("Links"));
    dirs.into_iter()
        .map(|d| d.join(format!("{name}.exe")))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("No se encontró {name}. Instálalo con: winget install ffmpeg"))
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
    let chosen = cfg.follow_mouse.then(cursor_monitor).flatten().unwrap_or(cfg.monitor);
    connected(chosen, &monitors())
}

/// El monitor elegido o, si está desconectado, el principal (el que está en 0, 0).
fn connected(chosen: u32, monitors: &[Monitor]) -> u32 {
    if monitors.is_empty() || monitors.iter().any(|m| m.index == chosen) {
        return chosen;
    }
    monitors.iter().find(|m| (m.x, m.y) == (0, 0)).unwrap_or(&monitors[0]).index
}

// ---------- configuración ----------

pub fn get_config() -> Config {
    read_json(&config_file())
}

pub fn save_config(cfg: &Config) {
    write_json(&config_file(), cfg)
}

/// Prueba los encoders por hardware y cachea el primero que funcione.
/// Argumentos de un codificador con calidad `q` (menor = mejor) y su formato de píxel.
fn encoder_args(encoder: &str, q: u32) -> (Vec<String>, &'static str) {
    let (name, args, pix) = ENCODERS.iter().find(|(n, _, _)| *n == encoder).unwrap_or(&ENCODERS[3]);
    let mut a = vec!["-c:v".to_string(), name.to_string()];
    a.extend(args.iter().map(|s| s.replace("{q}", &q.to_string())));
    (a, pix)
}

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

/// `scale_qsv` convierte la pantalla a BT.709 en rango limitado, pero deja la
/// etiqueta del RGB de origen (rango completo): los reproductores que le hacen
/// caso mostraban grises en vez de negros.
const SCREEN_COLOR: &str = "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709";

/// Pantalla por GPU de punta a punta para Quick Sync: los cuadros de ddagrab
/// (texturas D3D11) se mapean a QSV, que convierte a NV12 y codifica sin pasar
/// por la CPU. La vista previa también se reduce en la GPU y solo se bajan 1280 px.
/// Con `hwdownload` + conversión en CPU, en grabaciones largas la pantalla
/// se iba frenando (de 30 a <1 FPS) y arrastraba al audio.
fn screen_graph_qsv(monitor: u32, fps: u32, clock: &Clock) -> String {
    let (w, h) = monitors()
        .into_iter()
        .find(|m| m.index == monitor)
        .map(|m| {
            let w = m.width.clamp(2, 1280) / 2 * 2;
            (w, ((w as f64 * m.height as f64 / m.width.max(1) as f64 / 2.0).round() as u32 * 2).max(2))
        })
        .unwrap_or((1280, 720));
    format!(
        "{},{},hwmap=derive_device=qsv,format=qsv,split=2[gs][qs];[gs]scale_qsv=format=nv12,{SCREEN_COLOR}[vs];\
         [qs]scale_qsv=w={w}:h={h}:format=nv12,hwdownload,format=nv12,{SCREEN_COLOR},fps={PREVIEW_FPS},format=yuvj420p[ps]",
        ddagrab(monitor, fps),
        clock.screen_setpts(fps)
    )
}

fn ddagrab(monitor: u32, fps: u32) -> String {
    format!("ddagrab=output_idx={monitor}:framerate={fps}:draw_mouse=1")
}

/// Corrige el audio con sus marcas de tiempo: si se pierde un trozo, se rellena
/// con silencio en vez de correr todo lo que sigue (eso desincronizaba la voz).
/// `first_pts=0`: silencio desde el cero común hasta que abre el micrófono.
const AUDIO_SYNC: &str = "aresample=async=1000:first_pts=0";

/// Cero común de una grabación, leído justo antes de lanzar ffmpeg.
///
/// La cámara, el micrófono y la pantalla abren uno tras otro. Por defecto ffmpeg
/// pone en cero cada fuente por separado, así que la voz quedaba corrida lo que
/// tardaba en abrir el micrófono (~0,6 s). Con `-copyts` y este cero, todas las
/// marcas de tiempo son «segundos desde el lanzamiento», aunque cada fuente se
/// grabe en su propio proceso (ver [`Part`]).
#[derive(Clone, Copy, Debug)]
struct Clock {
    /// Reloj de DirectShow (`timeGetTime`), en segundos.
    dshow: f64,
    /// Hora Unix del mismo instante, para la pantalla (`RTCTIME` en ffmpeg).
    epoch: f64,
}

impl Clock {
    fn now() -> Self {
        Self { dshow: unsafe { windows::Win32::Media::timeGetTime() } as f64 / 1000.0, epoch: now() }
    }
    /// Va antes del `-i` de cada dispositivo de audio.
    fn input_offset(&self, device: &str) -> [String; 2] {
        ["-itsoffset".into(), format!("-{:.3}", self.dshow + latency(device, true))]
    }
    /// Va antes del `-i` de la cámara: marca cada cuadro con la hora en que llega.
    /// Las marcas propias no sirven: la DJI Osmo manda ~29,97 fps marcados como
    /// 30 exactos y no refleja los cuadros perdidos, y la imagen se iba corriendo
    /// respecto a la voz (0,8 s en 8 minutos). El micrófono sí marca bien.
    fn arrival_offset(&self, device: &str) -> [String; 4] {
        ["-use_wallclock_as_timestamps", "1", "-itsoffset", &format!("-{:.3}", self.epoch + latency(device, false))].map(String::from)
    }
    /// ddagrab cuenta desde su primer cuadro: se le suma la hora de ese cuadro.
    /// `fps` va después: al correr el inicio, el redondeo se comía cuadros sueltos.
    fn screen_setpts(&self, fps: u32) -> String {
        format!("setpts='PTS+(if(eq(N,0),st(0,RTCTIME/1000000-{:.3}),0)*0+ld(0))/TB',fps={fps}", self.epoch)
    }
}

/// Lo que tarda un dispositivo en entregar lo que capta (s): se resta para que la
/// pantalla, la imagen y la voz coincidan. Medido en la DJI Osmo Pocket por USB:
/// la imagen, con destellos en la pantalla; la voz sale 0,43 s después que la
/// imagen (con palmadas y con pitidos y destellos, en una docena de aperturas; dos
/// días antes, con los labios, había dado 0,23). Los demás dispositivos no se conocen.
fn latency(device: &str, audio: bool) -> f64 {
    match (device.to_lowercase().contains("osmo"), audio) {
        (true, false) => 0.13,
        (true, true) => 0.13 + 0.43,
        _ => 0.0,
    }
}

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

/// Salida de la vista previa de una fuente: por UDP a la app o, sin app, a archivo.
fn preview_args(label: &str, recording: bool, camera: bool) -> Vec<String> {
    let mut a = vec!["-map".into(), label.into()];
    a.extend(PREVIEW_CODEC.map(String::from));
    a.extend(["-fps_mode", "passthrough"].map(String::from));
    match preview_port(camera) {
        // flush_packets: cada JPEG sale completo en cuanto está (en varios datagramas si pasa de 64 KB). Si nadie escucha,
        // los datagramas se pierden sin error y la grabación sigue igual.
        Some(port) => {
            a.extend(["-f", "mjpeg", "-flush_packets", "1"].map(String::from));
            a.push(format!("udp://127.0.0.1:{port}?pkt_size=65507"));
        }
        None => {
            a.extend(["-f", "image2", "-update", "1", "-atomic_writing", "1"].map(String::from));
            a.push(preview_file(recording, camera).to_string_lossy().into());
        }
    }
    a
}

/// Cada fuente se graba en su propio ffmpeg y se unen al final ([`remux`]).
///
/// En un solo proceso, ffmpeg (7+) mantiene todas las salidas a la par: pausa la
/// fuente que va >100 ms adelante hasta que la más atrasada la alcance. Con
/// relojes y retrasos distintos eso daba tirones, y pantalla y audio perdidos.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    Screen,
    Camera,
    Audio,
}

/// Argumentos de ffmpeg para grabar una fuente en `output`; las de video sacan
/// además su vista previa. `gpu` = pantalla por Quick Sync sin pasar por la CPU
/// (ver [`screen_graph_qsv`]).
fn build_args(job: &Job, part: Part, output: &Path, gpu: bool, clock: &Clock) -> Vec<String> {
    let (_, enc_args, pix) = ENCODERS.iter().find(|(n, _, _)| *n == job.encoder).unwrap_or(&ENCODERS[3]);
    let q = if job.quality == "alta" { "22" } else { "16" };
    let encode = |fps: &str| -> Vec<String> {
        let mut e = vec!["-c:v".to_string(), job.encoder.clone()];
        e.extend(enc_args.iter().map(|s| s.replace("{q}", q)));
        let gop = (fps.parse::<f64>().unwrap_or(30.0) * 2.0).round() as u32;
        e.extend(["-g".into(), gop.to_string()]);
        e
    };
    let file: String = output.to_string_lossy().into();
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-copyts"].map(String::from).to_vec();

    match part {
        Part::Screen => {
            let m = job.monitor.unwrap_or(0);
            let graph = if gpu {
                screen_graph_qsv(m, job.fps, clock)
            } else {
                format!(
                    "{},{},split=2[rs][qs];[rs]format={pix}[vs];[qs]{PREVIEW_SCALE}[ps]",
                    screen_source(m, job.fps),
                    clock.screen_setpts(job.fps)
                )
            };
            a.extend(["-filter_complex".into(), graph, "-map".into(), "[vs]".into()]);
            a.extend(encode(&job.fps.to_string()));
            a.push(file);
            a.extend(preview_args("[ps]", true, false));
        }
        Part::Camera => {
            let Some((name, mode)) = &job.camera else { return a };
            let copy = job.camera_copy();
            // Si se copia, solo se decodifica para la vista previa, a menor resolución.
            a.extend(clock.arrival_offset(name));
            a.extend(camera::input_args(name, mode, copy));
            if copy {
                a.extend(["-filter_complex".into(), format!("[0:v]{CAMERA_PREVIEW_SCALE}[pc]")]);
                a.extend(["-map", "0:v", "-c:v", "copy"].map(String::from));
            } else {
                // Las cámaras dan marcas de tiempo irregulares: FPS constante para editar sin tirones.
                let fps = clean_fps(&mode.fps);
                a.extend(["-filter_complex".into(), format!(
                    "[0:v]split=2[rc][qc];[rc]select='gte(n,{WARM_UP_FRAMES})',setpts='({})/TB',fps={fps},format={pix}[vc];[qc]{CAMERA_PREVIEW_SCALE}[pc]",
                    steady_time(&fps)
                )]);
                a.extend(["-map".into(), "[vc]".into()]);
                a.extend(encode(&fps));
                a.extend(CAMERA_COLOR.map(String::from));
            }
            a.push(file);
            a.extend(preview_args("[pc]", true, true));
        }
        Part::Audio => {
            for dev in &job.audio {
                // Sin -rtbufsize, dshow usa ~3 MB y bota audio en cuanto ffmpeg se demora un poco.
                a.extend(clock.input_offset(dev));
                a.extend(["-f", "dshow", "-rtbufsize", "64M", "-thread_queue_size", "4096", "-audio_buffer_size", "50", "-i"].map(String::from));
                a.push(format!("audio={dev}"));
            }
            // Cada entrada se corrige por separado antes de mezclarla.
            let n = job.audio.len();
            let fixed: String = (0..n).map(|i| format!("[{i}:a]{AUDIO_SYNC}[s{i}];")).collect();
            let ins: String = (0..n).map(|i| format!("[s{i}]")).collect();
            let mix = if n == 1 { "anull".to_string() } else { format!("amix=inputs={n}:normalize=0") };
            a.extend(["-filter_complex".into(), format!("{fixed}{ins}{mix}[a]")]);
            // Sin comprimir: al final se corta con exactitud y se codifica una vez ([`encode_audio`]).
            a.extend(["-map", "[a]", "-c:a", "pcm_s16le"].map(String::from));
            a.push(file);
        }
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
        look: (camera.is_some() && !cfg.look.is_empty()).then(|| looks::Look { id: cfg.look, strength: cfg.look_strength }),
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
    // Una grabación larga en 4K pesa muchos GB y tarda minutos en guardarse.
    wait_until_done(Duration::from_secs(1800))
}

/// Graba `seconds` segundos y bloquea hasta tener el archivo.
pub fn record(seconds: f64, mut opts: Options, worker_exe: &Path) -> Result<State> {
    opts.duration = Some(seconds);
    start(opts, worker_exe)?;
    wait_until_done(Duration::from_secs_f64(seconds + 1800.0))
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
/// Solo hay archivo cuando la app no está abierta (si no, va por UDP a la app).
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

/// Un ffmpeg grabando una fuente. Si se suelta sin terminar, se cierra: un error
/// a medio arranque no deja a otro ffmpeg grabando solo.
struct Recorder {
    part: Part,
    child: std::process::Child,
}

impl Recorder {
    fn spawn(ff: &Path, job: &Job, part: Part, output: &Path, gpu: bool, clock: &Clock) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        let log = File::create(log_file(part)).map_err(|e| e.to_string())?;
        let child = hidden(ff)
            .creation_flags(NO_WINDOW | ABOVE_NORMAL_PRIORITY)
            .args(build_args(job, part, output, gpu, clock))
            .stdin(Stdio::piped())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map_err(|e| e.to_string())?;
        full_speed(windows::Win32::Foundation::HANDLE(child.as_raw_handle()));
        Ok(Self { part, child })
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Cierre limpio: ffmpeg termina de escribir el archivo.
    fn quit(&mut self) {
        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = stdin.write_all(b"q").and_then(|_| stdin.flush());
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(log_file(self.part)).unwrap_or_default()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.running() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// La cámara solo la puede abrir un proceso: si la vista previa de la app aún
/// la tiene, ffmpeg falla al instante. Y si venía de otro modo, algunas cámaras
/// mandan cuadros corruptos al principio. En ambos casos se vuelve a abrir.
/// También puede abrir bien y no mandar nada (la Osmo, si se traba su USB): mejor
/// avisar que «grabar» una toma vacía.
fn open_camera(ff: &Path, job: &Job, output: &Path, clock: &Clock) -> Result<Recorder> {
    let mut log = String::new();
    let mut silent = 0;
    for _ in 0..8 {
        let mut cam = Recorder::spawn(ff, job, Part::Camera, output, false, clock)?;
        sleep(Duration::from_millis(1200));
        log = cam.log();
        if cam.running() && !log.contains("No JPEG data") {
            // Recodificando, el archivo puede tardar en crecer aunque lleguen cuadros.
            if !job.camera_copy() || wait_for_data(output, Duration::from_secs(4)) {
                return Ok(cam);
            }
            silent += 1;
            if silent == 2 {
                return Err("La cámara está conectada pero no manda imagen. Desconéctala, vuelve a conectarla y graba de nuevo".into());
            }
        }
        drop(cam);
        sleep(Duration::from_millis(500));
    }
    Err(format!("No se pudo abrir la cámara: {}", log.trim()))
}

fn wait_for_data(file: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !fs::metadata(file).is_ok_and(|m| m.len() > 0) {
        if Instant::now() > deadline {
            return false;
        }
        sleep(Duration::from_millis(100));
    }
    true
}

/// Pantalla por GPU con Quick Sync; si ffmpeg no logra armarla (driver, monitor
/// en otra GPU...), se cae al instante y se vuelve a la ruta por CPU.
fn open_screen(ff: &Path, job: &Job, output: &Path, clock: &Clock) -> Result<Recorder> {
    if job.encoder == "h264_qsv" {
        let mut screen = Recorder::spawn(ff, job, Part::Screen, output, true, clock)?;
        sleep(Duration::from_millis(1200));
        if screen.running() {
            return Ok(screen);
        }
    }
    Recorder::spawn(ff, job, Part::Screen, output, false, clock)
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

/// Abre todas las fuentes: los videos (en el orden en que abren) y el audio.
fn open_all(ff: &Path, job: &Job, outputs: &[PathBuf], audio_file: &Path, clock: &Clock) -> Result<(Vec<Recorder>, Option<Recorder>)> {
    let mut audio = match job.audio.is_empty() {
        true => None,
        false => Some(Recorder::spawn(ff, job, Part::Audio, audio_file, false, clock)?),
    };
    let mut videos = vec![];
    if job.camera.is_some() {
        videos.push(open_camera(ff, job, &outputs[outputs.len() - 1], clock)?);
    }
    if job.monitor.is_some() {
        videos.push(open_screen(ff, job, &outputs[0], clock)?);
    }
    if let Some(a) = audio.as_mut() {
        if !a.running() {
            return Err(format!("No se pudo grabar el audio: {}", a.log().trim()));
        }
    }
    Ok((videos, audio))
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

    // Todas las fuentes comparten el reloj. La pantalla abre al final: su primer
    // cuadro es el inicio de los archivos, y para entonces ya hay cámara y audio.
    let clock = Clock::now();
    let audio_file = dir.join(format!("{}_audio.mka", job.name));
    let opened = open_all(&ff, job, &outputs, &audio_file, &clock);
    if opened.is_err() {
        // No se alcanzó a grabar nada útil: que no queden archivos a medias.
        outputs.iter().chain([&audio_file]).for_each(|p| {
            let _ = fs::remove_file(p);
        });
    }
    let (mut videos, mut audio) = opened?;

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

    // Con duración, se graba de más (ffmpeg tarda en abrir las fuentes) y el
    // sobrante se recorta al final.
    let began = Instant::now();
    let limit = job.duration.map(|d| Duration::from_secs_f64(d.max(0.0) + 3.0));
    let mut stop_sent: Option<Instant> = None;
    let mut audio_lost = false;
    loop {
        let alive = videos.iter_mut().map(Recorder::running).filter(|&r| r).count();
        let audio_alive = audio.as_mut().is_some_and(Recorder::running);
        if alive == 0 && !audio_alive {
            break;
        }
        // Si se desconecta el micrófono, el video sigue; si se cae un video, se cierra todo.
        audio_lost |= stop_sent.is_none() && audio.is_some() && !audio_alive;
        let ended = alive < videos.len() || stop_flag().exists() || limit.is_some_and(|l| began.elapsed() >= l);
        if stop_sent.is_none() && ended {
            let _ = fs::remove_file(stop_flag());
            state.status = "finishing".into();
            write_json(&state_file(), &state);
            videos.iter_mut().for_each(Recorder::quit);
            // La voz llega más tarde que la imagen ([`latency`]): que no se corte el final.
            sleep(Duration::from_millis(650));
            audio.iter_mut().for_each(Recorder::quit);
            stop_sent = Some(Instant::now());
        }
        if stop_sent.is_some_and(|t| t.elapsed() > Duration::from_secs(15)) {
            videos.iter_mut().chain(audio.as_mut()).for_each(|r| {
                let _ = r.child.kill();
            });
        }
        sleep(Duration::from_millis(200));
    }
    drop(border);
    let _ = fs::remove_file(preview_file(true, false));
    let _ = fs::remove_file(preview_file(true, true));
    let elapsed = round1(job.duration.unwrap_or(now() - started));

    // Lo que se alcanzó a grabar no se borra: queda en la carpeta aunque falte algo.
    if !outputs.iter().all(|p| fs::metadata(p).is_ok_and(|m| m.len() > 0)) {
        let logs: Vec<String> = videos.iter().map(|v| v.log().trim().to_string()).collect();
        return Err(format!("ffmpeg falló: {}", logs.join(" ").trim()));
    }
    let audio_file = Some(audio_file).filter(|p| fs::metadata(p).is_ok_and(|m| m.len() > 0));

    state.status = "finishing".into();
    write_json(&state_file(), &state);
    // Los dos archivos empiezan en el mismo instante: el primer cuadro de la
    // pantalla (la última en abrir) o, sin ella, el primero de la cámara.
    let mut start = first_video_pts(&ff, &outputs[0]);
    if job.monitor.is_none() && job.camera_copy() {
        start = start.map(|t| t + WARM_UP);
    }
    // Si el audio falla, el video se guarda igual y el audio queda suelto.
    let (cut_audio, audio_error) = match audio_file.as_ref().map(|a| encode_audio(&ff, a, start, job.duration)).transpose() {
        Ok(a) => (a, None),
        Err(e) => (None, Some(e)),
    };
    let finals: Vec<PathBuf> = outputs
        .iter()
        .zip(&finals_planned)
        .enumerate()
        .map(|(i, (mkv, (dest, cfr)))| {
            let look = job.look.as_ref().filter(|_| i == outputs.len() - 1); // la cámara va al final
            remux(&ff, mkv, cut_audio.as_deref(), dest, cfr.as_deref(), start, job.duration, look)
        })
        .collect();
    // Con la cámara en vertical, el archivo queda vertical, sin las barras negras.
    // Si algo falla queda el video completo, con ellas.
    if let Some(cam) = job.camera.as_ref().and(finals.last()) {
        let _ = vertical::crop_video(cam, &job.encoder);
    }
    // El audio suelto solo sobra si quedó dentro de todos los archivos finales.
    if let Some(a) = &cut_audio {
        let _ = fs::remove_file(a);
    }
    if let Some(a) = audio_file.filter(|_| cut_audio.is_some() && finals.iter().zip(&mp4s).all(|(f, planned)| f == planned)) {
        let _ = fs::remove_file(a);
    }

    let main = &finals[0];
    let lost = audio_lost.then(|| "El micrófono se desconectó: la grabación se guardó, pero el audio está cortado".to_string());
    let mut done = State::idle(Some(main.to_string_lossy().into()), audio_error.or(lost));
    if job.camera.is_some() && finals.len() > 1 {
        done.last_camera_file = finals.last().map(|p| p.to_string_lossy().into());
    }
    done.last_size_mb = Some(round1(finals.iter().map(|p| size_mb(p)).sum()));
    done.last_duration_seconds = Some(elapsed);
    write_json(&state_file(), &done);
    Ok(())
}

/// Lo primero que manda la cámara no se usa (s). Mientras ffmpeg la abre se juntan
/// unos 7 cuadros y llegan de golpe: su hora queda ~0,23 s tarde, y como los tiempos
/// se corrigen de a poco, la voz iba cambiando de sitio durante ~20 s. No se pierde
/// nada: es de antes de avisar que ya se está grabando. Con pantalla no hace falta,
/// porque abre después y es la que marca el inicio.
const WARM_UP: f64 = 1.0;
/// Lo mismo, al recodificar.
const WARM_UP_FRAMES: u32 = 30;

/// Hora de llegada de cada cuadro sin su temblor, en segundos (expresión de
/// ffmpeg, para `setts` o `setpts`). Avanza al ritmo medido de la cámara (`ld(1)`)
/// y se acerca de a poco a la hora real (`ld(0)`): un atasco pasajero no se nota,
/// pero ni la deriva ni los cuadros perdidos se acumulan. Si se aparta >0,5 s, salta.
fn steady_time(fps: &str) -> String {
    format!(
        "if(eq(N,0),st(1,1/{fps});st(2,PTS*TB);st(0,PTS*TB),\
         st(1,ld(1)+0.02*(min(PTS*TB-ld(2),0.2)-ld(1)));st(2,PTS*TB);st(0,ld(0)+ld(1));\
         st(0,if(gt(abs(ld(2)-ld(0)),0.5),ld(2),ld(0)+0.05*(ld(2)-ld(0)))))"
    )
}

/// Marcas de tiempo de la cámara alineadas a la rejilla de `fps`: cada cuadro va
/// al casillero más cercano a su hora ([`steady_time`]) y nunca antes que el
/// anterior. Si se pierden cuadros queda el hueco, así la imagen no se adelanta.
fn camera_setts(fps: &str) -> String {
    let ts = format!("max(round(({})*{fps})/(TB*{fps}),if(eq(N,0),0,PREV_OUTPTS+1/(TB*{fps})))", steady_time(fps));
    // Las comas van escapadas: -bsf separa filtros con comas.
    format!("setts=ts={}", ts.replace(',', r"\,").replace(';', r"\;"))
}

/// Marca de tiempo (s) del primer cuadro de video, en el reloj común de la grabación.
fn first_video_pts(ff: &Path, mkv: &Path) -> Option<f64> {
    let out = hidden(ff)
        .args(["-hide_banner", "-loglevel", "error", "-copyts", "-i"])
        .arg(mkv)
        .args(["-map", "0:v", "-c", "copy", "-frames:v", "1", "-f", "framecrc", "-"])
        .output()
        .ok()?;
    parse_first_pts(&String::from_utf8_lossy(&out.stdout))
}

// "#tb 0: 1/1000" ... "0,  dts,  pts,  duración,  tamaño, crc"
fn parse_first_pts(framecrc: &str) -> Option<f64> {
    let (num, den) = framecrc.lines().find_map(|l| l.strip_prefix("#tb 0:"))?.trim().split_once('/')?;
    let pts: f64 = framecrc.lines().find(|l| !l.starts_with('#'))?.split(',').nth(2)?.trim().parse().ok()?;
    Some(pts * num.parse::<f64>().ok()? / den.parse::<f64>().ok()?)
}

/// Audio final (AAC) cortado justo en `start`. Se decodifica para cortar: copiando
/// AAC queda hasta ~1 s anterior al corte, oculto con una lista de edición que
/// algunos editores ignoran, y la voz saldría corrida.
fn encode_audio(ff: &Path, mka: &Path, start: Option<f64>, duration: Option<f64>) -> Result<PathBuf> {
    let dest = mka.with_extension("m4a");
    let mut cmd = hidden(ff);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if let Some(t) = start {
        cmd.args(["-seek_timestamp", "1", "-ss", &format!("{t:.3}")]);
    }
    cmd.arg("-i").arg(mka).args(["-c:a", "aac", "-b:a", "192k"]);
    if let Some(d) = duration {
        cmd.args(["-t", &d.to_string()]);
    }
    let ok = cmd.arg(&dest).status().is_ok_and(|s| s.success());
    ok.then_some(dest).ok_or_else(|| format!("No se pudo procesar el audio; quedó sin unir en {}", mka.display()))
}

/// Une video (MKV) y audio ya cortado ([`encode_audio`]) en un MP4/MOV sin recodificar. Con `cfr_fps`, alinea las marcas de tiempo de
/// la cámara (ver [`camera_setts`]). Si falla, el MKV sigue siendo válido.
/// `start` (reloj común de la grabación) pasa a ser el cero del archivo final.
#[allow(clippy::too_many_arguments)]
fn remux(
    ff: &Path,
    mkv: &Path,
    audio: Option<&Path>,
    dest: &Path,
    cfr_fps: Option<&str>,
    start: Option<f64>,
    duration: Option<f64>,
    look: Option<&looks::Look>,
) -> PathBuf {
    let mut cmd = hidden(ff);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if let Some(t) = start {
        cmd.args(["-seek_timestamp", "1", "-ss", &format!("{t:.3}")]);
    }
    cmd.arg("-i").arg(mkv);
    if let Some(a) = audio {
        cmd.arg("-i").arg(a);
    }
    cmd.args(["-map", "0:v"]);
    if audio.is_some() {
        cmd.args(["-map", "1:a"]);
    }
    cmd.args(["-c", "copy"]);
    if let Some(d) = duration {
        cmd.args(["-t", &d.to_string()]);
    }
    if let Some(look) = look {
        cmd.args(["-metadata", &format!("comment={}", look.to_tag())]);
    }
    let mut flags = "+faststart";
    if let Some(fps) = cfr_fps {
        cmd.args(["-bsf:v", &camera_setts(fps)]);
        // Sin esto el MOV dice primarios y gamma «unknown» y cada editor o
        // reproductor adivina distinto: colores y contraste distintos a los de la cámara.
        cmd.args(CAMERA_COLOR).args(["-color_range", "pc"]);
        // Sin faststart: reescribiría entero un archivo de varios GB al guardar.
        flags = "+write_colr";
    }
    let ok = cmd.args(["-movflags", flags]).arg(dest).status().is_ok_and(|s| s.success());
    if ok {
        let _ = fs::remove_file(mkv);
        dest.to_path_buf()
    } else {
        mkv.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unplugged_monitor_falls_back_to_the_main_one() {
        let m = |index, x| Monitor { index, x, y: 0, width: 1920, height: 1080 };
        assert_eq!(connected(1, &[m(0, 0)]), 0);
        assert_eq!(connected(2, &[m(0, -1920), m(1, 0)]), 1);
        assert_eq!(connected(1, &[m(0, 0), m(1, 1920)]), 1);
    }

    #[test]
    fn osmo_voice_is_compensated() {
        let c = Clock { dshow: 10.0, epoch: 100.0 };
        assert_eq!(c.input_offset("Capture Input terminal (OsmoPocket4)")[1], "-10.560");
        assert_eq!(c.input_offset("Micrófono (CS202)")[1], "-10.000");
        assert_eq!(c.arrival_offset("OsmoPocket4")[3], "-100.130");
    }

    #[test]
    fn parses_first_pts() {
        let out = "#software: Lavf\n#tb 0: 1/1000\n#media_type 0: video\n0,       2149,       2149,       33,   300000, 0xabc\n";
        assert_eq!(parse_first_pts(out), Some(2.149));
        assert_eq!(parse_first_pts(""), None);
    }
}
