//! Editor de video: prepara los archivos para la vista previa ([`media`]) y
//! exporta el montaje ([`export`]).
//!
//! La interfaz (ui/editor.html) es dueña del proyecto y de la edición; aquí solo
//! está lo que necesita ffmpeg.

mod export;
mod media;

pub use export::{export, ExportJob, Layer, Sound};
pub use media::{prepare, Media};

use crate::{ffmpeg, hidden, preview, Result};
use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

/// Error que devuelve una tarea cancelada por el usuario.
pub const CANCELLED: &str = "Cancelado";

/// Opciones de entrada que corrigen la etiqueta de color de `Media::mislabeled`.
/// Va antes de decodificar: después, ffmpeg ya dio por hecho el rango completo.
const FIX_LABEL: [&str; 2] = ["-bsf:v", "h264_metadata=video_full_range_flag=0:matrix_coefficients=1"];

/// Corre ffmpeg hasta el final avisando los segundos ya procesados. Muere si se
/// cierra la app o si `cancel` se activa.
fn run_ffmpeg(args: &[String], cancel: &AtomicBool, progress: &mut dyn FnMut(f64)) -> Result<()> {
    let mut child = hidden(&ffmpeg()?)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-progress", "pipe:1", "-stats_period", "0.25"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let _job = preview::KillOnClose::new(&child);
    let mut stderr = child.stderr.take().ok_or("ffmpeg sin salida de errores")?;
    let errors = std::thread::spawn(move || {
        let mut s = vec![];
        let _ = stderr.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let stdout = child.stdout.take().ok_or("ffmpeg sin salida")?;
    for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            break;
        }
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
            progress((us / 1e6).max(0.0));
        }
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    let errors = errors.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    if ok {
        return Ok(());
    }
    // Lo último que dijo ffmpeg suele ser la causa.
    let tail: Vec<&str> = errors.lines().rev().take(4).collect();
    Err(format!("ffmpeg falló: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" ").trim()))
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}
