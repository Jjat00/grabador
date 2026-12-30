//! Cámara en vertical: algunas (la DJI Osmo Pocket por USB) siempre mandan un
//! cuadro horizontal y, al girarlas, la imagen 9:16 llega en el centro con barras
//! negras a los lados. Aquí se quitan **sin recodificar**: un JPEG son bloques
//! independientes, así que basta con volver a escribir los del centro. Los píxeles
//! quedan idénticos y, como se hace al guardar, grabar no cuesta nada más.

use crate::{encoder_args, ffmpeg, hidden, mov, Result};
use std::path::Path;

/// Brillo medio (0-255) hasta el que un bloque sin detalle cuenta como negro.
const BLACK: i32 = 20;

/// Franja 9:16 del centro en unidades de `block` píxeles, `[desde, hasta)`.
/// `None` si el cuadro no es horizontal.
fn center(width: u32, height: u32, block: u32) -> Option<(u32, u32)> {
    let inner = height as f64 * 9.0 / 16.0;
    if width <= height {
        return None;
    }
    let (left, block) = ((width as f64 - inner) / 2.0, block as f64);
    // Hasta una décima de bloque de barra se tolera; si no, se corta hacia adentro.
    let (from, to) = ((left / block - 0.1).ceil() as u32, ((left + inner) / block + 0.1).floor() as u32);
    (from > 0 && to > from).then_some((from, to))
}

pub struct Cropped {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Todo negro, también el centro: no dice nada de cómo está la cámara.
    pub blank: bool,
}

/// Quita las barras de un JPEG. `None` si no las tiene (o no es un JPEG de los que
/// mandan las cámaras: base, 8 bits, con todos los componentes juntos).
pub fn crop_jpeg(jpeg: &[u8]) -> Option<Cropped> {
    let u16_at = |i: usize| Some(u16::from_be_bytes([*jpeg.get(i)?, *jpeg.get(i + 1)?]) as usize);
    let mut black_step = [0i32; 4]; // cuantización del brillo medio, por tabla
    let mut tables: [[Option<Huffman>; 4]; 2] = Default::default();
    let mut frame: Option<(usize, u32, u32, Vec<Component>)> = None;
    let mut restart = 0;
    let mut out = Vec::with_capacity(jpeg.len());
    out.extend(jpeg.get(..2).filter(|s| *s == [0xff, 0xd8])?);
    let mut i = 2;
    let scan = loop {
        if *jpeg.get(i)? != 0xff {
            return None;
        }
        let marker = *jpeg.get(i + 1)?;
        let end = i + 2 + u16_at(i + 2)?;
        let body = jpeg.get(i + 4..end)?;
        match marker {
            0xdb => {
                let mut b = body;
                while let [head, first, rest @ ..] = b {
                    let wide = head >> 4 != 0;
                    let step = if wide { (*first as i32) << 8 | *rest.first()? as i32 } else { *first as i32 };
                    *black_step.get_mut((head & 15) as usize)? = step;
                    b = b.get(if wide { 129 } else { 65 }..)?;
                }
            }
            0xc4 => {
                let mut b = body;
                while b.len() > 16 {
                    let n = b[1..17].iter().map(|&c| c as usize).sum::<usize>();
                    *tables.get_mut((b[0] >> 4) as usize)?.get_mut((b[0] & 15) as usize)? = Some(Huffman::new(&b[1..17], b.get(17..17 + n)?));
                    b = &b[17 + n..];
                }
            }
            0xc0 | 0xc1 => {
                if body.len() < 6 || body[0] != 8 {
                    return None;
                }
                let size = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]) as u32;
                let components = body.get(6..6 + 3 * body[5] as usize)?.chunks(3);
                let components = components.map(|c| Component { id: c[0], h: c[1] as u32 >> 4, v: c[1] as u32 & 15, quant: c[2] as usize & 3, ..Default::default() });
                frame = Some((out.len() + 7, size(3), size(1), components.collect()));
            }
            0xdd => restart = u16_at(i + 4)?,
            0xda => {
                let (_, _, _, components) = frame.as_mut()?;
                if body.first().copied()? as usize != components.len() || components.is_empty() || body.len() < 1 + 2 * components.len() {
                    return None;
                }
                for (c, s) in components.iter_mut().zip(body[1..].chunks(2)) {
                    if c.id != s[0] {
                        return None;
                    }
                    (c.dc, c.ac) = (s[1] as usize >> 4 & 3, s[1] as usize & 3);
                }
                // El brillo medio va como diferencia con el bloque anterior, y al
                // quitar bloques cambia: la tabla estándar tiene todos los valores.
                // Solo las que se usan: un JPEG base admite 0 y 1, y con una 2 o 3 de
                // más Windows no reproduce el video (ffmpeg sí).
                let used = |id: &u8| components.iter().any(|c| c.dc == *id as usize);
                for id in (0..4u8).filter(used) {
                    out.extend([0xff, 0xc4, 0, 31, id]);
                    out.extend(DC_COUNTS);
                    out.extend(0..12u8);
                }
                out.extend(jpeg.get(i..end)?);
                break jpeg.get(end..)?;
            }
            0xc2..=0xcf => return None, // progresivo y otros
            _ => {}
        }
        if marker != 0xdd {
            out.extend(jpeg.get(i..end)?);
        }
        i = end;
    };

    let (size_at, width, height, mut components) = frame?;
    let (hmax, vmax) = (components.iter().map(|c| c.h).max()?, components.iter().map(|c| c.v).max()?);
    if hmax == 0 || vmax == 0 || components[0].h != hmax {
        return None;
    }
    let (from, to) = center(width, height, hmax * 8)?;
    let (cols, rows) = (width.div_ceil(hmax * 8), height.div_ceil(vmax * 8));
    let new_width = (to * hmax * 8).min(width) - from * hmax * 8;
    let step = black_step[components[0].quant];

    let mut segments = Segments(scan);
    let mut bits = BitReader::new(segments.next()?);
    let mut w = BitWriter { out, acc: 0, n: 0 };
    let mut blank = true;
    let mut count = 0;
    for _ in 0..rows {
        for col in 0..cols {
            if restart > 0 && count > 0 && count % restart == 0 {
                bits = BitReader::new(segments.next()?);
                components.iter_mut().for_each(|c| c.read = 0);
            }
            count += 1;
            let keep = (from..to).contains(&col);
            // El bloque que toca la imagen puede traer una parte de ella.
            let bar = col + 1 < from || col > to;
            for (index, c) in components.iter_mut().enumerate() {
                let (dc, ac) = (tables[0][c.dc].as_ref()?, tables[1][c.ac].as_ref()?);
                for _ in 0..c.h * c.v {
                    c.read += bits.dc(dc)?;
                    if keep {
                        w.dc(c.read - c.written);
                        c.written = c.read;
                    }
                    let flat = bits.ac(ac, keep.then_some(&mut w))?;
                    if index == 0 {
                        let black = flat && c.read * step / 8 + 128 <= BLACK;
                        if bar && !black {
                            return None;
                        }
                        blank &= black || !keep;
                    }
                }
            }
        }
    }
    let mut jpeg = w.finish();
    jpeg.extend([0xff, 0xd9]);
    jpeg[size_at..size_at + 2].copy_from_slice(&(new_width as u16).to_be_bytes());
    Some(Cropped { jpeg, width: new_width, height, blank })
}

const DC_COUNTS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
/// (código, largo) de cada categoría en la tabla estándar.
const DC_CODES: [(u32, u32); 12] =
    [(0, 2), (2, 3), (3, 3), (4, 3), (5, 3), (6, 3), (14, 4), (30, 5), (62, 6), (126, 7), (254, 8), (510, 9)];

#[derive(Default)]
struct Component {
    id: u8,
    h: u32,
    v: u32,
    quant: usize,
    dc: usize,
    ac: usize,
    read: i32,
    written: i32,
}

const FAST: u32 = 10;

struct Huffman {
    /// Los códigos de hasta `FAST` bits, directo: largo << 8 | símbolo.
    fast: Vec<u16>,
    /// Por largo: (primer código que ya no es de ese largo, alineado a 16 bits; índice del símbolo menos código).
    slow: [(u32, i32); 17],
    symbols: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8], symbols: &[u8]) -> Self {
        let mut t = Self { fast: vec![0; 1 << FAST], slow: [(0, 0); 17], symbols: symbols.to_vec() };
        let (mut code, mut index) = (0u32, 0usize);
        for len in 1..=16u32 {
            t.slow[len as usize].1 = index as i32 - code as i32;
            for _ in 0..counts[len as usize - 1] {
                if len <= FAST {
                    let at = (code << (FAST - len)) as usize;
                    for slot in t.fast.iter_mut().skip(at).take(1 << (FAST - len)) {
                        *slot = (len << 8) as u16 | symbols[index] as u16;
                    }
                }
                code += 1;
                index += 1;
            }
            t.slow[len as usize].0 = code << (16 - len);
            code <<= 1;
        }
        t
    }

    /// Largo del código y símbolo con que empiezan estos 16 bits.
    #[inline]
    fn find(&self, next: u32) -> Option<(u32, u32)> {
        let hit = self.fast[(next >> (16 - FAST)) as usize] as u32;
        if hit != 0 {
            return Some((hit >> 8, hit & 255));
        }
        let len = (1..=16).find(|&l| next < self.slow[l].0)?;
        let index = (next >> (16 - len)) as i32 + self.slow[len].1;
        Some((len as u32, *self.symbols.get(index as usize)? as u32))
    }
}

/// Trozos del barrido entre marcas de reinicio, sin los ceros de relleno.
struct Segments<'a>(&'a [u8]);

impl Segments<'_> {
    fn next(&mut self) -> Option<Vec<u8>> {
        let mut data = Vec::with_capacity(self.0.len() + 8);
        loop {
            let ff = self.0.iter().position(|&b| b == 0xff)?;
            let next = *self.0.get(ff + 1)?;
            data.extend(&self.0[..ff]);
            self.0 = &self.0[ff + if next == 0xff { 1 } else { 2 }..]; // FF FF: relleno
            match next {
                0 => data.push(0xff),
                0xff => {}
                _ => return Some(data), // reinicio o fin
            }
        }
    }
}

struct BitReader {
    data: Vec<u8>,
    at: usize,
    acc: u64,
    n: u32,
    len: usize,
}

impl BitReader {
    fn new(mut data: Vec<u8>) -> Self {
        let len = data.len();
        data.extend([0; 8]); // para leer de a 4 bytes sin salirse
        Self { data, at: 0, acc: 0, n: 0, len }
    }

    /// Deja al menos 32 bits listos. `None` si los datos se acabaron hace rato.
    #[inline]
    fn fill(&mut self) -> Option<()> {
        if self.n < 32 {
            let next = self.data.get(self.at..self.at + 4)?;
            self.acc = self.acc << 32 | u32::from_be_bytes(next.try_into().ok()?) as u64;
            self.at += 4;
            self.n += 32;
        }
        (self.at * 8 - self.n as usize <= self.len * 8).then_some(())
    }

    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        self.n -= n;
        (self.acc >> self.n) as u32 & ((1u64 << n) - 1) as u32
    }

    /// Diferencia de brillo medio con el bloque anterior.
    #[inline]
    fn dc(&mut self, table: &Huffman) -> Option<i32> {
        self.fill()?;
        let (len, size) = table.find((self.acc >> (self.n - 16)) as u32 & 0xffff)?;
        if size > 11 {
            return None;
        }
        self.take(len);
        let v = self.take(size) as i32;
        Some(if size > 0 && v < 1 << (size - 1) { v - (1 << size) + 1 } else { v })
    }

    /// Pasa el detalle de un bloque tal cual a `to`. Devuelve si no tenía.
    #[inline]
    fn ac(&mut self, table: &Huffman, mut to: Option<&mut BitWriter>) -> Option<bool> {
        let mut k = 1;
        while k < 64 {
            self.fill()?;
            let (len, symbol) = table.find((self.acc >> (self.n - 16)) as u32 & 0xffff)?;
            let total = len + (symbol & 15);
            let bits = self.take(total);
            if let Some(w) = to.as_mut() {
                w.put(bits, total);
            }
            match symbol {
                0 => return Some(k == 1),
                0xf0 => k += 16,
                _ => k += (symbol >> 4) + 1,
            }
        }
        (k == 64).then_some(false)
    }
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    #[inline]
    fn put(&mut self, bits: u32, n: u32) {
        self.acc = self.acc << n | bits as u64;
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            let byte = (self.acc >> self.n) as u8;
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
        }
    }

    #[inline]
    fn dc(&mut self, diff: i32) {
        let size = 32 - diff.unsigned_abs().leading_zeros();
        let (code, len) = DC_CODES[(size as usize).min(11)];
        let value = if diff < 0 { diff + (1 << size) - 1 } else { diff };
        self.put(code, len);
        self.put(value as u32, size);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
        self.out
    }
}

/// Si todo el video de la cámara trae las barras, lo deja solo vertical (el MJPEG
/// sin recodificar; el H.264, con `encoder`). Devuelve si lo cambió; ante la duda o un error queda como estaba.
pub fn crop_video(video: &Path, encoder: &str) -> Result<bool> {
    match mov::codec(video)?.as_str() {
        "jpeg" => mov::rewrite_jpegs(video),
        "avc1" => match h264_bars(video) {
            Some((left, width)) => crop_h264(video, left, width, encoder).map(|()| true),
            None => Ok(false),
        },
        _ => Ok(false),
    }
}

/// Barras de un H.264, mirando sus fotogramas clave: (izquierda, ancho que queda).
fn h264_bars(video: &Path) -> Option<(u32, u32)> {
    let (width, height) = mov::size(video).ok()?;
    // La misma franja que en MJPEG si calza; si no, el recorte de H.264 va de a 2 píxeles.
    let wide = |block: u32| center(width, height, block).map(|(from, to)| (from * block, to * block));
    let (from, to) = wide(16).filter(|(from, to)| (to - from) as f64 >= height as f64 * 9.0 / 16.0 - 1.0).or_else(|| wide(2))?;
    let (left, right) = (from, width - to);
    // 64 columnas por cuadro: suficiente para ver si las barras están en todos.
    let luma = |crop: &str| -> Option<Vec<u8>> {
        let out = hidden(&ffmpeg().ok()?)
            .args(["-v", "error", "-nostdin", "-skip_frame", "nokey", "-i"])
            .arg(video)
            .args(["-map", "0:v:0", "-fps_mode", "passthrough", "-vf", &format!("{crop},scale=64:64:flags=area,format=gray"), "-f", "rawvideo", "-"])
            .output()
            .ok()?;
        Some(out.stdout).filter(|v| !v.is_empty())
    };
    let edge = 16; // la compresión mancha un poco junto a la imagen
    let black = |v: Vec<u8>| v.iter().all(|&p| p as i32 <= BLACK);
    let bars = [format!("crop={}:{height}:0:0", left - edge), format!("crop={}:{height}:{}:0", right - edge, width - right + edge)];
    let [a, b] = &bars;
    let (a, b, middle) = std::thread::scope(|s| {
        let (a, b) = (s.spawn(|| luma(a)), s.spawn(|| luma(b)));
        (a.join().ok().flatten(), b.join().ok().flatten(), luma(&format!("crop={}:{height}:{left}:0", width - left - right)))
    });
    (black(a?) && black(b?) && !black(middle?)).then_some((left, width - left - right))
}

/// El H.264 sí se recodifica, solo la franja. Anotar el recorte en el propio video
/// no costaría nada, pero Windows no abre el archivo si lo recortado a la izquierda
/// llega al ancho que queda, y con una franja 9:16 centrada siempre pasa.
fn crop_h264(video: &Path, left: u32, width: u32, encoder: &str) -> Result<()> {
    let tmp = video.with_extension("vertical.mp4");
    let encode = |encoder: &str| -> Result<bool> {
        let (args, pix) = encoder_args(encoder, 18);
        let status = hidden(&ffmpeg()?)
            .args(["-v", "error", "-nostdin", "-y", "-i"])
            .arg(video)
            .args(["-map", "0", "-c", "copy", "-vf", &format!("crop={width}:ih:{left}:0,format={pix}")])
            .args(args)
            // Cada cuadro conserva su tiempo exacto: la voz sigue en su sitio.
            .args(["-fps_mode", "passthrough", "-enc_time_base", "demux", "-movflags", "+faststart"])
            .arg(&tmp)
            .status();
        Ok(status.is_ok_and(|s| s.success()))
    };
    let ok = encode(encoder)? || encode("libx264")?;
    mov::replace(&tmp, video, if ok { Ok(()) } else { Err("No se pudo recortar".into()) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// Cuadro horizontal de prueba: imagen 9:16 al centro, o en todo el cuadro.
    fn jpeg(filter: &str, pix: &str) -> Vec<u8> {
        let out = hidden(&ffmpeg().unwrap())
            .args(["-v", "error", "-f", "lavfi", "-i", filter, "-frames:v", "1", "-pix_fmt", pix, "-c:v", "mjpeg", "-q:v", "3", "-f", "mjpeg", "-"])
            .output()
            .unwrap();
        out.stdout
    }

    fn pixels(jpeg: &[u8], vf: &str) -> Vec<u8> {
        let mut child = hidden(&ffmpeg().unwrap())
            .args(["-v", "error", "-f", "mjpeg", "-i", "-", "-vf", vf, "-f", "rawvideo", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let data = jpeg.to_vec();
        std::thread::spawn(move || std::io::Write::write_all(&mut input, &data));
        child.wait_with_output().unwrap().stdout
    }

    #[test]
    fn finds_the_vertical_strip() {
        assert_eq!(center(3840, 2160, 16), Some((82, 158)));
        assert_eq!(center(1920, 1080, 16), Some((41, 79)));
        assert_eq!(center(960, 540, 8), Some((41, 79)));
        assert_eq!(center(1080, 1920, 16), None);
    }

    #[test]
    fn cropped_pixels_are_identical() {
        for (pix, size) in [("yuvj420p", "608x1080"), ("yuvj422p", "608x1080"), ("yuvj444p", "608x1080")] {
            let source = jpeg(&format!("testsrc2=s={size},pad=1920:1080:656:0:black"), pix);
            let c = crop_jpeg(&source).expect("tiene barras");
            assert_eq!((c.width, c.height, c.blank), (608, 1080, false));
            assert!(pixels(&c.jpeg, "null") == pixels(&source, "crop=608:1080:656:0"), "{pix}");
            assert!(tables(&c.jpeg).iter().all(|id| id & 15 < 2), "{pix}: Windows no lo reproduce");
        }
    }

    /// Números de las tablas de Huffman (tipo << 4 | número) de la cabecera.
    fn tables(jpeg: &[u8]) -> Vec<u8> {
        let (mut i, mut ids) = (2, vec![]);
        while jpeg[i + 1] != 0xda {
            let end = i + 2 + u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
            let mut b = if jpeg[i + 1] == 0xc4 { &jpeg[i + 4..end] } else { &[] };
            while b.len() > 16 {
                ids.push(b[0]);
                b = &b[17 + b[1..17].iter().map(|&n| n as usize).sum::<usize>()..];
            }
            i = end;
        }
        ids
    }

    #[test]
    fn preview_frames_line_up_with_the_blocks() {
        for (size, scale, inner, expected) in [("3840x2160", "scale=960:-2,", "1216x2160:1312", (304, 540)), ("1280x720", "", "405x720:438", (400, 720))] {
            let (wh, x) = inner.split_once(':').unwrap();
            let pad = size.replace('x', ":");
            let filter = format!("testsrc2=s={wh},format=yuvj444p,pad={pad}:{x}:0:black,{scale}{}", crate::CAMERA_PREVIEW_SCALE);
            let c = crop_jpeg(&jpeg(&filter, "yuvj420p")).expect(size);
            assert_eq!((c.width, c.height), expected);
        }
    }

    #[test]
    fn horizontal_and_dark_frames() {
        assert!(crop_jpeg(&jpeg("testsrc2=s=1920x1080", "yuvj420p")).is_none());
        // Algo en una barra, aunque sea poco: no se recorta.
        assert!(crop_jpeg(&jpeg("testsrc2=s=608x1080,pad=1920:1080:656:0:black,drawbox=x=100:y=900:w=6:h=6:c=white:t=fill", "yuvj420p")).is_none());
        assert!(crop_jpeg(&jpeg("color=black:s=1920x1080", "yuvj420p")).unwrap().blank);
        assert!(crop_jpeg(b"\xff\xd8 basura").is_none());
    }

    /// Video de 2 s con sonido y la imagen vertical al centro; `turn` la gira a mitad.
    fn video(name: &str, codec: &[&str], turn: bool) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("grabador-{}-{name}", std::process::id()));
        let turn = if turn { ",drawbox=c=white:t=fill:enable='gt(t,1.5)'" } else { "" };
        let ok = hidden(&ffmpeg().unwrap())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("testsrc2=s=608x1080:d=2,pad=1920:1080:656:0:black{turn}")])
            .args(["-f", "lavfi", "-i", "sine=d=2", "-metadata", "comment=grabador-filtro=1.00;cine:noir"])
            .args(codec)
            .arg(&path)
            .status();
        assert!(ok.unwrap().success());
        path
    }

    /// Huella de cada cuadro, con su tiempo.
    fn frames(path: &Path, args: &[&str]) -> String {
        let out = hidden(&ffmpeg().unwrap()).args(["-v", "error", "-i"]).arg(path).args(args).args(["-f", "framemd5", "-"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn crops_videos_without_touching_the_rest() {
        let mjpeg = ["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-q:v", "3"];
        let h264 = ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"];
        for (name, codec) in [("a.mov", &mjpeg[..]), ("b.mp4", &h264[..])] {
            let path = video(name, codec, false);
            let crop = "crop=608:1080:656:0";
            // Tiempos en milésimas; el H.264 se recodifica, así que sus píxeles no son idénticos.
            let look = |vf: &str| frames(&path, &["-map", "0:v", "-fps_mode", "passthrough", "-enc_time_base", "1:1000", "-vf", vf]);
            let sound = || frames(&path, &["-map", "0:a", "-c", "copy"]);
            let times = |f: &str| f.lines().map(|l| l.split(',').nth(2).unwrap().trim().to_string()).collect::<Vec<_>>();
            let (video_before, audio_before) = (look(crop), sound());
            assert_eq!(crop_video(&path, "libx264"), Ok(true), "{name}");
            let (video_after, audio_after) = (look("null"), sound());
            let width = mov::size(&path).unwrap().0;
            let again = crop_video(&path, "libx264");
            let _ = std::fs::remove_file(&path);
            assert!(audio_before == audio_after, "{name}");
            assert_eq!(times(&video_before), times(&video_after), "{name}");
            assert!(name == "b.mp4" || video_before == video_after, "{name}");
            assert_eq!(width, 608);
            assert_eq!(again, Ok(false));
        }
    }

    #[test]
    fn a_camera_turned_midway_stays_whole() {
        let path = video("c.mov", &["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-q:v", "3"], true);
        let before = std::fs::read(&path).unwrap();
        let cropped = crop_video(&path, "libx264");
        let after = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(cropped, Ok(false));
        assert!(before == after);
    }
}
