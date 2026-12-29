// Vista previa: reproduce los clips con <video>/<audio> y los compone en un canvas.

import { audible, duration, end } from "./model.js";
import { cornerRadius, drawText, fadeAt } from "./draw.js";

const { convertFileSrc } = window.__TAURI__.core;
/** Segundos antes de un corte en que se prepara el clip siguiente. */
const PRELOAD = 2;

export class Player {
  /** `media(path)` da los datos del archivo; `onFrame(cuadro, reproduciendo)` avisa cada avance. */
  constructor(canvas, media, looks, onFrame) {
    Object.assign(this, { canvas, media, looks, onFrame, ctx: canvas.getContext("2d", { alpha: false }) });
    this.project = null;
    this.frame = 0;
    this.playing = false;
    this.active = new Map(); // id del clip → elemento
    this.idle = []; // elementos listos para reutilizar, por archivo
    this.images = new Map();
    this.dirty = true;
    requestAnimationFrame(() => this.#loop());
  }

  setProject(p) {
    this.project = p;
    this.frame = Math.min(this.frame, duration(p));
    this.dirty = true;
  }

  seek(frame) {
    this.frame = Math.min(Math.max(0, frame), Math.max(0, duration(this.project) - 1));
    this.#restartClock();
    this.dirty = true;
    this.onFrame(this.frame, this.playing);
  }

  toggle(play = !this.playing) {
    if (play === this.playing || !duration(this.project)) return;
    if (play) {
      this.audio ??= new AudioContext();
      this.audio.resume();
      if (this.frame >= duration(this.project) - 1) this.frame = 0;
    }
    this.playing = play;
    this.#restartClock();
    if (!play) {
      this.frame = Math.round(this.frame);
      for (const el of this.active.values()) el.pause();
    }
    this.dirty = true;
    this.onFrame(this.frame, play);
  }

  /** Volver a dibujar (cambió el proyecto o el tamaño). */
  refresh() {
    this.dirty = true;
  }

  #restartClock() {
    this.clock = { time: performance.now(), frame: this.frame };
  }

  #loop() {
    requestAnimationFrame(() => this.#loop());
    const p = this.project;
    if (!p) return;
    if (this.playing) {
      this.frame = this.clock.frame + ((performance.now() - this.clock.time) / 1000) * p.fps;
      if (this.frame >= duration(p)) {
        this.frame = Math.max(0, duration(p) - 1);
        this.toggle(false);
      }
      this.onFrame(this.frame, this.playing);
    }
    if (!this.playing && !this.dirty) return;
    this.dirty = false;
    this.#sync();
    this.#draw();
  }

  // ---------- elementos ----------

  #sync() {
    const p = this.project;
    const ahead = this.frame + (this.playing ? PRELOAD * p.fps : 0);
    const wanted = p.clips.filter((c) => (c.kind === "video" || c.kind === "audio") && c.start <= ahead && end(c) > this.frame && this.media(c.path));
    const ids = new Set(wanted.map((c) => c.id));
    for (const [id, el] of this.active) {
      if (ids.has(id)) continue;
      el.pause();
      this.active.delete(id);
      this.idle.push(el);
    }
    for (const c of wanted) {
      const el = this.active.get(c.id) ?? this.#take(c);
      this.#follow(c, el);
    }
    // Unos pocos en reserva bastan; cada uno retiene un decodificador.
    while (this.idle.length > 4) this.#dispose(this.idle.shift());
  }

  #take(c) {
    const i = this.idle.findIndex((el) => el.path === c.path);
    const el = i >= 0 ? this.idle.splice(i, 1)[0] : this.#create(c);
    this.active.set(c.id, el);
    return el;
  }

  #create(c) {
    const m = this.media(c.path);
    const el = document.createElement(m.kind === "audio" ? "audio" : "video");
    el.crossOrigin = "anonymous"; // sin esto, Web Audio lo silencia
    el.preload = "auto";
    el.path = c.path;
    el.src = convertFileSrc(m.proxy);
    // Al terminar de saltar puede que el cursor ya esté en otro lado: se revisa de nuevo.
    for (const event of ["seeked", "loadeddata"]) el.addEventListener(event, () => (this.dirty = true));
    return el;
  }

  /** Lleva el elemento al punto del clip donde va la reproducción. */
  #follow(c, el) {
    const p = this.project;
    const time = c.in + (Math.max(0, this.frame - c.start) / p.fps) * c.speed;
    const on = this.frame >= c.start;
    if (this.audio && !el.gain) {
      el.gain = this.audio.createGain();
      this.audio.createMediaElementSource(el).connect(el.gain).connect(this.audio.destination);
    }
    if (el.gain) el.gain.gain.value = on ? c.volume * fadeAt(audible(p, c), this.frame) : 0;
    if (!el.readyState) return;
    const late = time - el.currentTime;
    if (!this.playing || !on) {
      if (!el.paused) el.pause();
      // Medio cuadro adentro: justo en el borde el navegador puede mostrar el anterior.
      const target = time + 0.5 / p.fps;
      if (!el.seeking && Math.abs(target - el.currentTime) > 0.3 / p.fps) el.currentTime = target;
      return;
    }
    el.preservesPitch = true;
    if (Math.abs(late) > 0.2) {
      if (!el.seeking) el.currentTime = time + 0.05; // lo que tarda en arrancar
    } else {
      // Un desfase chico se corrige acelerando un poco, sin saltos.
      const rate = c.speed * (Math.abs(late) > 0.02 ? 1 + Math.max(-0.06, Math.min(0.06, late)) : 1);
      if (Math.abs(el.playbackRate - rate) > 0.004) el.playbackRate = rate;
    }
    if (el.paused && !el.ended) el.play().catch(() => {});
  }

  #dispose(el) {
    el.gain?.disconnect();
    el.removeAttribute("src");
    el.load();
  }

  // ---------- dibujo ----------

  #draw() {
    const { canvas, ctx, project: p } = this;
    const k = canvas.width / p.width;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.fillStyle = "#000";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    const now = Math.floor(this.frame + 1e-6);
    const visible = p.clips.filter((c) => c.track > 0 && c.box && c.start <= now && end(c) > now).sort((a, b) => a.track - b.track);
    for (const c of visible) {
      const { x, y, w, h } = c.box;
      ctx.save();
      ctx.globalAlpha = c.opacity * fadeAt(c, now);
      ctx.translate(x * k, y * k);
      if (c.kind === "text") drawText(ctx, c.text, c.box, k);
      else this.#drawPicture(c, w * k, h * k);
      ctx.restore();
    }
  }

  /** Imagen actual de un clip, o undefined si no está en el cursor. */
  picture(c) {
    return c.kind === "image" ? this.#image(c.path) : this.active.get(c.id);
  }

  #drawPicture(c, w, h) {
    const src = this.picture(c);
    const width = src?.videoWidth ?? src?.naturalWidth;
    if (!width || (c.kind === "video" && src.readyState < 2)) return;
    const height = src.videoHeight ?? src.naturalHeight;
    if (c.radius > 0) {
      this.ctx.beginPath();
      this.ctx.roundRect(0, 0, w, h, cornerRadius(c.radius, w, h));
      this.ctx.clip();
    }
    const [l, t, r, b] = c.crop;
    const picture = (c.look && this.looks.draw(src, width, height, c.look)) || src;
    this.ctx.drawImage(picture, l * width, t * height, (1 - l - r) * width, (1 - t - b) * height, 0, 0, w, h);
  }

  #image(path) {
    let img = this.images.get(path);
    if (!img) {
      img = new Image();
      img.crossOrigin = "anonymous";
      img.onload = () => (this.dirty = true);
      img.src = convertFileSrc(path);
      this.images.set(path, img);
    }
    return img;
  }
}
