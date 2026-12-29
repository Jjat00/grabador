//! Filtros de color (LUT 3D): unos de cine incluidos y los `.cube` del usuario.
//!
//! Nunca se queman en la grabación (a 4K no alcanza el tiempo real y no se
//! podría deshacer): se ven en vivo, el archivo queda anotado con el elegido
//! ([`Look::to_tag`]) y se aplican al exportar desde el editor.

use crate::{env_path, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const BUILT_IN: &str = "cine:";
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
    /// `cine:nombre`, o la ruta del `.cube` dentro de la carpeta de LUTs.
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
    let mut out: Vec<LookInfo> = GRADES
        .iter()
        .map(|g| LookInfo { id: format!("{BUILT_IN}{}", g.id), name: g.name.into(), group: "Cine".into(), log: false })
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
    if let Some(name) = id.strip_prefix(BUILT_IN) {
        let grade = GRADES.iter().find(|g| g.id == name).ok_or_else(|| format!("No existe el filtro {name}"))?;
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
}

const GRADES: [Grade; 8] = [
    Grade { id: "teal-orange", name: "Teal & Orange", contrast: 0.35, saturation: 1.08, fade: 0.0, shadows: [-0.07, 0.02, 0.06], highlights: [0.07, 0.015, -0.07] },
    Grade { id: "bleach-bypass", name: "Bleach Bypass", contrast: 0.75, saturation: 0.45, fade: 0.0, shadows: [-0.01, 0.0, 0.015], highlights: [0.01, 0.01, 0.0] },
    Grade { id: "noir", name: "Noir", contrast: 0.6, saturation: 0.0, fade: 0.0, shadows: [0.0; 3], highlights: [0.0; 3] },
    Grade { id: "dorado", name: "Hora dorada", contrast: 0.2, saturation: 1.1, fade: 0.01, shadows: [0.03, 0.0, -0.03], highlights: [0.09, 0.035, -0.08] },
    Grade { id: "noche", name: "Noche americana", contrast: 0.3, saturation: 0.65, fade: 0.0, shadows: [-0.06, -0.02, 0.07], highlights: [-0.09, -0.02, 0.05] },
    Grade { id: "retro", name: "Retro 70", contrast: 0.1, saturation: 0.8, fade: 0.07, shadows: [0.03, 0.005, -0.01], highlights: [0.05, 0.025, -0.07] },
    Grade { id: "pastel", name: "Pastel", contrast: -0.25, saturation: 0.85, fade: 0.05, shadows: [0.03, 0.01, 0.03], highlights: [0.04, 0.02, 0.0] },
    Grade { id: "ciencia-ficcion", name: "Verde sci-fi", contrast: 0.45, saturation: 0.7, fade: 0.0, shadows: [-0.05, 0.035, -0.01], highlights: [-0.03, 0.045, -0.03] },
];

impl Grade {
    fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let light = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let l = light(rgb);
        let gray = light(rgb.map(|v| self.curve(v)));
        let mut out = [0.0; 3];
        for c in 0..3 {
            let v = gray + (self.curve(rgb[c]) - gray) * self.saturation;
            // El tinte se apaga en negro y blanco puros: los extremos quedan limpios.
            let tint = self.shadows[c] * (1.0 - l).powi(2) * (l * 6.0).min(1.0) + self.highlights[c] * l * ((1.0 - l) * 4.0).min(1.0);
            out[c] = (self.fade + (v + tint) * (1.0 - self.fade)).clamp(0.0, 1.0);
        }
        out
    }

    /// Curva en S (o su inversa, si `contrast` es negativo).
    fn curve(&self, v: f32) -> f32 {
        v + (v * v * (3.0 - 2.0 * v) - v) * self.contrast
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
        for g in &GRADES {
            let grays: Vec<f32> = (0..=20).map(|i| g.apply([i as f32 / 20.0; 3])[1]).collect();
            assert!(grays.windows(2).all(|w| w[1] >= w[0]), "{} invierte tonos: {grays:?}", g.id);
        }
        let noir = load("cine:noir").unwrap();
        assert!(noir.data.iter().all(|c| (c[0] - c[2]).abs() < 1e-5));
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
