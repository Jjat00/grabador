//! Exporta la línea de tiempo a MP4, siempre desde los archivos originales.
//!
//! El video se hace por tramos cortos, varios a la vez, que luego se pegan sin
//! recodificar: con 100 cortes, un solo ffmpeg abriría 100 decodificadores 4K.
//! Los tramos se cortan en cuadros exactos. El audio se mezcla aparte, entero.

use super::{run_ffmpeg, strings, CANCELLED, FIX_LABEL};
use crate::{detect_encoder, encoder_args, Result};
use crate::looks::{self, Look};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

/// Capas que se cruzan en un tramo, como máximo (si el montaje lo permite).
const MAX_LAYERS: usize = 8;
const MAX_CHUNK_SECONDS: u64 = 30;
const WORKERS: usize = 3;
/// Sonidos que mezcla cada ffmpeg.
const MAX_SOUNDS: usize = 40;
const SAMPLE_RATE: u64 = 48_000;
/// Entrada y salida mínima de cada sonido (s): un corte seco suena a chasquido.
const DECLICK: f64 = 0.005;

/// Montaje ya resuelto por la interfaz. Posiciones y duraciones van en cuadros
/// de `fps`; los tiempos dentro de un archivo (`source_in`), en segundos.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportJob {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u64,
    /// "maxima", "alta" o "ligera".
    pub quality: String,
    pub output: String,
    /// Deja el volumen final en −14 LUFS (el de YouTube).
    pub loudness: bool,
    /// De abajo hacia arriba.
    pub layers: Vec<Layer>,
    pub sounds: Vec<Sound>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layer {
    pub path: String,
    /// Imagen fija (los textos llegan como PNG).
    pub still: bool,
    /// Ancho del archivo, si es MJPEG: se puede decodificar ya reducido.
    pub mjpeg_width: Option<u32>,
    /// Ver `Media::mislabeled`.
    pub mislabeled: bool,
    pub start: u64,
    pub frames: u64,
    pub source_in: f64,
    pub speed: f64,
    /// Rectángulo en el cuadro final; puede salirse.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Fracción que se recorta de cada lado: izquierda, arriba, derecha, abajo.
    pub crop: [f64; 4],
    /// PNG en grises del tamaño de la capa (esquinas redondeadas).
    pub mask: Option<String>,
    pub opacity: f64,
    pub look: Option<Look>,
    /// Cuadros de aparición y desaparición.
    pub fade_in: u64,
    pub fade_out: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sound {
    pub path: String,
    pub start: u64,
    pub frames: u64,
    pub source_in: f64,
    pub speed: f64,
    pub volume: f64,
    pub fade_in: u64,
    pub fade_out: u64,
}

/// `progress` va de 0 a 1. Si falla o se cancela, no deja nada en `output`.
pub fn export(job: &ExportJob, cancel: &AtomicBool, progress: &(dyn Fn(f64) + Sync)) -> Result<()> {
    if job.frames == 0 || job.fps == 0 {
        return Err("No hay nada que exportar".into());
    }
    let output = Path::new(&job.output);
    if job.layers.iter().map(|l| &l.path).chain(job.sounds.iter().map(|s| &s.path)).any(|p| Path::new(p) == output) {
        return Err("Ese archivo se está usando en el montaje: elige otro nombre".into());
    }
    // Junto al destino: el resultado final solo cambia de nombre, no se copia.
    let tmp = output.with_extension("exportando");
    fs::create_dir_all(&tmp).map_err(|e| format!("No se puede escribir en esa carpeta: {e}"))?;
    let result = export_in(job, &tmp, cancel, progress);
    let _ = fs::remove_dir_all(&tmp);
    result
}

fn export_in(job: &ExportJob, tmp: &Path, cancel: &AtomicBool, progress: &(dyn Fn(f64) + Sync)) -> Result<()> {
    let encoder = detect_encoder()?;
    let chunks = chunks(job);
    let looks = write_looks(job, tmp)?;
    let file = |i: usize| tmp.join(format!("{i:05}.mp4"));

    // El video es casi todo el trabajo (95 %); el audio y unir, el resto.
    let done = Mutex::new(vec![0.0f64; chunks.len()]);
    let next = AtomicUsize::new(0);
    let failed: Mutex<Option<String>> = Mutex::new(None);
    let stop = AtomicBool::new(false);
    thread::scope(|s| {
        for _ in 0..WORKERS.min(chunks.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(&chunk) = chunks.get(i) else { break };
                if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                    break;
                }
                let run = render_chunk(job, chunk, &looks, &encoder, &file(i), cancel, &mut |secs| {
                    let mut done = done.lock().unwrap();
                    done[i] = (secs * job.fps as f64).min((chunk.1 - chunk.0) as f64);
                    progress(done.iter().sum::<f64>() / job.frames as f64 * 0.95);
                });
                if let Err(e) = run {
                    stop.store(true, Ordering::Relaxed);
                    failed.lock().unwrap().get_or_insert(e);
                }
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }

    let audio = mix(job, tmp, cancel)?;
    progress(0.98);
    let list: String = (0..chunks.len()).map(|i| format!("file '{i:05}.mp4'\n")).collect();
    let list_file = tmp.join("lista.txt");
    fs::write(&list_file, list).map_err(|e| e.to_string())?;
    let mut args = strings(&["-f", "concat", "-safe", "0", "-i", &list_file.to_string_lossy()]);
    if let Some(a) = &audio {
        args.extend(strings(&["-i", &a.to_string_lossy(), "-map", "0:v", "-map", "1:a", "-c:a", "aac", "-b:a", "256k"]));
        if job.loudness {
            args.extend(strings(&["-af", "loudnorm=I=-14:TP=-1.5:LRA=11", "-ar", &SAMPLE_RATE.to_string()]));
        }
    }
    let joined = tmp.join("final.mp4");
    // Sin los datos de los originales: la nota del filtro lo aplicaría dos veces.
    args.extend(strings(&["-map_metadata", "-1", "-c:v", "copy", "-movflags", "+faststart", &joined.to_string_lossy()]));
    run_ffmpeg(&args, cancel, &mut |_| {})?;
    fs::rename(&joined, &job.output).map_err(|e| format!("No se pudo guardar {}: {e}", job.output))?;
    progress(1.0);
    Ok(())
}

/// Un `.cube` por cada filtro distinto del montaje, con su intensidad ya aplicada.
fn write_looks(job: &ExportJob, tmp: &Path) -> Result<Vec<(Look, PathBuf)>> {
    let mut out: Vec<(Look, PathBuf)> = vec![];
    for look in job.layers.iter().filter_map(|l| l.look.as_ref()) {
        if !out.iter().any(|(k, _)| k == look) {
            let file = tmp.join(format!("filtro{}.cube", out.len()));
            looks::write_cube(look, &file)?;
            out.push((look.clone(), file));
        }
    }
    Ok(out)
}

/// Ruta dentro de un grafo de ffmpeg: se escapa dos veces, como opción y como grafo.
fn escape(path: &Path) -> String {
    let option = path.to_string_lossy().replace('\\', "/").replace(':', "\\:").replace('\'', "\\'");
    option.chars().flat_map(|c| r"\'[],;".contains(c).then_some('\\').into_iter().chain([c])).collect()
}

/// Tramos `[desde, hasta)` en cuadros. Se corta donde empieza o termina una capa,
/// lo más lejos posible sin juntar demasiadas, y nunca más de [`MAX_CHUNK_SECONDS`].
fn chunks(job: &ExportJob) -> Vec<(u64, u64)> {
    let mut edges: Vec<u64> = job.layers.iter().flat_map(|l| [l.start, l.start + l.frames]).collect();
    edges.push(job.frames);
    edges.sort_unstable();
    edges.dedup();
    let longest = MAX_CHUNK_SECONDS * job.fps as u64;
    let mut out = vec![];
    let mut from = 0;
    while from < job.frames {
        let limit = (from + longest).min(job.frames);
        let mut to = None;
        for &edge in edges.iter().filter(|&&e| e > from) {
            let edge = edge.min(limit);
            let count = job.layers.iter().filter(|l| l.start < edge && l.start + l.frames > from).count();
            // El primer borde se acepta siempre: ahí no hay cómo tener menos capas.
            if to.is_none() || count <= MAX_LAYERS {
                to = Some(edge);
            }
            if count > MAX_LAYERS || edge == limit {
                break;
            }
        }
        let to = to.unwrap_or(limit);
        out.push((from, to));
        from = to;
    }
    out
}

fn render_chunk(
    job: &ExportJob,
    chunk: (u64, u64),
    looks: &[(Look, PathBuf)],
    encoder: &str,
    out: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<()> {
    let (inputs, graph) = video_graph(job, chunk, looks);
    let mut args = inputs;
    args.extend(with_graph(&graph, &out.with_extension("txt"))?);
    let q = match job.quality.as_str() {
        "ligera" => 27,
        "alta" => 22,
        _ => 17,
    };
    let (enc, pix) = encoder_args(encoder, q);
    args.extend(strings(&["-map", "[out]", "-frames:v", &(chunk.1 - chunk.0).to_string(), "-pix_fmt", pix]));
    args.extend(enc);
    // Sin cuadros B: los tramos se pegan uno tras otro sin ajustar tiempos.
    args.extend(strings(&["-bf", "0", "-g", &(job.fps * 2).to_string(), "-video_track_timescale", "90000"]));
    args.extend(strings(&["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"]));
    args.push(out.to_string_lossy().into());
    run_ffmpeg(&args, cancel, progress)
}

/// El grafo va en un archivo: en la línea de comandos se pasaría del límite de Windows.
fn with_graph(graph: &str, file: &Path) -> Result<Vec<String>> {
    fs::write(file, graph).map_err(|e| e.to_string())?;
    Ok(vec!["-/filter_complex".into(), file.to_string_lossy().into()])
}

/// Entradas y grafo de un tramo; la imagen final sale en `[out]`.
fn video_graph(job: &ExportJob, (from, to): (u64, u64), looks: &[(Look, PathBuf)]) -> (Vec<String>, String) {
    let ExportJob { width, height, fps, .. } = job;
    let mut inputs = vec![];
    let mut count = 0;
    let mut graph = format!("color=c=black:s={width}x{height}:r={fps},format=yuv420p,setparams=range=tv:colorspace=bt709[b0]");
    let visible = job.layers.iter().filter(|l| l.start < to && l.start + l.frames > from && l.width > 0 && l.height > 0);
    for (n, l) in visible.enumerate() {
        let first = from.max(l.start) - l.start; // cuadro de la capa donde empieza el tramo
        let last = to.min(l.start + l.frames) - l.start;
        let input = count;
        count += 1;
        inputs.extend(layer_input(l, *fps, first, last));

        let [left, top, right, bottom] = l.crop;
        let (cw, ch) = ((1.0 - left - right).max(0.01), (1.0 - top - bottom).max(0.01));
        let mut chain = format!("[{input}:v]setpts=PTS/{:.6},fps={fps}:start_time=0,tpad=stop_mode=clone:stop_duration=1", l.speed);
        if l.crop != [0.0; 4] {
            chain += &format!(",crop=iw*{cw:.5}:ih*{ch:.5}:iw*{left:.5}:ih*{top:.5}");
        }
        let alpha = l.still || l.mask.is_some() || l.opacity < 1.0 || l.fade_in > 0 || l.fade_out > 0;
        if let Some((_, cube)) = l.look.as_ref().and_then(|look| looks.iter().find(|(k, _)| k == look)) {
            // Ya al tamaño final: a 4K, el LUT sería lo más lento de todo.
            chain += &format!(",scale={}:{}:flags=bicubic+accurate_rnd,format=gbrp,lut3d=file={}", l.width, l.height, escape(cube));
        }
        chain += &format!(
            ",scale={}:{}:flags=bicubic+accurate_rnd:out_color_matrix=bt709:out_range=tv,setsar=1,format={}",
            l.width,
            l.height,
            if alpha { "yuva420p" } else { "yuv420p" }
        );
        // Tiempo propio de la capa, para que un fundido siga igual si el tramo lo parte.
        chain += &format!(",trim=end_frame={},setpts=(N+{first})/{fps}/TB", last - first);
        if let Some(mask) = &l.mask {
            inputs.extend(strings(&["-i", mask]));
            graph += &format!(";[{count}:v]scale={}:{},format=gray[m{n}];{chain}[c{n}];[c{n}][m{n}]alphamerge", l.width, l.height);
            count += 1;
        } else {
            graph += &format!(";{chain}");
        }
        if l.opacity < 1.0 {
            graph += &format!(",lutyuv=a=val*{:.4}", l.opacity.max(0.0));
        }
        if l.fade_in > 0 {
            graph += &format!(",fade=t=in:st=0:d={:.5}:alpha=1", l.fade_in as f64 / *fps as f64);
        }
        if l.fade_out > 0 {
            let start = l.frames.saturating_sub(l.fade_out) as f64 / *fps as f64;
            graph += &format!(",fade=t=out:st={start:.5}:d={:.5}:alpha=1", l.fade_out as f64 / *fps as f64);
        }
        graph += &format!("[l{n}]");
        let start = l.start.max(from) - from;
        let end = (l.start + l.frames).min(to) - from;
        graph += &format!(
            ";[l{n}]setpts=PTS+({}-{first})/{fps}/TB[s{n}];[b{n}][s{n}]overlay=x={}:y={}:format=auto:enable='gte(n,{start})*lt(n,{end})'[b{}]",
            start,
            l.x,
            l.y,
            n + 1
        );
    }
    let layers = graph.matches("]overlay=").count();
    graph += &format!(";[b{layers}]format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709[out]");
    (inputs, graph)
}

fn layer_input(l: &Layer, fps: u32, first: u64, last: u64) -> Vec<String> {
    let seconds = |frames: u64| frames as f64 / fps as f64;
    if l.still {
        return strings(&["-loop", "1", "-framerate", &fps.to_string(), "-t", &format!("{:.4}", seconds(last - first) + 0.1), "-i", &l.path]);
    }
    let mut a = strings(&["-threads", "4"]);
    if let Some(width) = l.mjpeg_width {
        // El JPEG se puede decodificar a 1/2, 1/4...: mucho más rápido si la capa es pequeña.
        let needed = l.width as f64 / (1.0 - l.crop[0] - l.crop[2]).max(0.01);
        let lowres = (width as f64 / needed.max(1.0)).log2().floor().clamp(0.0, 3.0);
        a.extend(strings(&["-lowres", &format!("{lowres}")]));
    }
    if l.mislabeled {
        a.extend(strings(&FIX_LABEL));
    }
    // 2 ms antes: el redondeo del tiempo podría saltarse el primer cuadro.
    let from = (l.source_in + seconds(first) * l.speed - 0.002).max(0.0);
    let length = seconds(last - first) * l.speed + 0.2;
    a.extend(strings(&["-ss", &format!("{from:.5}"), "-t", &format!("{length:.5}"), "-i", &l.path]));
    a
}

/// Mezcla todo el audio en un WAV del largo exacto del video.
fn mix(job: &ExportJob, tmp: &Path, cancel: &AtomicBool) -> Result<Option<PathBuf>> {
    let sounds: Vec<&Sound> = job.sounds.iter().filter(|s| s.volume > 0.0 && s.frames > 0).collect();
    if sounds.is_empty() {
        return Ok(None);
    }
    let groups: Vec<PathBuf> = sounds
        .chunks(MAX_SOUNDS)
        .enumerate()
        .map(|(i, group)| {
            let out = tmp.join(format!("audio{i}.wav"));
            let (mut args, graph) = audio_graph(job, group);
            args.extend(with_graph(&graph, &out.with_extension("txt"))?);
            // En coma flotante: la suma de los grupos no se recorta antes de tiempo.
            args.extend(strings(&["-map", "[out]", "-c:a", "pcm_f32le", "-rf64", "auto", &out.to_string_lossy()]));
            run_ffmpeg(&args, cancel, &mut |_| {}).map(|_| out)
        })
        .collect::<Result<_>>()?;
    let out = tmp.join("mezcla.wav");
    let mut args: Vec<String> = groups.iter().flat_map(|g| strings(&["-i", &g.to_string_lossy()])).collect();
    let ins: String = (0..groups.len()).map(|i| format!("[{i}:a]")).collect();
    let graph = format!("{ins}amix=inputs={}:normalize=0,alimiter=limit=0.95:level=0:latency=1[out]", groups.len());
    args.extend(strings(&["-filter_complex", &graph, "-map", "[out]", "-c:a", "pcm_s24le", "-rf64", "auto", &out.to_string_lossy()]));
    run_ffmpeg(&args, cancel, &mut |_| {})?;
    Ok(Some(out))
}

fn audio_graph(job: &ExportJob, sounds: &[&Sound]) -> (Vec<String>, String) {
    let fps = job.fps as f64;
    let samples = |frames: u64| frames * SAMPLE_RATE / job.fps as u64;
    let mut inputs = vec![];
    let mut graph = String::new();
    for (i, s) in sounds.iter().enumerate() {
        let length = s.frames as f64 / fps;
        inputs.extend(strings(&["-ss", &format!("{:.5}", s.source_in.max(0.0)), "-t", &format!("{:.5}", length * s.speed + 0.1), "-vn", "-i", &s.path]));
        let fade_in = (s.fade_in as f64 / fps).max(DECLICK);
        let fade_out = (s.fade_out as f64 / fps).max(DECLICK);
        graph += &format!("[{i}:a:0]aresample={SAMPLE_RATE}:async=1:first_pts=0,aformat=sample_fmts=fltp:channel_layouts=stereo");
        if s.speed != 1.0 {
            graph += &format!(",{}", atempo(s.speed));
        }
        graph += &format!(
            ",atrim=end_sample={},asetpts=N/SR/TB,volume={:.4},afade=t=in:st=0:d={fade_in:.4},afade=t=out:st={:.4}:d={fade_out:.4},adelay={}S:all=1[a{i}];",
            samples(s.frames),
            s.volume,
            (length - fade_out).max(0.0),
            samples(s.start),
        );
    }
    let ins: String = (0..sounds.len()).map(|i| format!("[a{i}]")).collect();
    let total = samples(job.frames);
    graph += &format!("{ins}amix=inputs={}:normalize=0:dropout_transition=0,apad=whole_len={total},atrim=end_sample={total}[out]", sounds.len());
    (inputs, graph)
}

/// `atempo` conserva el tono; por debajo de 0,5 hay que encadenarlo.
fn atempo(speed: f64) -> String {
    let mut s = speed.clamp(0.1, 100.0);
    let mut parts = vec![];
    while s < 0.5 {
        parts.push("atempo=0.5".to_string());
        s /= 0.5;
    }
    parts.push(format!("atempo={s:.5}"));
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(start: u64, frames: u64) -> Layer {
        Layer {
            path: "a.mp4".into(), still: false, mjpeg_width: None, mislabeled: false, start, frames, source_in: 1.0, speed: 1.0,
            x: 0, y: 0, width: 1920, height: 1080, crop: [0.0; 4], mask: None, opacity: 1.0, look: None, fade_in: 0, fade_out: 0,
        }
    }

    fn job(frames: u64, layers: Vec<Layer>) -> ExportJob {
        ExportJob {
            width: 1920, height: 1080, fps: 30, frames, quality: "alta".into(), output: "x.mp4".into(),
            loudness: false, layers, sounds: vec![],
        }
    }

    #[test]
    fn chunks_cover_everything_without_gaps() {
        // 40 cortes de 1 s y una capa larga encima.
        let mut layers: Vec<Layer> = (0..40).map(|i| layer(i * 30, 30)).collect();
        layers.push(layer(100, 1000));
        let j = job(1300, layers);
        let c = chunks(&j);
        assert_eq!((c[0].0, c[c.len() - 1].1), (0, 1300));
        assert!(c.windows(2).all(|w| w[0].1 == w[1].0) && c.iter().all(|(a, b)| a < b));
        for (a, b) in c {
            assert!(j.layers.iter().filter(|l| l.start < b && l.start + l.frames > a).count() <= MAX_LAYERS);
        }
    }

    #[test]
    fn long_clip_is_split_by_time() {
        assert_eq!(chunks(&job(2000, vec![layer(0, 2000)])), vec![(0, 900), (900, 1800), (1800, 2000)]);
    }

    #[test]
    fn chunk_starts_at_the_right_source_time() {
        let (inputs, _) = video_graph(&job(2000, vec![layer(300, 1700)]), (900, 1800), &[]);
        let ss = inputs.iter().position(|a| a == "-ss").unwrap();
        assert_eq!(inputs[ss + 1], "20.99800"); // 1 s + 600 cuadros − 2 ms
    }

    #[test]
    fn small_mjpeg_layers_decode_reduced() {
        let mut l = layer(0, 30);
        (l.mjpeg_width, l.width) = (Some(3840), 480);
        assert_eq!(layer_input(&l, 30, 0, 30)[3], "3");
        l.width = 1920;
        assert_eq!(layer_input(&l, 30, 0, 30)[3], "1");
        l.crop = [0.25, 0.0, 0.25, 0.0];
        assert_eq!(layer_input(&l, 30, 0, 30)[3], "0");
    }

    #[test]
    fn escapes_paths() {
        assert_eq!(escape(Path::new(r"C:\a b\l'x, [1].cube")), r"C\\:/a b/l\\\'x\, \[1\].cube");
    }

    #[test]
    fn slow_motion_chains_atempo() {
        assert_eq!(atempo(0.25), "atempo=0.5,atempo=0.50000");
    }
}
