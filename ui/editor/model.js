// Edición pura: funciones que transforman el proyecto, sin interfaz ni video.
// Los tiempos en la línea de tiempo son cuadros enteros; dentro de un archivo
// (`in`), segundos. Las pistas de video son 1, 2, 3… (la mayor va encima) y las
// de audio −1, −2…

let nextId = Date.now();
export const newId = () => (nextId++).toString(36);

export const end = (c) => c.start + c.frames;
/** Donde termina todo lo que hay en la línea de tiempo. */
export const extent = (p) => p.clips.reduce((max, c) => Math.max(max, end(c)), 0);
/** Duración del video: la música que sobra al final no lo alarga. */
export const duration = (p) => p.clips.filter((c) => c.track > 0).reduce((max, c) => Math.max(max, end(c)), 0) || extent(p);
/** El clip hasta donde termina el video, para que su fundido de salida se oiga. */
export const audible = (p, c) => ({ ...c, frames: Math.min(c.frames, duration(p) - c.start) });
export const find = (p, id) => p.clips.find((c) => c.id === id);
/** Segundos del archivo que recorren `frames` cuadros del clip. */
const sourceTime = (p, c, frames) => (frames / p.fps) * c.speed;
const isStill = (c) => c.kind === "image" || c.kind === "text";

export function newProject(name, width = 1920, height = 1080, fps = 30) {
  return { version: 2, name, width, height, fps, clips: [] };
}

export function newClip(kind, props) {
  return {
    id: newId(), link: null, kind, path: null, track: 1, start: 0, frames: 1, in: 0, speed: 1,
    volume: 1, fadeIn: 0, fadeOut: 0, box: null, crop: [0, 0, 0, 0], radius: 0, opacity: 1, look: null, ...props,
  };
}

/** Los clips `ids` y los vinculados a ellos (pantalla y cámara de una grabación). */
export function withLinks(p, ids) {
  const links = new Set(p.clips.filter((c) => ids.includes(c.id) && c.link).map((c) => c.link));
  return p.clips.filter((c) => ids.includes(c.id) || links.has(c.link)).map((c) => c.id);
}

/** Pistas que se cortan juntas. La música (audio sin vincular) no se toca. */
const follows = (c) => c.track > 0 || c.link !== null;

export function isFree(p, track, start, stop, except = []) {
  return !p.clips.some((c) => c.track === track && c.start < stop && end(c) > start && !except.includes(c.id));
}

/** Primera pista libre desde `track`, alejándose del centro. */
export function freeTrack(p, track, start, stop) {
  const step = track > 0 ? 1 : -1;
  while (!isFree(p, track, start, stop)) track += step;
  return track;
}

/** Parte en `frame` los clips `ids` (o todos). Devuelve los ids de la derecha. */
export function split(p, frame, ids = p.clips.filter(follows).map((c) => c.id)) {
  const links = new Map(), right = [];
  for (const c of p.clips.filter((c) => ids.includes(c.id) && c.start < frame && end(c) > frame)) {
    const at = frame - c.start;
    const r = structuredClone(c);
    r.id = newId();
    r.start = frame;
    r.frames = c.frames - at;
    if (!isStill(c)) r.in = c.in + sourceTime(p, c, at);
    r.fadeIn = 0;
    c.frames = at;
    c.fadeOut = 0;
    if (c.link) {
      if (!links.has(c.link)) links.set(c.link, newId());
      r.link = links.get(c.link);
    }
    p.clips.push(r);
    right.push(r.id);
  }
  return right;
}

/** Une rangos `[a, b)` que se tocan y descarta los vacíos. */
export function mergeRanges(ranges) {
  const out = [];
  for (const [a, b] of ranges.filter(([a, b]) => b > a).sort((x, y) => x[0] - y[0])) {
    const last = out[out.length - 1];
    if (last && a <= last[1]) last[1] = Math.max(last[1], b);
    else out.push([a, b]);
  }
  return out;
}

/** Quita rangos de tiempo de la línea de tiempo y junta lo que queda. */
export function cutRanges(p, ranges) {
  for (const [a, b] of mergeRanges(ranges).reverse()) {
    split(p, a);
    split(p, b);
    p.clips = p.clips.filter((c) => !follows(c) || c.start < a || end(c) > b);
    for (const c of p.clips) if (follows(c) && c.start >= b) c.start -= b - a;
  }
}

/** Borra clips. Con `ripple` cierra los huecos, si ahí no queda nada más. */
export function remove(p, ids, ripple) {
  const gone = p.clips.filter((c) => ids.includes(c.id));
  p.clips = p.clips.filter((c) => !ids.includes(c.id));
  if (!ripple) return;
  for (const [a, b] of mergeRanges(gone.filter(follows).map((c) => [c.start, end(c)])).reverse()) {
    const busy = mergeRanges(p.clips.filter((c) => follows(c) && c.start < b && end(c) > a).map((c) => [c.start, end(c)]));
    // Lo que quedó libre dentro de [a, b).
    let from = a;
    const gaps = [];
    for (const [x, y] of busy) {
      if (x > from) gaps.push([from, x]);
      from = Math.max(from, y);
    }
    if (from < b) gaps.push([from, b]);
    for (const [x, y] of gaps.reverse()) {
      for (const c of p.clips) if (follows(c) && c.start >= y) c.start -= y - x;
    }
  }
}

/** Mueve clips; `trackOf` (opcional) da la pista nueva de cada uno. false si no caben. */
export function move(p, ids, delta, trackOf = (c) => c.track) {
  const moving = p.clips.filter((c) => ids.includes(c.id));
  delta = Math.max(delta, -Math.min(...moving.map((c) => c.start)));
  const to = moving.map((c) => ({ c, track: trackOf(c), start: c.start + delta }));
  if (to.some(({ c, track }) => !track || track > 0 !== c.track > 0)) return false;
  if (to.some(({ c, track, start }) => !isFree(p, track, start, start + c.frames, ids))) return false;
  if (to.some((a, i) => to.some((b, j) => j > i && a.track === b.track && a.start < b.start + b.c.frames && b.start < a.start + a.c.frames))) return false;
  for (const { c, track, start } of to) Object.assign(c, { track, start });
  return true;
}

/** Como `move`, pero si ahí no caben sube (o baja, en audio) a las pistas libres más cercanas. */
export function moveOrStack(p, ids, delta, trackOf = (c) => c.track) {
  for (let n = 0; n < 50; n++) {
    if (move(p, ids, delta, (c) => trackOf(c) + n * Math.sign(c.track))) return true;
  }
  return false;
}

/** Lleva el borde ("start" o "end") de los clips a `frame`, hasta donde se pueda. */
export function trim(p, ids, edge, frame, durationOf) {
  const clips = p.clips.filter((c) => ids.includes(c.id));
  let delta = frame - (edge === "start" ? Math.min(...clips.map((c) => c.start)) : Math.max(...clips.map(end)));
  for (const c of clips) {
    const others = p.clips.filter((o) => o.track === c.track && !ids.includes(o.id));
    const perFrame = c.speed / p.fps;
    if (edge === "start") {
      const wall = Math.max(0, ...others.filter((o) => end(o) <= c.start).map(end));
      const source = isStill(c) ? Infinity : Math.floor(c.in / perFrame + 1e-6);
      delta = Math.min(Math.max(delta, wall - c.start, -source), c.frames - 1);
    } else {
      const wall = Math.min(Infinity, ...others.filter((o) => o.start >= end(c)).map((o) => o.start));
      const source = isStill(c) ? Infinity : Math.floor((durationOf(c) - c.in) / perFrame + 1e-6);
      delta = Math.max(Math.min(delta, wall - end(c), source - c.frames), 1 - c.frames);
    }
  }
  for (const c of clips) {
    if (edge === "start") {
      if (!isStill(c)) c.in = Math.max(0, c.in + sourceTime(p, c, delta));
      c.start += delta;
      c.frames -= delta;
    } else c.frames += delta;
  }
  return delta;
}

/** Cambia la velocidad y corre lo que sigue para que no se encime ni deje hueco. */
export function setSpeed(p, ids, speed) {
  const clips = p.clips.filter((c) => ids.includes(c.id) && !isStill(c)).sort((a, b) => b.start - a.start);
  const done = new Set();
  for (const c of clips) {
    if (done.has(c.id)) continue;
    const group = clips.filter((o) => o === c || (c.link && o.link === c.link));
    const before = Math.max(...group.map(end));
    for (const o of group) {
      const seconds = sourceTime(p, o, o.frames);
      const offset = o.start - c.start;
      o.start = c.start + Math.round((offset * o.speed) / speed);
      o.speed = speed;
      o.frames = Math.max(1, Math.round((seconds / speed) * p.fps));
      done.add(o.id);
    }
    const shift = Math.max(...group.map(end)) - before;
    for (const o of p.clips) if (follows(o) && !group.includes(o) && o.start >= before) o.start += shift;
  }
}

/** true por cada pico callado. Un golpe suelto (un clic) entre pausas también cuenta. */
function quietPeaks(peaks, from, to, limit) {
  const BLIP = 5, PAUSE = 10; // 0,1 s y 0,2 s
  const runs = [];
  for (let i = from; i < to; i++) {
    const quiet = peaks[i] < limit, last = runs[runs.length - 1];
    if (last?.quiet === quiet) last.n++;
    else runs.push({ quiet, n: 1 });
  }
  const pause = (r) => r?.quiet && r.n >= PAUSE;
  return runs.flatMap((r, i) => Array(r.n).fill(r.quiet || (r.n < BLIP && pause(runs[i - 1]) && pause(runs[i + 1]))));
}

/**
 * Silencios de un clip, en cuadros de la línea de tiempo. `level` (0-1) es el
 * volumen bajo el que se considera silencio; `min` y `margin`, segundos.
 */
export function silences(p, c, peaks, { level, min, margin }) {
  const RATE = 50; // picos por segundo (core/src/editor/media.rs)
  const from = Math.floor(c.in * RATE);
  const to = Math.min(peaks.length, Math.ceil((c.in + sourceTime(p, c, c.frames)) * RATE));
  const limit = Math.sqrt(level) * 255; // los picos vienen con raíz
  const quiet = quietPeaks(peaks, from, to, limit);
  const out = [];
  let start = null;
  for (let i = from; i <= to; i++) {
    if (quiet[i - from]) start ??= i;
    else if (start !== null) {
      const a = start === from ? start / RATE : start / RATE + margin; // al borde del clip no hay voz que cuidar
      const b = i === to ? i / RATE : i / RATE - margin;
      if ((i - start) / RATE >= min && b > a) out.push([a, b]);
      start = null;
    }
  }
  const frame = (s) => Math.min(end(c), Math.max(c.start, c.start + Math.round(((s - c.in) / c.speed) * p.fps)));
  return out.map(([a, b]) => [frame(a), frame(b)]).filter(([a, b]) => b > a);
}

/** Lo que sobra de los rangos `from` al quitarles los rangos `cut`. */
function subtract(from, cut) {
  const out = [];
  for (let [a, b] of mergeRanges(from)) {
    for (const [x, y] of mergeRanges(cut)) {
      if (y <= a || x >= b) continue;
      if (x > a) out.push([a, x]);
      a = Math.max(a, y);
    }
    if (a < b) out.push([a, b]);
  }
  return out;
}

/** Rangos en que callan todos los clips `voices` a la vez. */
export function quietRanges(p, voices, peaksOf, options) {
  const loud = voices.flatMap((c) => subtract([[c.start, end(c)]], silences(p, c, peaksOf(c), options)));
  return subtract(voices.map((c) => [c.start, end(c)]), loud);
}

/** Volumen que separa la voz del ruido de fondo de una grabación (0-1). */
export function autoLevel(peaks) {
  const sorted = [...peaks].sort((a, b) => a - b);
  const at = (q) => (sorted[Math.floor(q * (sorted.length - 1))] / 255) ** 2;
  return sorted.length ? Math.min(0.1, Math.max(0.003, Math.sqrt(at(0.1) * at(0.95)))) : 0.02;
}

/** Clips contiguos que siguen siendo uno solo (cortes sin quitar nada), unidos. */
export function joined(p) {
  const same = (a, b) => ["kind", "path", "track", "speed", "volume", "radius", "opacity"].every((k) => a[k] === b[k])
    && JSON.stringify([a.box, a.crop, a.text, a.look ?? null]) === JSON.stringify([b.box, b.crop, b.text, b.look ?? null]);
  const out = [];
  for (const c of [...p.clips].sort((a, b) => a.track - b.track || a.start - b.start)) {
    const last = out[out.length - 1];
    const follows = last && same(last, c) && end(last) === c.start && !last.fadeOut && !c.fadeIn
      && (isStill(c) || Math.abs(last.in + sourceTime(p, last, last.frames) - c.in) < 0.001);
    if (follows) Object.assign(last, { frames: last.frames + c.frames, fadeOut: c.fadeOut });
    else out.push({ ...c });
  }
  return out;
}

/** Rectángulo del tamaño mayor que cabe (o que cubre) el cuadro, centrado. */
export function fit(p, width, height, cover = false) {
  const k = (cover ? Math.max : Math.min)(p.width / width, p.height / height);
  const w = Math.round(width * k), h = Math.round(height * k);
  return { x: Math.round((p.width - w) / 2), y: Math.round((p.height - h) / 2), w, h };
}

/** Caja de una capa al pasar del cuadro `from` al cuadro `to`. */
function adapt({ x, y, w, h }, from, to) {
  const near = (a, b) => Math.abs(a - b) <= 2;
  const centered = near(x * 2 + w, from.width) && near(y * 2 + h, from.height);
  const wide = w >= from.width - 2, tall = h >= from.height - 2;
  if (centered && (wide || tall)) {
    // La capa de fondo: entera si estaba entera, cubriendo si cubría.
    const covers = wide && tall && !(near(w, from.width) && near(h, from.height));
    return fit(to, w, h, covers);
  }
  // Lo que va encima conserva su tamaño (según el lado corto) y su lugar.
  const short = Math.min(to.width, to.height) / Math.min(from.width, from.height);
  const k = Math.min(short, Math.max(to.width / from.width, (to.width * 0.94) / w), Math.max(to.height / from.height, (to.height * 0.94) / h));
  const place = (pos, size, a, b) => Math.round(Math.abs(a - size) < 1 ? (b - size * k) / 2 : (pos / (a - size)) * (b - size * k));
  return { x: place(x, w, from.width, to.width), y: place(y, h, from.height, to.height), w: Math.round(w * k), h: Math.round(h * k) };
}

/**
 * Cambia el formato del proyecto. Cada capa guarda en `home` cómo la dejó el
 * usuario y siempre se parte de ahí: cambiar de formato mil veces no la degrada.
 */
export function resize(p, width, height) {
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  for (const c of p.clips) {
    if (!c.box) continue;
    if (!c.home || !same(c.home.result, c.box) || (c.text && c.home.resultSize !== c.text.size)) {
      c.home = { width: p.width, height: p.height, box: c.box, size: c.text?.size };
    }
    const { home } = c;
    c.box = home.width === width && home.height === height ? { ...home.box } : adapt(home.box, home, { width, height });
    if (c.text) c.text.size = Math.round((home.size * c.box.w) / home.box.w);
    home.result = { ...c.box };
    home.resultSize = c.text?.size;
  }
  Object.assign(p, { width, height });
}
