//! Cámaras DirectShow (webcams, cámaras USB como la Osmo, cámaras virtuales).
//!
//! Se graban en el modo de mayor resolución que anuncie la cámara (a igual
//! resolución, el de más FPS). Los modos que ffmpeg no sabe decodificar
//! (p. ej. H.265 por dshow) se ignoran.

use crate::{ffmpeg, hidden, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CameraMode {
    pub width: u32,
    pub height: u32,
    /// Tal como lo anuncia la cámara ("30", "29.97"...).
    pub fps: String,
    /// "mjpeg" o un formato sin comprimir ("yuyv422", "nv12"...).
    pub format: String,
}

impl CameraMode {
    fn compressed(&self) -> bool {
        self.format == "mjpeg"
    }
    pub fn fps_f64(&self) -> f64 {
        self.fps.parse().unwrap_or(30.0)
    }
    fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Camera {
    pub name: String,
    /// Modo con el que se grabaría (máxima resolución). `None` si no se pudo leer.
    pub best: Option<CameraMode>,
}

fn list_devices() -> Result<String> {
    let out = hidden(&ffmpeg()?)
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .output()
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Nombres DirectShow de los dispositivos de un tipo ("video" o "audio").
pub(crate) fn device_names(kind: &str) -> Result<Vec<String>> {
    let suffix = format!("({kind})");
    Ok(list_devices()?
        .lines()
        .filter(|l| l.ends_with(&suffix))
        .filter_map(|l| l.split('"').nth(1).map(String::from))
        .collect())
}

pub fn camera_names() -> Result<Vec<String>> {
    device_names("video")
}

/// Modos que anuncia la cámara, sin repetidos.
pub fn modes(name: &str) -> Result<Vec<CameraMode>> {
    let out = hidden(&ffmpeg()?)
        .args(["-hide_banner", "-list_options", "true", "-f", "dshow", "-i"])
        .arg(format!("video={name}"))
        .output()
        .map_err(|e| e.to_string())?;
    let mut list: Vec<CameraMode> = Vec::new();
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        if let Some(m) = parse_mode(line) {
            if !list.contains(&m) {
                list.push(m);
            }
        }
    }
    Ok(list)
}

// "  vcodec=mjpeg  min s=1920x1080 fps=24 max s=3840x2160 fps=30 (pc, ...)"
fn parse_mode(line: &str) -> Option<CameraMode> {
    let line = line.split(']').next_back()?.trim();
    let format = line
        .strip_prefix("vcodec=")
        .or_else(|| line.strip_prefix("pixel_format="))?
        .split_whitespace()
        .next()?
        .to_string();
    let max = line.split("max s=").nth(1)?;
    let mut parts = max.split_whitespace();
    let (w, h) = parts.next()?.split_once('x')?;
    let fps = parts.next()?.strip_prefix("fps=")?.to_string();
    Some(CameraMode { width: w.parse().ok()?, height: h.parse().ok()?, fps, format })
}

/// Máxima resolución; a igualdad, más FPS; luego, sin comprimir.
pub fn best_mode(name: &str) -> Result<CameraMode> {
    modes(name)?
        .into_iter()
        .max_by(|a, b| {
            (a.pixels(), a.fps_f64(), !a.compressed())
                .partial_cmp(&(b.pixels(), b.fps_f64(), !b.compressed()))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .ok_or_else(|| format!("No se pudieron leer los modos de la cámara «{name}»"))
}

/// Todas las cámaras con su mejor modo (se sondean en paralelo).
pub fn cameras() -> Result<Vec<Camera>> {
    let names = camera_names()?;
    let handles: Vec<_> = names
        .into_iter()
        .map(|name| std::thread::spawn(move || Camera { best: best_mode(&name).ok(), name }))
        .collect();
    Ok(handles.into_iter().filter_map(|h| h.join().ok()).collect())
}

/// Cámara pedida (o la primera si `wanted` está vacío), validada contra las conectadas.
pub fn resolve(wanted: &str) -> Result<String> {
    let names = camera_names()?;
    if wanted.is_empty() {
        return names.into_iter().next().ok_or_else(|| "No hay cámaras conectadas".into());
    }
    names
        .iter()
        .find(|n| n.eq_ignore_ascii_case(wanted))
        .cloned()
        .ok_or_else(|| format!("No se encontró la cámara «{wanted}». Conectadas: {}", names.join(", ")))
}

/// Argumentos de entrada de ffmpeg. `preview` decodifica el MJPEG a 1/4 de
/// resolución: la vista previa abre la cámara en el mismo modo que la grabación
/// (cambiar de modo seguido corrompe cuadros en cámaras como la Osmo) sin
/// gastar CPU en decodificar 4K.
pub(crate) fn input_args(name: &str, mode: &CameraMode, preview: bool) -> Vec<String> {
    let mut a: Vec<String> = ["-f", "dshow", "-rtbufsize", "1024M", "-thread_queue_size", "1024"].map(String::from).to_vec();
    a.extend(["-video_size".into(), format!("{}x{}", mode.width, mode.height), "-framerate".into(), mode.fps.clone()]);
    a.extend([if mode.compressed() { "-vcodec" } else { "-pixel_format" }.into(), mode.format.clone()]);
    if preview && mode.compressed() {
        // Un solo hilo: repartir cuadros entre hilos agrega un cuadro de retraso
        // por hilo, y uno solo a 1/4 de resolución da ~57 fps, de sobra para 30.
        let lowres = if mode.width >= 2560 { "2" } else if mode.width >= 1920 { "1" } else { "0" };
        a.extend(["-lowres", lowres, "-threads", "1"].map(String::from));
    }
    a.extend(["-i".into(), format!("video={name}")]);
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dshow_lines() {
        let m = parse_mode("[in#0 @ 0000024a7f821200]   vcodec=mjpeg  min s=1920x1080 fps=24 max s=3840x2160 fps=30 (pc, bt470bg/bt709/unknown, center)").unwrap();
        assert_eq!(m, CameraMode { width: 3840, height: 2160, fps: "30".into(), format: "mjpeg".into() });
        let m = parse_mode("[in#0 @ 0]   pixel_format=nv12  min s=640x480 fps=30 max s=640x480 fps=30").unwrap();
        assert_eq!(m.format, "nv12");
        assert!(parse_mode("[in#0 @ 0]   unknown compression type 0x35363248  min s=1920x1080 fps=24 max s=1920x1080 fps=30").is_none());
    }
}
