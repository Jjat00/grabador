//! Lo justo del formato MOV/MP4 para cambiar el tamaño de la imagen sin
//! recodificar (ver [`crate::vertical`]): los tiempos, el audio y las etiquetas
//! quedan tal cual.

use crate::vertical::{crop_jpeg, Cropped};
use crate::Result;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

/// Lo que se lee del video por vuelta.
const BATCH: usize = 64 << 20;

struct Movie {
    file: File,
    /// La caja `ftyp`, completa.
    ftyp: Vec<u8>,
    moov: Vec<u8>,
    moov_at: u64,
}

struct Chunk {
    track: usize,
    index: usize,
    offset: u64,
    sizes: Vec<u32>,
    first_sample: usize,
}

const BROKEN: &str = "El video no tiene la estructura esperada";

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4).map(|v| u32::from_be_bytes(v.try_into().unwrap())).ok_or(BROKEN.into())
}

fn put(b: &mut [u8], at: usize, bytes: &[u8]) -> Result<()> {
    b.get_mut(at..at + bytes.len()).ok_or(BROKEN)?.copy_from_slice(bytes);
    Ok(())
}

/// Contenido de las cajas de tipo `kind` dentro de `within`.
fn boxes(b: &[u8], within: Range<usize>, kind: &[u8; 4]) -> Vec<Range<usize>> {
    let (mut at, mut found) = (within.start, vec![]);
    while let Ok(size) = u32_at(b, at) {
        let end = at + size as usize;
        if size < 8 || end > within.end {
            break;
        }
        if &b[at + 4..at + 8] == kind {
            found.push(at + 8..end);
        }
        at = end;
    }
    found
}

/// Baja por una ruta de cajas; la primera de cada tipo.
fn find(b: &[u8], from: &Range<usize>, path: &[&[u8; 4]]) -> Result<Range<usize>> {
    path.iter().try_fold(from.clone(), |r, kind| boxes(b, r, kind).into_iter().next().ok_or(BROKEN.into()))
}

const STBL: [&[u8; 4]; 3] = [b"mdia", b"minf", b"stbl"];

impl Movie {
    fn open(path: &Path) -> Result<Self> {
        let e = |e: std::io::Error| e.to_string();
        let mut file = File::open(path).map_err(e)?;
        let total = file.metadata().map_err(e)?.len();
        let (mut at, mut ftyp, mut moov, mut moov_at) = (0u64, vec![], vec![], 0);
        while at + 8 <= total {
            let mut head = [0u8; 16];
            file.seek(SeekFrom::Start(at)).map_err(e)?;
            let n = file.read(&mut head).map_err(e)?;
            let size = match u32_at(&head, 0)? as u64 {
                1 if n == 16 => u64::from_be_bytes(head[8..].try_into().unwrap()),
                0 => total - at,
                s => s,
            };
            if size < 8 || at + size > total {
                return Err(BROKEN.into());
            }
            if [b"ftyp", b"moov"].iter().any(|k| head[4..8] == k[..]) {
                let mut data = vec![0; size as usize];
                file.seek(SeekFrom::Start(at)).map_err(e)?;
                file.read_exact(&mut data).map_err(e)?;
                if &head[4..8] == b"ftyp" { ftyp = data } else { (moov, moov_at) = (data, at) }
            }
            at += size;
        }
        if moov.is_empty() { Err(BROKEN.into()) } else { Ok(Self { file, ftyp, moov, moov_at }) }
    }

    fn tracks(&self) -> Vec<Range<usize>> {
        boxes(&self.moov, 8..self.moov.len(), b"trak")
    }

    fn video(&self) -> Result<Range<usize>> {
        let is_video = |t: &Range<usize>| find(&self.moov, t, &[b"mdia", b"hdlr"]).is_ok_and(|h| self.moov.get(h.start + 8..h.start + 12) == Some(b"vide"));
        self.tracks().into_iter().find(is_video).ok_or(BROKEN.into())
    }

    fn table(&self, track: &Range<usize>, kind: &[u8; 4]) -> Result<Range<usize>> {
        find(&self.moov, &find(&self.moov, track, &STBL)?, &[kind])
    }

    /// Dónde empieza la descripción del video (`stsd`, primera entrada).
    fn description(&self) -> Result<usize> {
        Ok(self.table(&self.video()?, b"stsd")?.start + 8)
    }

    fn set_width(&mut self, width: u32) -> Result<()> {
        let (video, description) = (self.video()?, self.description()?);
        put(&mut self.moov, description + 32, &(width as u16).to_be_bytes())?;
        let fixed = (width << 16).to_be_bytes();
        let tkhd = find(&self.moov, &video, &[b"tkhd"])?;
        let v1 = self.moov[tkhd.start] == 1;
        put(&mut self.moov, tkhd.start + if v1 { 88 } else { 76 }, &fixed)?;
        for kind in [b"clef", b"prof", b"enof"] {
            if let Ok(r) = find(&self.moov, &video, &[b"tapt", kind]) {
                put(&mut self.moov, r.start + 4, &fixed)?;
            }
        }
        Ok(())
    }

    /// (tabla, si las posiciones son de 64 bits)
    fn offsets(&self, track: &Range<usize>) -> Result<(Range<usize>, bool)> {
        match self.table(track, b"co64") {
            Ok(t) => Ok((t, true)),
            Err(_) => Ok((self.table(track, b"stco")?, false)),
        }
    }

    /// Los trozos de todas las pistas, en el orden del archivo.
    fn chunks(&self) -> Result<Vec<Chunk>> {
        let b = &self.moov;
        let mut all = vec![];
        for (track, range) in self.tracks().iter().enumerate() {
            let (offsets, wide) = self.offsets(range)?;
            let (sizes, map) = (self.table(range, b"stsz")?.start, self.table(range, b"stsc")?.start);
            let (fixed, runs) = (u32_at(b, sizes + 4)?, u32_at(b, map + 4)? as usize);
            let (mut sample, mut run) = (0usize, 0usize);
            for index in 0..u32_at(b, offsets.start + 4)? as usize {
                while run + 1 < runs && u32_at(b, map + 8 + (run + 1) * 12)? as usize <= index + 1 {
                    run += 1;
                }
                let count = u32_at(b, map + 8 + run * 12 + 4)? as usize;
                let size = |s: usize| if fixed > 0 { Ok(fixed) } else { u32_at(b, sizes + 12 + s * 4) };
                let offset = if wide {
                    (u32_at(b, offsets.start + 8 + index * 8)? as u64) << 32 | u32_at(b, offsets.start + 12 + index * 8)? as u64
                } else {
                    u32_at(b, offsets.start + 8 + index * 4)? as u64
                };
                all.push(Chunk { track, index, offset, sizes: (sample..sample + count).map(size).collect::<Result<_>>()?, first_sample: sample });
                sample += count;
            }
        }
        all.sort_by_key(|c| c.offset);
        Ok(all)
    }

    fn read(&mut self, at: u64, size: usize) -> Result<Vec<u8>> {
        let mut data = vec![0; size];
        self.file.seek(SeekFrom::Start(at)).and_then(|_| self.file.read_exact(&mut data)).map_err(|e| e.to_string())?;
        Ok(data)
    }
}

/// Códec del video ("jpeg", "avc1"...).
pub fn codec(path: &Path) -> Result<String> {
    let m = Movie::open(path)?;
    let at = m.description()?;
    Ok(String::from_utf8_lossy(m.moov.get(at + 4..at + 8).ok_or(BROKEN)?).into())
}

pub fn size(path: &Path) -> Result<(u32, u32)> {
    let m = Movie::open(path)?;
    let both = u32_at(&m.moov, m.description()? + 32)?;
    Ok((both >> 16, both & 0xffff))
}

/// Cambia el ancho anotado en el archivo; el del video ya tiene que ser ese.
pub fn set_width(path: &Path, width: u32) -> Result<()> {
    let mut m = Movie::open(path)?;
    m.set_width(width)?;
    let mut file = File::options().write(true).open(path).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(m.moov_at)).and_then(|_| file.write_all(&m.moov)).map_err(|e| e.to_string())
}

/// `tmp` toma el lugar de `video` si todo salió bien; si no, se borra.
pub fn replace(tmp: &Path, video: &Path, done: Result<()>) -> Result<()> {
    let done = done.and_then(|()| fs::rename(tmp, video).map_err(|e| e.to_string()));
    if done.is_err() {
        let _ = fs::remove_file(tmp);
    }
    done
}

/// Quita las barras a todos los cuadros de un video MJPEG. Si alguno no las tiene
/// (se giró la cámara a mitad), no cambia nada y devuelve `false`.
pub fn rewrite_jpegs(path: &Path) -> Result<bool> {
    let mut movie = Movie::open(path)?;
    let chunks = movie.chunks()?;
    let video = movie.video()?;
    let track = movie.tracks().iter().position(|t| *t == video).ok_or(BROKEN)?;
    if u32_at(&movie.moov, movie.table(&video, b"stsz")?.start + 4)? != 0 {
        return Err(BROKEN.into());
    }

    // Unos cuadros repartidos bastan para descartar un video horizontal al instante.
    let frames: Vec<&Chunk> = chunks.iter().filter(|c| c.track == track && !c.sizes.is_empty()).collect();
    let mut width = None;
    for i in 0..12.min(frames.len()) {
        let c = frames[i * frames.len() / 12.min(frames.len())];
        match crop_jpeg(&movie.read(c.offset, c.sizes[0] as usize)?) {
            None => return Ok(false),
            Some(c) if !c.blank => width = Some(c.width),
            _ => {}
        }
    }
    let Some(width) = width else { return Ok(false) };

    let tmp = path.with_extension("vertical.mov");
    let mut complete = true;
    let done = write_cropped(&mut movie, &chunks, track, width, &tmp, &mut complete);
    if !complete {
        let _ = fs::remove_file(&tmp);
        return Ok(false);
    }
    replace(&tmp, path, done).map(|()| true)
}

fn write_cropped(movie: &mut Movie, chunks: &[Chunk], track: usize, width: u32, dest: &Path, complete: &mut bool) -> Result<()> {
    let e = |e: std::io::Error| e.to_string();
    let mut out = File::create(dest).map_err(e)?;
    let data_at = movie.ftyp.len() as u64;
    out.write_all(&movie.ftyp).and_then(|()| out.write_all(b"\0\0\0\x01mdat\0\0\0\0\0\0\0\0")).map_err(e)?;
    let mut at = data_at + 16;
    let tracks = movie.tracks();
    let tables = tracks.iter().map(|t| movie.offsets(t)).collect::<Result<Vec<_>>>()?;
    let sizes = movie.table(&tracks[track], b"stsz")?.start + 12;

    let mut rest = chunks;
    while !rest.is_empty() {
        // Una tanda: se lee de corrido, se recorta en paralelo y se escribe de corrido.
        let (mut n, mut bytes) = (0, 0);
        while n < rest.len() && (n == 0 || bytes < BATCH) {
            bytes += rest[n].sizes.iter().map(|&s| s as usize).sum::<usize>();
            n += 1;
        }
        let (batch, later) = rest.split_at(n);
        rest = later;
        let mut data = vec![];
        for c in batch {
            data.push(movie.read(c.offset, c.sizes.iter().map(|&s| s as usize).sum())?);
        }
        let mut frames: Vec<&[u8]> = vec![];
        for (c, d) in batch.iter().zip(&data).filter(|(c, _)| c.track == track) {
            let mut d = &d[..];
            for &s in &c.sizes {
                let (frame, next) = d.split_at(s as usize);
                frames.push(frame);
                d = next;
            }
        }
        let Some(cropped) = crop_all(&frames, width) else {
            *complete = false;
            return Ok(());
        };
        let mut cropped = cropped.into_iter();
        for (c, d) in batch.iter().zip(&data) {
            let (table, wide) = &tables[c.track];
            if *wide {
                put(&mut movie.moov, table.start + 8 + c.index * 8, &at.to_be_bytes())?;
            } else {
                put(&mut movie.moov, table.start + 8 + c.index * 4, &u32::try_from(at).map_err(|_| BROKEN)?.to_be_bytes())?;
            }
            if c.track != track {
                out.write_all(d).map_err(e)?;
                at += d.len() as u64;
                continue;
            }
            for (i, frame) in cropped.by_ref().take(c.sizes.len()).enumerate() {
                out.write_all(&frame.jpeg).map_err(e)?;
                at += frame.jpeg.len() as u64;
                put(&mut movie.moov, sizes + (c.first_sample + i) * 4, &(frame.jpeg.len() as u32).to_be_bytes())?;
            }
        }
    }
    movie.set_width(width)?;
    out.write_all(&movie.moov).map_err(e)?;
    out.seek(SeekFrom::Start(data_at + 8)).and_then(|_| out.write_all(&(at - data_at).to_be_bytes())).map_err(e)
}

/// `None` si algún cuadro no tiene las barras.
fn crop_all(frames: &[&[u8]], width: u32) -> Option<Vec<Cropped>> {
    if frames.is_empty() {
        return Some(vec![]);
    }
    // La mitad de los núcleos: el equipo sigue respondiendo mientras se guarda.
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8);
    std::thread::scope(|s| {
        let parts: Vec<_> = frames
            .chunks(frames.len().div_ceil(threads))
            .map(|part| s.spawn(move || part.iter().map(|f| crop_jpeg(f).filter(|c| c.width == width)).collect::<Option<Vec<_>>>()))
            .collect();
        parts.into_iter().map(|p| p.join().ok().flatten()).collect::<Option<Vec<_>>>()
    })
    .map(|parts| parts.into_iter().flatten().collect())
}
