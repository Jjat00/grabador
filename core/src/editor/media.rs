//! Archivos del editor: qué son, y lo que la vista previa necesita de cada uno
//! (copia ligera, forma de onda y miniaturas). Se guarda en caché.

use super::{run_ffmpeg, strings, FIX_LABEL};
use crate::{app_dir, detect_encoder, encoder_args, ffmpeg, hidden, tool, Result};
use crate::looks::Look;
use serde::{Deserialize, Serialize};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Picos de audio por segundo: para dibujar la onda y encontrar silencios.
const PEAKS_PER_SECOND: usize = 50;
const PEAK_RATE: usize = 8000;
/// Lado mayor de la copia ligera.
const PROXY_SIZE: u32 = 1280;
const THUMB_HEIGHT: u32 = 60;
const MAX_THUMBS: f64 = 120.0;
/// La caché que no se usa en este tiempo se borra sola.
const CACHE_DAYS: u64 = 30;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Media {
    pub path: String,
    /// "video", "audio" o "image".
    pub kind: String,
    pub duration: f64,
    /// Tamaño como se ve (ya girado, si el archivo lo pide).
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
    /// Lo que reproduce la vista previa: el original o una copia ligera.
    pub proxy: String,
    /// Tira de miniaturas, una cada `thumb_step` segundos.
    pub thumbs: Option<String>,
    pub thumb_step: f64,
    /// Volumen máximo (0-255) de cada 1/50 s.
    pub peaks: Vec<u8>,
    pub codec: String,
    /// Pantalla grabada por una versión anterior: en rango limitado pero con la
    /// etiqueta de rango completo (ver `SCREEN_COLOR` en lib.rs).
    pub mislabeled: bool,
    /// Filtro elegido al grabar.
    pub look: Option<Look>,
    #[serde(skip)]
    pix_fmt: String,
    #[serde(skip)]
    rotated: bool,
    #[serde(skip)]
    full_range: bool,
}

/// Analiza un archivo y deja listo lo que usa la vista previa. La primera vez
/// tarda (un video 4K, ~1/5 de su duración); después sale de la caché.
/// `progress` va de 0 a 1.
pub fn prepare(path: &str, progress: &mut dyn FnMut(f64)) -> Result<Media> {
    let dir = cache_dir(Path::new(path))?;
    let index = dir.join("media.json");
    if let Some(m) = read_cached(&index) {
        let _ = fs::write(&index, serde_json::to_vec(&m).unwrap_or_default()); // renueva la fecha
        return Ok(m);
    }
    purge_cache();
    let mut m = probe(path)?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    m.proxy = path.into();
    match m.kind.as_str() {
        "video" => {
            if !plays_in_webview(&m) {
                m.proxy = make_proxy(&m, &dir, progress)?.to_string_lossy().into();
            }
            m.thumb_step = (m.duration / MAX_THUMBS).max(1.0);
            m.thumbs = make_thumbs(&m, &dir);
        }
        "audio" if !["mp3", "wav", "m4a", "aac", "ogg", "flac"].contains(&extension(path).as_str()) => {
            let out = dir.join("proxy.m4a");
            convert(&["-i", path, "-vn", "-c:a", "aac", "-b:a", "160k"], &out, m.duration, progress)?;
            m.proxy = out.to_string_lossy().into();
        }
        _ => {}
    }
    if m.has_audio {
        m.peaks = peaks(path)?;
    }
    fs::write(&index, serde_json::to_vec(&m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    Ok(m)
}

fn read_cached(index: &Path) -> Option<Media> {
    let m: Media = serde_json::from_slice(&fs::read(index).ok()?).ok()?;
    Path::new(&m.proxy).is_file().then_some(m)
}

fn cache_root() -> PathBuf {
    app_dir().join("editor")
}

/// Carpeta de caché del archivo: cambia si el archivo cambia.
fn cache_dir(path: &Path) -> Result<PathBuf> {
    let meta = fs::metadata(path).map_err(|_| format!("No se encontró {}", path.display()))?;
    let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    let mut h = DefaultHasher::new();
    (path, meta.len(), modified.as_millis()).hash(&mut h);
    Ok(cache_root().join(format!("{:016x}", h.finish())))
}

fn purge_cache() {
    let Ok(entries) = fs::read_dir(cache_root()) else { return };
    for dir in entries.flatten().map(|e| e.path()) {
        let used = fs::metadata(dir.join("media.json")).and_then(|m| m.modified());
        let old = used.is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d > Duration::from_secs(CACHE_DAYS * 86400)));
        if old {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn extension(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Lo que WebView2 reproduce con soltura: H.264 de 8 bits, hasta 1080p.
fn plays_in_webview(m: &Media) -> bool {
    m.codec == "h264"
        && ["yuv420p", "yuvj420p"].contains(&m.pix_fmt.as_str())
        && m.width.max(m.height) <= 1920
        && ["mp4", "m4v", "mov"].contains(&extension(&m.path).as_str())
}

fn probe(path: &str) -> Result<Media> {
    let out = hidden(&tool("ffprobe")?)
        .args(["-v", "error", "-of", "json", "-show_entries"])
        .arg("format=duration:format_tags=comment:stream=codec_type,codec_name,pix_fmt,color_range,color_space,width,height,avg_frame_rate,duration:stream_disposition=attached_pic:stream_side_data=rotation")
        .arg(path)
        .output()
        .map_err(|e| e.to_string())?;
    let json = serde_json::from_slice(&out.stdout).map_err(|_| format!("No se pudo leer {path}"))?;
    parse_probe(path, &json).ok_or_else(|| format!("{path} no tiene video ni audio"))
}

fn parse_probe(path: &str, json: &serde_json::Value) -> Option<Media> {
    let streams = json["streams"].as_array()?;
    let of = |kind: &str| {
        // La carátula de un MP3 no cuenta como video.
        streams.iter().find(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1)
    };
    let number = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
    let mut m = Media {
        path: path.into(),
        has_audio: of("audio").is_some(),
        duration: number(&json["format"]["duration"]).unwrap_or(0.0),
        look: json["format"]["tags"]["comment"].as_str().and_then(Look::from_tag),
        ..Default::default()
    };
    let Some(v) = of("video") else {
        m.kind = "audio".into();
        return m.has_audio.then_some(m);
    };
    m.codec = v["codec_name"].as_str().unwrap_or("").into();
    m.pix_fmt = v["pix_fmt"].as_str().unwrap_or("").into();
    m.mislabeled = v["color_space"] == "gbr" && m.pix_fmt.starts_with("yuv");
    m.full_range = v["color_range"] == "pc" && !m.mislabeled;
    m.width = v["width"].as_u64()? as u32;
    m.height = v["height"].as_u64()? as u32;
    let rotation = v["side_data_list"].as_array().and_then(|l| l.iter().find_map(|d| d["rotation"].as_f64())).unwrap_or(0.0);
    m.rotated = rotation != 0.0;
    if rotation.abs() as u32 % 180 == 90 {
        std::mem::swap(&mut m.width, &mut m.height);
    }
    m.kind = "video".into();
    if ["png", "jpg", "jpeg", "webp", "bmp"].contains(&extension(path).as_str()) {
        m.kind = "image".into();
        m.duration = 0.0;
        m.has_audio = false;
        return Some(m);
    }
    m.duration = number(&v["duration"]).unwrap_or(m.duration);
    let (num, den) = v["avg_frame_rate"].as_str()?.split_once('/')?;
    m.fps = num.parse::<f64>().ok()? / den.parse::<f64>().ok()?.max(1.0);
    Some(m)
}

/// ffmpeg a un archivo temporal que toma su nombre al terminar: si se corta, la
/// caché no queda con un archivo a medias.
fn convert(args: &[&str], out: &Path, duration: f64, progress: &mut dyn FnMut(f64)) -> Result<()> {
    let tmp = out.with_extension(format!("tmp.{}", out.extension().unwrap_or_default().to_string_lossy()));
    let mut args = strings(args);
    args.push(tmp.to_string_lossy().into());
    run_ffmpeg(&args, &AtomicBool::new(false), &mut |s| progress((s / duration.max(0.1)).min(1.0)))?;
    fs::rename(tmp, out).map_err(|e| e.to_string())
}

/// Copia en H.264 de 1280 px con fotogramas clave cada medio segundo (para saltar
/// rápido). El audio va igual: los tiempos coinciden con los del original.
fn make_proxy(m: &Media, dir: &Path, progress: &mut dyn FnMut(f64)) -> Result<PathBuf> {
    let out = dir.join("proxy.mp4");
    let scale = (PROXY_SIZE as f64 / m.width.max(m.height) as f64).min(1.0);
    let even = |n: u32| ((n as f64 * scale / 2.0).round() as u32 * 2).max(2);
    let (w, h) = (even(m.width), even(m.height));
    let fps = if (1.0..=60.5).contains(&m.fps) { m.fps } else { 30.0 };
    let (rate, gop) = (format!("{fps:.3}"), ((fps / 2.0).round() as u32).max(1).to_string());
    let tail = ["-fps_mode", "cfr", "-r", &rate, "-g", &gop, "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"];
    let encoder = detect_encoder()?;

    // Intel: todo en la GPU, ~3 veces más rápido. No gira los videos de celular.
    if encoder == "h264_qsv" && !m.rotated {
        let vf = format!("scale_qsv=w={w}:h={h}:format=nv12");
        let mut args = vec!["-hwaccel", "qsv", "-hwaccel_output_format", "qsv"];
        let decoder = format!("{}_qsv", m.codec);
        if ["mjpeg", "h264", "hevc", "vp9", "av1"].contains(&m.codec.as_str()) {
            args.extend(["-c:v", &decoder]);
        }
        if m.mislabeled {
            args.extend(FIX_LABEL);
        }
        args.extend(["-i", &m.path, "-map", "0:v:0", "-map", "0:a:0?", "-vf", &vf, "-c:v", "h264_qsv", "-preset", "veryfast", "-global_quality", "26"]);
        args.extend(tail);
        if m.full_range {
            // La GPU no convierte el rango y lo anota mal: se vería con más contraste.
            args.extend(["-bsf:v", "h264_metadata=video_full_range_flag=1"]);
        }
        if convert(&args, &out, m.duration, progress).is_ok() {
            return Ok(out);
        }
    }
    let (enc, pix) = encoder_args(&encoder, 26);
    let vf = format!("scale={w}:{h}:flags=bilinear,format={pix}");
    let mut args = if m.mislabeled { FIX_LABEL.to_vec() } else { vec![] };
    args.extend(["-i", &m.path, "-map", "0:v:0", "-map", "0:a:0?", "-vf", &vf]);
    args.extend(enc.iter().map(String::as_str));
    args.extend(tail);
    convert(&args, &out, m.duration, progress)?;
    Ok(out)
}

fn make_thumbs(m: &Media, dir: &Path) -> Option<String> {
    let out = dir.join("thumbs.jpg");
    let count = (m.duration / m.thumb_step).ceil().max(1.0);
    let vf = format!("fps=1/{},scale=-2:{THUMB_HEIGHT},tpad=stop=2:stop_mode=clone,tile={count}x1", m.thumb_step);
    // Solo fotogramas clave: recorre un video largo en segundos.
    let args = ["-skip_frame", "nokey", "-i", &m.proxy, "-an", "-vf", &vf, "-frames:v", "1", "-q:v", "5"];
    convert(&args, &out, 1.0, &mut |_| {}).ok()?;
    Some(out.to_string_lossy().into())
}

fn peaks(path: &str) -> Result<Vec<u8>> {
    let out = hidden(&ffmpeg()?)
        .args(["-v", "error", "-nostdin", "-i", path, "-vn", "-map", "0:a:0", "-ac", "1", "-ar", &PEAK_RATE.to_string(), "-f", "s16le", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    Ok(peaks_of(&out.stdout))
}

fn peaks_of(pcm: &[u8]) -> Vec<u8> {
    pcm.chunks(PEAK_RATE / PEAKS_PER_SECOND * 2)
        .map(|c| {
            let max = c.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap_or(0);
            // Raíz: lo suave también se ve en la onda.
            ((max as f64 / 32768.0).sqrt() * 255.0).round() as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_mislabeled_screen_recordings() {
        let probe = |space: &str| {
            parse_probe("a.mp4", &json!({"format": {}, "streams": [{"codec_type": "video", "codec_name": "h264", "pix_fmt": "yuvj420p",
                "color_range": "pc", "color_space": space, "width": 1920, "height": 1080, "avg_frame_rate": "30/1", "duration": "1"}]})).unwrap()
        };
        assert_eq!((probe("gbr").mislabeled, probe("gbr").full_range), (true, false));
        assert_eq!((probe("bt709").mislabeled, probe("bt709").full_range), (false, true));
    }

    #[test]
    fn reads_rotated_video() {
        let j = json!({"format": {"duration": "10.5"}, "streams": [
            {"codec_type": "video", "codec_name": "hevc", "pix_fmt": "yuv420p10le", "width": 3840, "height": 2160,
             "avg_frame_rate": "30000/1001", "duration": "10.4", "side_data_list": [{"rotation": -90}]},
            {"codec_type": "audio", "codec_name": "aac"}]});
        let m = parse_probe("a.mp4", &j).unwrap();
        assert_eq!((m.width, m.height, m.kind.as_str(), m.has_audio, m.duration), (2160, 3840, "video", true, 10.4));
        assert!((m.fps - 29.97).abs() < 0.01);
        assert!(!plays_in_webview(&m));
    }

    #[test]
    fn cover_art_is_not_video() {
        let j = json!({"format": {"duration": "180"}, "streams": [
            {"codec_type": "video", "width": 500, "height": 500, "avg_frame_rate": "0/0", "disposition": {"attached_pic": 1}},
            {"codec_type": "audio"}]});
        assert_eq!(parse_probe("a.mp3", &j).unwrap().kind, "audio");
    }

    #[test]
    fn peaks_find_the_loudest_sample() {
        let mut pcm = vec![0u8; 320 * 2];
        pcm[400..402].copy_from_slice(&i16::MIN.to_le_bytes());
        assert_eq!(peaks_of(&pcm), vec![0, 255]);
    }
}
