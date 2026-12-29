// Línea de tiempo en un canvas: clips con miniaturas y ondas, arrastrar, recortar y zoom.

import { duration, end, extent, find, freeTrack, moveOrStack, trim, withLinks } from "./model.js";

const { convertFileSrc } = window.__TAURI__.core;
const HEAD = 46; // ancho de los nombres de pista
const RULER = 24;
const HEIGHT = { video: 54, audio: 40, empty: 20 };
const EDGE = 7; // píxeles del borde que recortan
const SNAP = 8;
const PEAKS = 50; // picos por segundo (core/src/editor/media.rs)
const COLORS = { video: "#68ddfd", image: "#68ddfd", audio: "#30a46c", text: "#e8b04a" };
const MONO = '10.5px "JetBrains Mono", monospace';

export const timecode = (frame, fps) => {
  const f = Math.max(0, Math.floor(frame)), s = Math.floor(f / fps), two = (n) => String(n).padStart(2, "0");
  return `${two(Math.floor(s / 60))}:${two(s % 60)}:${two(f % fps)}`;
};

export class Timeline {
  constructor(canvas, store, player) {
    Object.assign(this, { canvas, store, player, ctx: canvas.getContext("2d") });
    this.scale = 2; // píxeles por cuadro
    this.scroll = 0;
    this.scrollY = 0;
    this.strips = new Map(); // ruta → tira de miniaturas
    this.snapLine = null;
    this.together = true; // pantalla y cámara se mueven, recortan y borran juntas
    this.marks = []; // rangos señalados (silencios por quitar)
    canvas.addEventListener("pointerdown", (e) => this.#down(e));
    canvas.addEventListener("pointermove", (e) => this.#hover(e));
    canvas.addEventListener("wheel", (e) => this.#wheel(e), { passive: false });
    new ResizeObserver(() => this.draw()).observe(canvas.parentElement);
  }

  // ---------- medidas ----------

  get width() { return this.canvas.clientWidth; }
  get height() { return this.canvas.clientHeight; }
  x(frame) { return HEAD + frame * this.scale - this.scroll; }
  frameAt(x) { return Math.max(0, Math.round((x - HEAD + this.scroll) / this.scale)); }

  /** Pistas de arriba abajo, con una vacía en cada extremo para soltar ahí. */
  rows() {
    const tracks = this.store.project.clips.map((c) => c.track);
    const top = Math.max(1, ...tracks), bottom = Math.min(0, ...tracks);
    const rows = [];
    let y = RULER - this.scrollY;
    const add = (track, h) => { rows.push({ track, y, h }); y += h; };
    add(top + 1, HEIGHT.empty);
    for (let t = top; t >= 1; t--) add(t, HEIGHT.video);
    for (let t = -1; t >= bottom; t--) add(t, HEIGHT.audio);
    add(bottom - 1, HEIGHT.empty);
    return rows;
  }

  clipAt(x, y) {
    if (y < RULER || x < HEAD) return null;
    const row = this.rows().find((r) => y >= r.y && y < r.y + r.h);
    return row && this.store.project.clips.find((c) => c.track === row.track && x >= this.x(c.start) && x < this.x(end(c)));
  }

  // ---------- zoom y desplazamiento ----------

  fit() {
    this.scale = Math.min(20, (this.width - HEAD - 40) / Math.max(1, duration(this.store.project)));
    this.scroll = 0;
    this.draw();
  }

  zoom(factor, x = this.x(this.player.frame)) {
    if (x < HEAD || x > this.width) x = (HEAD + this.width) / 2;
    const frame = (x - HEAD + this.scroll) / this.scale;
    const smallest = Math.min(0.5, (this.width - HEAD) / Math.max(1, duration(this.store.project)) / 2);
    this.scale = Math.min(40, Math.max(smallest, this.scale * factor));
    this.scroll = frame * this.scale - (x - HEAD);
    this.draw();
  }

  #wheel(e) {
    e.preventDefault();
    if (e.ctrlKey) return this.zoom(Math.exp(-e.deltaY * 0.002), e.offsetX);
    const rows = this.rows(), last = rows[rows.length - 1];
    const overflow = last.y + last.h + this.scrollY - this.height;
    if (overflow > 0 && !e.shiftKey && !e.deltaX) this.scrollY = Math.max(0, Math.min(overflow, this.scrollY + e.deltaY));
    else this.scroll += e.deltaX || e.deltaY;
    this.draw();
  }

  /** Mantiene el cursor a la vista durante la reproducción. */
  follow() {
    const x = this.x(this.player.frame);
    if (x > this.width - 30 || x < HEAD) this.scroll += x - HEAD - 60;
  }

  /** Los clips elegidos y, si van juntas, sus parejas. Alt hace lo contrario por una vez. */
  group(ids, alt = false) {
    return this.together !== alt ? withLinks(this.store.project, ids) : ids;
  }

  // ---------- gestos ----------

  #hover(e) {
    if (e.buttons) return;
    const c = this.clipAt(e.offsetX, e.offsetY);
    this.canvas.style.cursor = !c ? "default" : this.#edge(c, e.offsetX) ? "ew-resize" : "grab";
    this.canvas.title = e.offsetX < HEAD && e.offsetY > RULER ? "Clic: seleccionar toda la pista" : "";
  }

  #edge(c, x) {
    const a = this.x(c.start), b = this.x(end(c)), size = Math.min(EDGE, (b - a) / 4);
    return x < a + size ? "start" : x > b - size ? "end" : null;
  }

  /** Acerca `frames` (bordes que se mueven) a otro borde, si hay uno cerca. */
  #snap(delta, frames, ids) {
    this.snapLine = null;
    const targets = [0, Math.round(this.player.frame)];
    for (const c of this.store.project.clips) if (!ids.includes(c.id)) targets.push(c.start, end(c));
    let best = SNAP / this.scale, out = delta;
    for (const f of frames) {
      for (const t of targets) {
        const d = Math.abs(f + delta - t);
        if (d < best) [best, out, this.snapLine] = [d, t - f, t];
      }
    }
    return out;
  }

  #down(e) {
    const { store, canvas } = this;
    if (e.button !== 0) return;
    canvas.setPointerCapture(e.pointerId);
    const x = e.offsetX, y = e.offsetY;
    const row = this.rows().find((r) => y >= r.y && y < r.y + r.h);
    if (x < HEAD && y > RULER) {
      if (row) store.select(store.project.clips.filter((c) => c.track === row.track).map((c) => c.id), e.shiftKey);
      return;
    }
    const clip = this.clipAt(x, y);
    if (!clip) {
      if (y > RULER) store.select([]);
      this.player.toggle(false);
      const scrub = (ev) => this.player.seek(this.frameAt(ev.offsetX));
      scrub(e);
      return this.#drag(scrub);
    }
    const add = e.shiftKey || e.ctrlKey;
    if (add || !store.selection.has(clip.id)) store.select([clip.id], add);
    if (add) return;
    const ids = this.group([...store.selection], e.altKey);
    const edge = this.#edge(clip, x);
    if (edge) this.#trimClip(clip, ids, edge, x);
    else this.#moveClips(clip, ids, x, y);
  }

  #trimClip(clip, ids, edge, x0) {
    const { store } = this;
    // Solo los que comparten ese borde: la pareja puede haberse recortado aparte.
    const border = (c) => (edge === "start" ? c.start : end(c));
    ids = ids.filter((id) => border(find(store.project, id)) === border(clip));
    const from = border(clip);
    this.#drag((ev) => {
      const delta = this.#snap(Math.round((ev.offsetX - x0) / this.scale), [from], ids);
      store.live((p) => trim(p, ids, edge, from + delta, (c) => store.media.get(c.path)?.duration ?? Infinity));
      const c = find(store.project, clip.id);
      this.player.seek(edge === "start" ? c.start : end(c) - 1);
    }, () => store.commit());
  }

  #moveClips(clip, ids, x0, y0) {
    const { store } = this;
    const moving = store.project.clips.filter((c) => ids.includes(c.id));
    const edges = moving.flatMap((c) => [c.start, end(c)]);
    const rows = this.rows(); // las de antes: al aparecer una pista, las demás se corren
    let last = null, started = false;
    this.#drag((ev) => {
      if (!started && Math.hypot(ev.offsetX - x0, ev.offsetY - y0) < 4) return;
      started = true;
      this.canvas.style.cursor = "grabbing";
      const delta = this.#snap(Math.round((ev.offsetX - x0) / this.scale), edges, ids);
      const row = rows.find((r) => ev.offsetY >= r.y && ev.offsetY < r.y + r.h);
      const track = row && row.track > 0 === clip.track > 0 ? row.track : clip.track;
      const attempt = (p, d, t) => moveOrStack(p, ids, d, (c) => (c.id === clip.id ? t : c.track));
      store.live((p) => {
        if (attempt(p, delta, track)) last = [delta, track];
        else if (last) attempt(p, ...last); // no cabe: se queda en el último lugar válido
      });
    }, () => store.commit());
  }

  #drag(onMove, onEnd = () => {}) {
    const { canvas } = this;
    const stop = () => {
      canvas.removeEventListener("pointermove", onMove);
      this.snapLine = null;
      onEnd();
      this.draw();
    };
    canvas.addEventListener("pointermove", onMove);
    canvas.addEventListener("lostpointercapture", stop, { once: true });
  }

  /** Pista libre para algo que se suelta en ese punto. */
  dropTrack(y, audio, start, frames) {
    const row = this.rows().find((r) => y >= r.y && y < r.y + r.h);
    const track = row && row.track < 0 === audio ? row.track : audio ? -1 : 1;
    return freeTrack(this.store.project, track, start, start + frames);
  }

  // ---------- dibujo ----------

  draw() {
    if (this.pending) return;
    this.pending = requestAnimationFrame(() => {
      this.pending = null;
      if (this.store.project) this.#paint();
    });
  }

  #paint() {
    const { canvas, ctx, store, width, height } = this;
    const dpr = devicePixelRatio;
    if (canvas.width !== Math.round(width * dpr) || canvas.height !== Math.round(height * dpr)) {
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
    }
    const p = store.project;
    const longest = extent(p) * this.scale - (width - HEAD) / 2;
    this.scroll = Math.max(0, Math.min(this.scroll, Math.max(0, longest)));
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.fillStyle = "#0a0a0a";
    ctx.fillRect(0, 0, width, height);

    const rows = this.rows();
    const linked = new Set(this.group([...store.selection]));
    ctx.save();
    ctx.beginPath();
    ctx.rect(HEAD, RULER, width - HEAD, height - RULER);
    ctx.clip();
    for (const r of rows) {
      ctx.fillStyle = r.h === HEIGHT.empty ? "#0c0c0c" : "#111110";
      ctx.fillRect(HEAD, r.y, width - HEAD, r.h - 1);
      for (const c of p.clips) if (c.track === r.track) this.#clip(c, r, linked);
    }
    ctx.fillStyle = "rgba(229,72,77,.4)";
    for (const [a, b] of this.marks) ctx.fillRect(this.x(a), RULER, (b - a) * this.scale, height);
    // La música que pasa del final del video no se exporta.
    ctx.fillStyle = "rgba(10,10,10,.6)";
    if (duration(p)) ctx.fillRect(this.x(duration(p)), RULER, width, height);
    ctx.restore();

    ctx.fillStyle = "#0a0a0a";
    ctx.fillRect(0, RULER, HEAD, height);
    ctx.font = MONO;
    ctx.textBaseline = "middle";
    ctx.textAlign = "center";
    for (const r of rows) {
      ctx.fillStyle = r.h === HEIGHT.empty ? "#3a3a3a" : "#a1a09a";
      ctx.fillText(r.h === HEIGHT.empty ? "+" : r.track > 0 ? `V${r.track}` : `A${-r.track}`, HEAD / 2, r.y + r.h / 2);
    }
    this.#ruler();
    this.#cursor();
  }

  #clip(c, r, linked) {
    const { ctx, store } = this;
    const x = this.x(c.start), w = c.frames * this.scale, y = r.y + 1, h = r.h - 3;
    if (x + w < HEAD || x > this.width) return;
    const m = store.media.get(c.path), color = COLORS[c.kind];
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, Math.max(1, w - 1), h);
    ctx.clip();
    ctx.fillStyle = c.kind === "text" ? "#3a2f17" : "#1a1a19";
    ctx.fillRect(x, y, w, h);
    const wave = m?.peaks?.length ? (c.kind === "audio" ? h : 18) : 0;
    if (m?.thumbs) this.#thumbs(c, m, x, y, w, h - wave);
    if (wave) this.#wave(c, m, x, y + h - wave, w, wave);
    ctx.fillStyle = color;
    ctx.fillRect(x, y, w, 2);
    // Fundidos
    ctx.fillStyle = "rgba(0,0,0,.55)";
    for (const [frames, from, dir] of [[c.fadeIn, x, 1], [c.fadeOut, x + w, -1]]) {
      if (!frames) continue;
      ctx.beginPath();
      ctx.moveTo(from, y);
      ctx.lineTo(from + dir * frames * this.scale, y);
      ctx.lineTo(from, y + h);
      ctx.fill();
    }
    if (w > 34) {
      const name = c.kind === "text" ? c.text.content.replace(/\n/g, " ") : c.path.split(/[\\/]/).pop();
      const label = (c.speed !== 1 ? `${c.speed}× ` : "") + (m || c.kind === "text" ? name : `⚠ ${name}`);
      ctx.font = MONO;
      ctx.textAlign = "left";
      ctx.textBaseline = "top";
      const lx = Math.max(x, HEAD) + 5;
      ctx.fillStyle = "rgba(10,10,10,.7)";
      ctx.fillRect(lx - 3, y + 4, ctx.measureText(label).width + 6, 14);
      ctx.fillStyle = "#ededed";
      ctx.fillText(label, lx, y + 6);
    }
    ctx.restore();
    const on = store.selection.has(c.id);
    if (on || linked.has(c.id)) {
      ctx.strokeStyle = on ? "#fff" : "rgba(255,255,255,.35)";
      ctx.lineWidth = on ? 2 : 1;
      ctx.strokeRect(x + 1, y + 1, Math.max(1, w - 3), h - 2);
    }
  }

  #thumbs(c, m, x, y, w, h) {
    let strip = this.strips.get(c.path);
    if (!strip) {
      strip = new Image();
      strip.onload = () => this.draw();
      strip.src = convertFileSrc(m.thumbs);
      this.strips.set(c.path, strip);
    }
    if (!strip.naturalWidth) return;
    const count = Math.max(1, Math.ceil(m.duration / m.thumbStep));
    const tw = strip.naturalWidth / count, dw = (h * tw) / strip.naturalHeight;
    const perPixel = c.speed / this.scale / this.store.project.fps;
    for (let px = Math.floor(Math.max(0, HEAD - x) / dw) * dw; px < w && x + px < this.width; px += dw) {
      const i = Math.min(count - 1, Math.floor((c.in + (px + dw / 2) * perPixel) / m.thumbStep));
      this.ctx.drawImage(strip, i * tw, 0, tw, strip.naturalHeight, x + px, y, dw, h);
    }
  }

  #wave(c, m, x, y, w, h) {
    const { ctx } = this;
    ctx.fillStyle = "#141413";
    ctx.fillRect(x, y, w, h);
    ctx.fillStyle = c.volume > 0 ? "#30a46c" : "#3a3a3a";
    const perPixel = (c.speed / this.scale / this.store.project.fps) * PEAKS;
    const gain = Math.sqrt(c.volume || 1);
    const from = Math.max(0, Math.floor(HEAD - x)), to = Math.min(w, this.width - x);
    for (let px = from; px < to; px++) {
      const a = Math.floor(c.in * PEAKS + px * perPixel), b = Math.max(a + 1, Math.floor(c.in * PEAKS + (px + 1) * perPixel));
      let peak = 0;
      for (let i = a; i < b && i < m.peaks.length; i++) peak = Math.max(peak, m.peaks[i]);
      const bar = Math.min(1, (peak / 255) * gain) * (h - 2);
      ctx.fillRect(x + px, y + h - bar, 1, bar);
    }
  }

  #ruler() {
    const { ctx, width } = this;
    const { fps } = this.store.project;
    ctx.fillStyle = "#0a0a0a";
    ctx.fillRect(0, 0, width, RULER);
    const steps = [1, 5, 10, ...[1, 2, 5, 10, 15, 30, 60, 120, 300, 600].map((s) => s * fps)];
    const step = steps.find((s) => s * this.scale >= 80) ?? steps[steps.length - 1];
    ctx.font = MONO;
    ctx.textAlign = "left";
    ctx.textBaseline = "middle";
    for (let f = Math.floor(this.scroll / this.scale / step) * step; this.x(f) < width; f += step) {
      const x = this.x(f);
      if (x < HEAD - 1) continue;
      ctx.fillStyle = "#333";
      ctx.fillRect(x, RULER - 7, 1, 7);
      ctx.fillStyle = "#666";
      ctx.fillText(timecode(f, fps), x + 4, RULER / 2 - 1);
    }
    ctx.fillStyle = "#232323";
    ctx.fillRect(0, RULER - 1, width, 1);
  }

  #cursor() {
    const { ctx, height } = this;
    const line = (frame, color, w) => {
      const x = this.x(frame);
      if (x < HEAD - 1) return;
      ctx.fillStyle = color;
      ctx.fillRect(x - w / 2, 0, w, height);
      return x;
    };
    if (this.snapLine !== null) line(this.snapLine, "#9e8cfc", 1);
    const x = line(this.player.frame, "#e5484d", 1.5);
    if (x === undefined) return;
    ctx.beginPath();
    ctx.moveTo(x - 6, 0);
    ctx.lineTo(x + 6, 0);
    ctx.lineTo(x, 9);
    ctx.fill();
  }
}
