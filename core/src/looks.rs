//! Filtros de color (LUT 3D): unos de cine incluidos y los `.cube` del usuario.
//!
//! Nunca se queman en la grabación (a 4K no alcanza el tiempo real y no se
//! podría deshacer): se ven en vivo, el archivo queda anotado con el elegido
//! ([`Look::to_tag`]) y se aplican al exportar desde el editor.

use crate::{env_path, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Grupos incluidos: prefijo del id, nombre y recetas.
const BUILT_IN: [(&str, &str, &[Grade]); 2] = [("podcast:", "Podcast y tutoriales", &PODCAST), ("cine:", "Cine", &CINE)];
const SIZE: usize = 33;
/// Carpetas dentro de `Videos/LUTs` que se recorren.
const MAX_DEPTH: usize = 4;

/// Filtro elegido y su intensidad (0-1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub id: String,
    pub strength: f64,
}

impl Look {
    /// Texto que se guarda en el comentario del archivo de video.
    pub fn to_tag(&self) -> String {
        format!("grabador-filtro={:.2};{}", self.strength, self.id)
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        let (strength, id) = tag.strip_prefix("grabador-filtro=")?.split_once(';')?;
        Some(Self { id: id.into(), strength: strength.parse().ok()? })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct LookInfo {
    /// `cine:nombre`, `podcast:nombre`, o la ruta del `.cube` dentro de la carpeta de LUTs.
    pub id: String,
    pub name: String,
    pub group: String,
    /// Convierte material D-Log: sobre video normal quema la imagen.
    pub log: bool,
}

/// Tabla de color en el orden de los `.cube`: el rojo es el que más rápido cambia.
pub struct Lut {
    pub size: usize,
    pub data: Vec<[f32; 3]>,
}

/// Carpeta donde el usuario pone sus `.cube`.
pub fn folder() -> PathBuf {
    env_path("USERPROFILE").join("Videos").join("LUTs")
}

pub fn list() -> Vec<LookInfo> {
    let mut out: Vec<LookInfo> = BUILT_IN
        .iter()
        .flat_map(|(prefix, group, grades)| grades.iter().map(move |g| (prefix, group, g)))
        .map(|(prefix, group, g)| LookInfo { id: format!("{prefix}{}", g.id), name: g.name.into(), group: group.to_string(), log: false })
        .collect();
    let mut files = vec![];
    collect(&folder(), MAX_DEPTH, &mut files);
    files.sort();
    out.extend(files.iter().filter_map(|f| describe(f.strip_prefix(folder()).ok()?)));
    out
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    for path in fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        if path.is_dir() && depth > 0 {
            collect(&path, depth - 1, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube")) {
            out.push(path);
        }
    }
}

fn describe(relative: &Path) -> Option<LookInfo> {
    let file = relative.file_stem()?.to_string_lossy().replace('_', " ");
    let group = relative.parent().map(|p| p.to_string_lossy().into_owned()).filter(|p| !p.is_empty());
    let lower = file.to_lowercase();
    // «DJI OSMO Pocket 3 Autumn Pro» → «Autumn Pro»: el grupo ya dice el resto.
    let mut name = file.trim();
    for prefix in ["DJI ", "OSMO ", "Pocket 3 ", "Pocket 4 ", "Action 4 ", "Action 5 Pro ", "Rec709 "] {
        name = name.strip_prefix(prefix).unwrap_or(name);
    }
    for suffix in [" D65", " LUT"] {
        name = name.strip_suffix(suffix).unwrap_or(name);
    }
    Some(LookInfo {
        id: relative.to_string_lossy().replace('\\', "/"),
        name: name.replace(" LUT ", " "),
        group: group.unwrap_or_else(|| "Mis LUTs".into()),
        log: ["d-log", "dlog", "log to ", "log2"].iter().any(|k| lower.contains(k)),
    })
}

pub fn load(id: &str) -> Result<Lut> {
    if let Some((name, grades)) = BUILT_IN.iter().find_map(|(prefix, _, grades)| Some((id.strip_prefix(prefix)?, grades))) {
        let grade = grades.iter().find(|g| g.id == name).ok_or_else(|| format!("No existe el filtro {name}"))?;
        return Ok(grade.lut());
    }
    // El id puede venir de un proyecto o de un video ajeno: nada fuera de la carpeta.
    if id.split(['/', '\\']).any(|p| p == ".." || p.contains(':')) || id.starts_with(['/', '\\']) {
        return Err(format!("Filtro no válido: {id}"));
    }
    let bytes = fs::read(folder().join(id)).map_err(|_| format!("No se encontró el filtro {id} en Videos\\LUTs"))?;
    parse(&String::from_utf8_lossy(&bytes)).ok_or_else(|| format!("El filtro {id} no es un LUT 3D que se pueda usar"))
}

fn parse(text: &str) -> Option<Lut> {
    let mut size = 0;
    let mut data = vec![];
    for line in text.lines().map(str::trim) {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("LUT_3D_SIZE") => size = words.next()?.parse().ok()?,
            Some("LUT_1D_SIZE") => return None,
            // Otros rangos de entrada son de material log o HDR.
            Some("DOMAIN_MIN") if words.any(|w| w.parse() != Ok(0.0f32)) => return None,
            Some("DOMAIN_MAX") if words.any(|w| w.parse() != Ok(1.0f32)) => return None,
            Some("LUT_3D_INPUT_RANGE") if words.next()?.parse() != Ok(0.0f32) || words.next()?.parse() != Ok(1.0f32) => return None,
            Some(w) => {
                if let Ok(r) = w.parse::<f32>() {
                    data.push([r, words.next()?.parse().ok()?, words.next()?.parse().ok()?]);
                }
            }
            None => {}
        }
    }
    ((2..=129).contains(&size) && data.len() == size * size * size).then_some(Lut { size, data })
}

impl Lut {
    /// Mezcla con la imagen original: 0 no cambia nada, 1 es el filtro completo.
    fn blend(&mut self, strength: f64) {
        let (n, k) = (self.size, strength.clamp(0.0, 1.0) as f32);
        for (i, out) in self.data.iter_mut().enumerate() {
            for (c, index) in [i % n, i / n % n, i / n / n].into_iter().enumerate() {
                let original = index as f32 / (n - 1) as f32;
                out[c] = original + (out[c] - original) * k;
            }
        }
    }
}

/// Escribe el filtro ya mezclado como `.cube` para ffmpeg.
pub fn write_cube(look: &Look, file: &Path) -> Result<()> {
    let mut lut = load(&look.id)?;
    lut.blend(look.strength);
    let mut text = format!("LUT_3D_SIZE {}\n", lut.size);
    for [r, g, b] in &lut.data {
        text += &format!("{r:.6} {g:.6} {b:.6}\n");
    }
    fs::write(file, text).map_err(|e| e.to_string())
}

// ---------- filtros incluidos ----------

/// Receta de un filtro. Los tintes se suman: `shadows` a lo oscuro y
/// `highlights` a lo claro.
struct Grade {
    id: &'static str,
    name: &'static str,
    contrast: f32,
    saturation: f32,
    /// Negros levantados, como película revelada.
    fade: f32,
    shadows: [f32; 3],
    highlights: [f32; 3],
    /// Luz de los tonos medios (la cara): 1 no cambia, más aclara.
    light: f32,
    /// Suaviza lo más claro: brillos de la piel, ventanas y focos.
    soft: f32,
    /// Color de lo muy saturado que no es piel (luces LED): 1 no cambia.
    led: f32,
    /// Cuánto se cuida la piel (0-1): casi no recibe el tinte, y si una luz LED
    /// la puso rosada vuelve hacia su tono.
    skin: f32,
}

/// Sin cuidado especial de la piel ni de las luces.
const PLAIN: Grade = Grade {
    id: "", name: "", contrast: 0.0, saturation: 1.0, fade: 0.0, shadows: [0.0; 3], highlights: [0.0; 3],
    light: 1.0, soft: 0.0, led: 1.0, skin: 0.0,
};

/// Para una persona hablando a cámara en interior, con luz natural o LED.
const PODCAST: [Grade; 8] = [
    Grade { id: "piel-natural", name: "Piel natural", contrast: 0.12, light: 1.08, soft: 0.2, led: 0.85, skin: 1.0, highlights: [0.012, 0.004, -0.012], ..PLAIN },
    Grade { id: "estudio-calido", name: "Estudio cálido", contrast: 0.25, light: 1.05, soft: 0.25, led: 0.8, skin: 0.8, shadows: [0.015, 0.0, -0.015], highlights: [0.05, 0.02, -0.045], ..PLAIN },
    Grade { id: "estudio-oscuro", name: "Estudio oscuro", contrast: 0.55, saturation: 0.92, light: 0.82, soft: 0.2, led: 0.85, skin: 0.9, shadows: [-0.015, 0.0, 0.02], ..PLAIN },
    Grade { id: "entrevista", name: "Entrevista de cine", contrast: 0.32, saturation: 0.95, light: 1.02, soft: 0.25, led: 0.8, skin: 1.0, shadows: [-0.045, 0.01, 0.04], highlights: [0.03, 0.01, -0.03], ..PLAIN },
    Grade { id: "luz-de-ventana", name: "Luz de ventana", contrast: 0.05, saturation: 0.96, light: 1.2, soft: 0.35, led: 0.7, skin: 0.9, fade: 0.015, shadows: [-0.01, 0.0, 0.015], ..PLAIN },
    Grade { id: "tutorial", name: "Tutorial nítido", contrast: 0.35, saturation: 1.05, light: 1.15, soft: 0.15, led: 0.9, skin: 0.9, ..PLAIN },
    Grade { id: "led-suave", name: "LED suave", contrast: 0.2, light: 1.05, soft: 0.25, led: 0.25, skin: 1.0, ..PLAIN },
    Grade { id: "bn-retrato", name: "Blanco y negro retrato", contrast: 0.3, saturation: 0.0, light: 1.1, soft: 0.25, fade: 0.01, ..PLAIN },
];

const CINE: [Grade; 8] = [
    Grade { id: "teal-orange", name: "Teal & Orange", contrast: 0.35, saturation: 1.08, shadows: [-0.07, 0.02, 0.06], highlights: [0.07, 0.015, -0.07], ..PLAIN },
    Grade { id: "bleach-bypass", name: "Bleach Bypass", contrast: 0.75, saturation: 0.45, shadows: [-0.01, 0.0, 0.015], highlights: [0.01, 0.01, 0.0], ..PLAIN },
    Grade { id: "noir", name: "Noir", contrast: 0.6, saturation: 0.0, ..PLAIN },
    Grade { id: "dorado", name: "Hora dorada", contrast: 0.2, saturation: 1.1, fade: 0.01, shadows: [0.03, 0.0, -0.03], highlights: [0.09, 0.035, -0.08], ..PLAIN },
    Grade { id: "noche", name: "Noche americana", contrast: 0.3, saturation: 0.65, shadows: [-0.06, -0.02, 0.07], highlights: [-0.09, -0.02, 0.05], ..PLAIN },
    Grade { id: "retro", name: "Retro 70", contrast: 0.1, saturation: 0.8, fade: 0.07, shadows: [0.03, 0.005, -0.01], highlights: [0.05, 0.025, -0.07], ..PLAIN },
    Grade { id: "pastel", name: "Pastel", contrast: -0.25, saturation: 0.85, fade: 0.05, shadows: [0.03, 0.01, 0.03], highlights: [0.04, 0.02, 0.0], ..PLAIN },
    Grade { id: "ciencia-ficcion", name: "Verde sci-fi", contrast: 0.45, saturation: 0.7, shadows: [-0.05, 0.035, -0.01], highlights: [-0.03, 0.045, -0.03], ..PLAIN },
];

/// Tono de la piel, en grados: el mismo en todas las personas; cambian la luz y la saturación.
const SKIN_HUE: f32 = 20.0;

/// De 0 a 1 entre `a` y `b`, sin esquinas.
fn ramp(a: f32, b: f32, v: f32) -> f32 {
    let t = ((v - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Tono respecto al de la piel (-180 a 180 grados) y saturación (0-1).
fn hue_from_skin([r, g, b]: [f32; 3]) -> (f32, f32) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0);
    }
    let sector = if max == r { (g - b) / d } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
    ((sector * 60.0 - SKIN_HUE + 540.0).rem_euclid(360.0) - 180.0, d / max)
}

/// Cuánto se parece un color a la piel (0-1).
fn skin_like(hue: f32, saturation: f32) -> f32 {
    (1.0 - ramp(18.0, 48.0, hue.abs())) * ramp(0.04, 0.16, saturation) * (1.0 - 0.7 * ramp(0.65, 0.9, saturation))
}

/// Gira el tono de un color `degrees` grados sin cambiar su gris.
fn turn(rgb: [f32; 3], degrees: f32) -> [f32; 3] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let mean = (rgb[0] + rgb[1] + rgb[2]) / 3.0;
    let side = sin / 3f32.sqrt();
    [0, 1, 2].map(|c| mean + (rgb[c] - mean) * cos + (rgb[(c + 2) % 3] - rgb[(c + 1) % 3]) * side)
}

impl Grade {
    fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let light = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let l = light(rgb);
        let (hue, strong) = hue_from_skin(rgb);
        let likeness = skin_like(hue, strong);
        let skin = likeness * self.skin;
        let led = 1.0 + (self.led - 1.0) * ramp(0.12, 0.45, strong) * (1.0 - likeness);
        let saturation = self.saturation * led;
        let rgb = turn(rgb, -hue * 0.4 * skin).map(|v| self.curve(v));
        let gray = light(rgb);
        let mut out = [0.0; 3];
        for c in 0..3 {
            let v = gray + (rgb[c] - gray) * saturation;
            // El tinte se apaga en negro y blanco puros: los extremos quedan limpios.
            let tint = self.shadows[c] * (1.0 - l).powi(2) * (l * 6.0).min(1.0) + self.highlights[c] * l * ((1.0 - l) * 4.0).min(1.0);
            out[c] = (self.fade + (v + tint * (1.0 - 0.6 * skin)) * (1.0 - self.fade)).clamp(0.0, 1.0);
        }
        out
    }

    /// Luz de los medios, curva en S (o su inversa, si `contrast` es negativo) y claros suaves.
    fn curve(&self, v: f32) -> f32 {
        let v = v.clamp(0.0, 1.0).powf(1.0 / self.light);
        let v = v + (v * v * (3.0 - 2.0 * v) - v) * self.contrast;
        let over = (v - 0.6).max(0.0);
        v - self.soft * over * over / 0.8
    }

    fn lut(&self) -> Lut {
        let at = |i: usize| i as f32 / (SIZE - 1) as f32;
        let data = (0..SIZE.pow(3)).map(|i| self.apply([at(i % SIZE), at(i / SIZE % SIZE), at(i / SIZE / SIZE)])).collect();
        Lut { size: SIZE, data }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_survives_a_round_trip() {
        let look = Look { id: "DJI Pocket 3 Looks/Autumn; Pro.cube".into(), strength: 0.8 };
        assert_eq!(Look::from_tag(&look.to_tag()), Some(look));
        assert_eq!(Look::from_tag("un comentario cualquiera"), None);
    }

    #[test]
    fn parses_cube_files() {
        let body = "0 0 0\r\n1 0 0\r\n0 1 0\r\n1 1 0\r\n0 0 1\r\n1 0 1\r\n0 1 1\r\n1 1 1\r\n";
        let lut = parse(&format!("#x\r\nTITLE \"a\"\r\nLUT_3D_SIZE 2\r\nDOMAIN_MAX 1.0 1.0 1.0\r\n{body}")).unwrap();
        assert_eq!((lut.size, lut.data[1]), (2, [1.0, 0.0, 0.0]));
        assert!(parse(&format!("LUT_3D_SIZE 3\n{body}")).is_none()); // incompleto
        assert!(parse(&format!("LUT_3D_SIZE 2\nDOMAIN_MAX 4 4 4\n{body}")).is_none());
    }

    #[test]
    fn strength_zero_changes_nothing() {
        let mut lut = load("cine:teal-orange").unwrap();
        lut.blend(0.0);
        let i = 5 + 10 * SIZE + 20 * SIZE * SIZE;
        for (value, index) in lut.data[i].iter().zip([5, 10, 20]) {
            assert!((value - index as f32 / 32.0).abs() < 1e-5);
        }
    }

    #[test]
    fn built_in_looks_keep_order_and_gray() {
        for g in BUILT_IN.iter().flat_map(|(_, _, grades)| *grades) {
            let grays: Vec<f32> = (0..=20).map(|i| g.apply([i as f32 / 20.0; 3])[1]).collect();
            assert!(grays.windows(2).all(|w| w[1] >= w[0]), "{} invierte tonos: {grays:?}", g.id);
        }
        let noir = load("cine:noir").unwrap();
        assert!(noir.data.iter().all(|c| (c[0] - c[2]).abs() < 1e-5));
    }

    #[test]
    fn podcast_looks_care_for_skin_and_tame_leds() {
        let look = |id: &str| PODCAST.iter().find(|g| g.id == id).unwrap();
        // Claras y oscuras, y con algo de luz rosada encima: siguen siendo piel.
        for face in [[0.90, 0.72, 0.62], [0.78, 0.57, 0.46], [0.45, 0.30, 0.22], [0.80, 0.56, 0.56]] {
            for g in PODCAST.iter().filter(|g| g.saturation > 0.0) {
                let (hue, _) = hue_from_skin(g.apply(face));
                assert!(hue.abs() < hue_from_skin(face).0.abs().max(10.0), "{}: {face:?} queda a {hue}°", g.id);
            }
        }
        let purple = [0.55, 0.25, 0.95];
        assert!(hue_from_skin(look("led-suave").apply(purple)).1 < hue_from_skin(purple).1 * 0.7);
    }

    /// Un salto entre dos colores vecinos se vería como una mancha en la cara.
    #[test]
    fn built_in_looks_have_no_jumps() {
        for g in BUILT_IN.iter().flat_map(|(_, _, grades)| *grades) {
            let lut = g.lut();
            for (i, a) in lut.data.iter().enumerate() {
                for (step, last) in [(1, i % SIZE), (SIZE, i / SIZE % SIZE), (SIZE * SIZE, i / SIZE / SIZE)] {
                    if last + 1 < SIZE {
                        let jump = (0..3).map(|c| (lut.data[i + step][c] - a[c]).abs()).fold(0.0, f32::max);
                        assert!(jump < 0.13, "{}: salto de {jump} en {i}", g.id);
                    }
                }
            }
        }
    }

    #[test]
    fn names_and_paths() {
        let d = |p: &str| describe(Path::new(p)).unwrap();
        assert_eq!(d("DJI Pocket 3 Looks/DJI OSMO Pocket 3 Autumn Pro.cube").name, "Autumn Pro");
        assert_eq!(d("x/Rec709_Kodak_2383_D65.cube").name, "Kodak 2383");
        assert!(d("DJI Osmo Pocket 4/DJI OSMO Pocket 4 D-Log to Rec.709 V1.0.cube").log && !d("a.cube").log);
        for bad in ["../x.cube", "C:/x.cube", "/x.cube", "a/..\\b.cube"] {
            assert!(load(bad).is_err_and(|e| e.contains("no válido")), "{bad}");
        }
    }
}
