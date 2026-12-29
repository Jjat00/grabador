// Panel derecho: propiedades de lo seleccionado, o del proyecto si no hay nada.

import { fit, resize, setSpeed, withLinks } from "./model.js";
import { measureText } from "./draw.js";
import { Gallery } from "../looks.js";

const ASPECTS = { "16:9": [1920, 1080], "9:16": [1080, 1920], "1:1": [1080, 1080], "4:5": [1080, 1350] };
const SPEEDS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2, 3, 4, 8];
const CORNERS = { "↖": [0, 0], "↗": [1, 0], "↙": [0, 1], "↘": [1, 1] };

const isPicture = (c) => c.kind === "video" || c.kind === "image";
const percent = (v) => `${Math.round(v * 100)} %`;
const seconds = (v) => `${v.toFixed(1)} s`;

/** Cambia el recorte sin mover ni escalar lo que queda a la vista. */
function setCrop(c, crop) {
  const [l, t, r, b] = c.crop, { x, y, w, h } = c.box;
  const fullW = w / (1 - l - r), fullH = h / (1 - t - b);
  const [nl, nt, nr, nb] = crop;
  c.box = {
    x: Math.round(x + (nl - l) * fullW), y: Math.round(y + (nt - t) * fullH),
    w: Math.round((1 - nl - nr) * fullW), h: Math.round((1 - nt - nb) * fullH),
  };
  c.crop = crop;
}

/** Recorte centrado para que lo visible tenga la proporción `ratio`. */
function cropTo(m, ratio) {
  const own = m.width / m.height;
  const x = own > ratio ? (1 - ratio / own) / 2 : 0, y = own < ratio ? (1 - own / ratio) / 2 : 0;
  return [x, y, x, y];
}

/** Coloca la cámara (o lo que sea) en una esquina, a un cuarto del ancho. */
export function toCorner(p, c, m, [right, bottom]) {
  const [l, t, r, b] = c.crop;
  const ratio = (m.width * (1 - l - r)) / (m.height * (1 - t - b));
  const w = Math.round(p.width * (p.width > p.height ? 0.25 : 0.42) * Math.min(1, ratio)), h = Math.round(w / ratio);
  const margin = Math.round(Math.min(p.width, p.height) * 0.03);
  c.box = { x: right ? p.width - w - margin : margin, y: bottom ? p.height - h - margin : margin, w, h };
}

export class Inspector {
  /** `silence` es el panel de quitar silencios (main.js). */
  constructor(root, store, silence, player) {
    Object.assign(this, { root, store, silence, player, fields: [], looks: [] });
  }

  media(c) { return this.store.media.get(c.path); }

  render() {
    const { store } = this, clips = store.selected;
    const key = JSON.stringify([clips.map((c) => [c.id, c.link]), !!this.silence.open, clips.map((c) => !!this.media(c))]);
    if (key !== this.key) {
      this.key = key;
      this.fields = [];
      this.root.innerHTML = "";
      if (this.silence.open) this.#silencePanel();
      else if (clips.length) this.#clipPanel(clips);
      else this.#projectPanel();
    }
    for (const refresh of this.fields) refresh();
  }

  // ---------- piezas ----------

  #section(title) {
    const el = document.createElement("section");
    el.innerHTML = `<span class="label"></span>`;
    el.firstChild.textContent = title;
    this.root.append(el);
    return el;
  }

  #buttons(parent, items, isOn) {
    const el = document.createElement("div");
    el.className = "seg";
    for (const [label, action, title] of items) {
      const b = document.createElement("button");
      b.textContent = label;
      b.title = title ?? "";
      b.onclick = action;
      el.append(b);
      if (isOn) this.fields.push(() => b.classList.toggle("on", isOn(label)));
    }
    parent.append(el);
  }

  #slider(parent, label, [min, max, step], format, get, onInput, onEnd) {
    const el = document.createElement("label");
    el.className = "slider";
    el.innerHTML = `<span></span><input type="range" min="${min}" max="${max}" step="${step}"><output></output>`;
    const [name, input, output] = el.children;
    name.textContent = label;
    input.oninput = () => onInput(Number(input.value));
    input.onchange = () => { onEnd?.(); input.blur(); };
    this.fields.push(() => {
      const v = get();
      if (document.activeElement !== input || Number(input.value) !== v) input.value = v;
      output.textContent = format(v);
    });
    parent.append(el);
  }

  #action(parent, label, onClick, title = "") {
    const b = document.createElement("button");
    b.className = "ghost";
    b.textContent = label;
    b.title = title;
    b.onclick = onClick;
    parent.append(b);
    return b;
  }

  // ---------- clip ----------

  #first(test) { return this.store.selected.find(test); }

  /** Cambia los clips elegidos que cumplen `test`, de una vez o en vivo. */
  #change(test, fn, live = false) {
    const run = (p) => p.clips.filter((c) => this.store.selection.has(c.id) && test(c)).forEach((c) => fn(c, p));
    if (live) this.store.live(run);
    else this.store.edit(run);
  }

  #property(parent, label, range, format, test, get, set) {
    this.#slider(parent, label, range, format, () => { const c = this.#first(test); return c ? get(c) : 0; },
      (v) => this.#change(test, (c, p) => set(c, v, p), true), () => this.store.commit());
  }

  #clipPanel(clips) {
    const head = this.#section(clips.length > 1 ? `${clips.length} clips` : { video: "Video", image: "Imagen", audio: "Audio", text: "Texto" }[clips[0].kind]);
    if (clips.length === 1 && clips[0].path) {
      const name = document.createElement("p");
      name.textContent = name.title = clips[0].path.split(/[\\/]/).pop();
      head.append(name);
    }
    if (clips.some((c) => c.link)) {
      this.#action(head, "Desvincular", () => this.store.edit((p) => {
        const ids = withLinks(p, [...this.store.selection]);
        for (const c of p.clips) if (ids.includes(c.id)) c.link = null;
      }), "Pantalla y cámara se cortan y mueven juntas; así quedan sueltas");
    }
    if (clips.some((c) => c.kind === "text")) this.#textPanel();
    if (clips.some((c) => isPicture(c) && this.media(c))) {
      this.#picturePanel();
      this.#lookPanel();
    }
    if (clips.some((c) => this.media(c)?.hasAudio)) this.#soundPanel();
    if (clips.some((c) => c.kind === "video" || c.kind === "audio")) this.#speedPanel();
    this.#fadePanel();
  }

  #picturePanel() {
    const ready = (c) => isPicture(c) && this.media(c);
    const change = (fn) => () => this.#change(ready, (c, p) => fn(c, p, this.media(c)));
    const place = this.#section("Posición");
    this.#buttons(place, Object.entries(CORNERS).map(([label, side]) => [label, change((c, p, m) => toCorner(p, c, m, side)), "En la esquina"]));
    const full = (cover) => change((c, p, m) => {
      const [l, t, r, b] = c.crop;
      c.box = fit(p, m.width * (1 - l - r), m.height * (1 - t - b), cover);
    });
    const half = (second) => change((c, p, m) => {
      const wide = p.width > p.height;
      const w = wide ? p.width / 2 : p.width, h = wide ? p.height : p.height / 2;
      c.crop = cropTo(m, w / h);
      c.radius = 0;
      c.box = { x: second && wide ? w : 0, y: second && !wide ? h : 0, w, h };
    });
    this.#buttons(place, [["Completo", full(false), "Entero dentro del cuadro"], ["Llenar", full(true), "Cubre todo el cuadro"], ["Mitad 1", half(false), "Izquierda, o arriba en vertical"], ["Mitad 2", half(true), "Derecha, o abajo en vertical"]]);
    this.#property(place, "Tamaño", [0.05, 3, 0.01], percent, ready, (c) => {
      const p = this.store.project;
      return c.box.w / p.width;
    }, (c, v, p) => {
      const { x, y, w, h } = c.box, k = (v * p.width) / w;
      c.box = { x: Math.round(x + (w - w * k) / 2), y: Math.round(y + (h - h * k) / 2), w: Math.round(w * k), h: Math.round(h * k) };
    });

    const shape = this.#section("Forma");
    this.#buttons(shape, [
      ["Recta", change((c) => { if (c.radius === 1) setCrop(c, [0, 0, 0, 0]); c.radius = 0; })],
      ["Redondeada", change((c) => { if (c.radius === 1) setCrop(c, [0, 0, 0, 0]); c.radius = 0.15; })],
      ["Círculo", change((c, p, m) => { setCrop(c, cropTo(m, 1)); c.box.h = c.box.w; c.radius = 1; })],
    ], (label) => { const r = this.#first(ready)?.radius; return label === (r === 0 ? "Recta" : r === 1 ? "Círculo" : "Redondeada"); });
    this.#property(shape, "Opacidad", [0, 1, 0.01], percent, ready, (c) => c.opacity, (c, v) => (c.opacity = v));

    const crop = this.#section("Recorte");
    ["Izquierda", "Arriba", "Derecha", "Abajo"].forEach((label, i) => {
      this.#property(crop, label, [0, 0.9, 0.005], percent, ready, (c) => c.crop[i], (c, v) => {
        const next = [...c.crop];
        next[i] = Math.min(v, 0.95 - next[(i + 2) % 4]);
        setCrop(c, next);
      });
    });
    this.#action(crop, "Quitar recorte", change((c) => { setCrop(c, [0, 0, 0, 0]); if (c.radius === 1) c.radius = 0; }));

    const twins = (p, c) => p.clips.filter((o) => o.id !== c.id && o.track === c.track && o.path === c.path);
    const first = this.#first(ready);
    if (this.store.selected.length === 1 && twins(this.store.project, first).length) {
      this.#action(this.#section("Los demás cortes"), "Aplicar a toda la pista", () => this.store.edit((p) => {
        const c = p.clips.find((o) => o.id === first.id);
        for (const o of twins(p, c)) Object.assign(o, structuredClone({ box: c.box, crop: c.crop, radius: c.radius, opacity: c.opacity, look: c.look ?? null }));
      }), "Copia posición, forma, recorte y filtro a los demás cortes de este video");
    }
  }

  #lookPanel() {
    const ready = (c) => isPicture(c) && this.media(c);
    const el = this.#section("Filtro"), box = document.createElement("div");
    box.className = "look-box";
    el.append(box);
    const gallery = new Gallery(box, this.player.looks, this.looks, {
      source: () => { const c = this.#first(ready); return c && this.player.picture(c); },
      current: () => this.#first(ready)?.look ?? null,
      onPick: (look, live) => this.#change(ready, (c) => (c.look = look && { ...look }), live),
      onEnd: () => this.store.commit(),
    });
    this.fields.push(() => gallery.refresh());
  }

  #soundPanel() {
    const heard = (c) => this.media(c)?.hasAudio;
    const el = this.#section("Sonido");
    this.#property(el, "Volumen", [0, 2, 0.01], percent, heard, (c) => c.volume, (c, v) => (c.volume = v));
    this.#buttons(el, [["Silenciar", () => this.#change(heard, (c) => (c.volume = 0))], ["Normal", () => this.#change(heard, (c) => (c.volume = 1))]],
      (label) => this.#first(heard)?.volume === (label === "Normal" ? 1 : 0));
  }

  #speedPanel() {
    const el = this.#section("Velocidad");
    const select = document.createElement("select");
    for (const s of SPEEDS) select.add(new Option(`${s}×`, s));
    select.onchange = () => {
      this.store.edit((p) => setSpeed(p, withLinks(p, [...this.store.selection]), Number(select.value)));
      select.blur();
    };
    this.fields.push(() => (select.value = this.#first((c) => c.kind === "video" || c.kind === "audio")?.speed ?? 1));
    el.append(select);
  }

  #fadePanel() {
    const el = this.#section("Fundido");
    const { fps } = this.store.project, any = () => true;
    for (const [label, key] of [["Entrada", "fadeIn"], ["Salida", "fadeOut"]]) {
      this.#property(el, label, [0, 5, 0.1], seconds, any, (c) => c[key] / fps, (c, v) => (c[key] = Math.min(c.frames, Math.round(v * fps))));
    }
  }

  #textPanel() {
    const isText = (c) => c.kind === "text";
    const update = (fn, live) => this.#change(isText, (c) => {
      fn(c.text);
      const { w, h } = measureText(c.text), { x, y, w: w0, h: h0 } = c.box;
      c.box = { x: Math.round(x + (w0 - w) / 2), y: Math.round(y + (h0 - h) / 2), w, h }; // crece desde su centro
    }, live);
    const el = this.#section("Contenido");
    const area = document.createElement("textarea");
    area.rows = 3;
    area.oninput = () => update((t) => (t.content = area.value), true);
    area.onchange = () => this.store.commit();
    this.fields.push(() => { if (document.activeElement !== area) area.value = this.#first(isText)?.text.content ?? ""; });
    el.append(area);
    this.#slider(el, "Tamaño", [16, 300, 1], (v) => `${v}`, () => this.#first(isText)?.text.size ?? 16, (v) => update((t) => (t.size = v), true), () => this.store.commit());
    const row = document.createElement("div");
    row.className = "row";
    const color = document.createElement("input");
    color.type = "color";
    color.oninput = () => update((t) => (t.color = color.value), true);
    color.onchange = () => this.store.commit();
    this.fields.push(() => (color.value = this.#first(isText)?.text.color ?? "#ffffff"));
    row.append(color);
    this.#buttons(row, [["Fondo", () => update((t) => (t.background = !t.background))], ["Negrita", () => update((t) => (t.bold = !t.bold))]],
      (label) => this.#first(isText)?.text[label === "Fondo" ? "background" : "bold"]);
    el.append(row);
    const at = (v) => () => this.#change(isText, (c, p) => {
      c.box.x = Math.round((p.width - c.box.w) / 2);
      c.box.y = Math.round((p.height - c.box.h) * v);
    });
    this.#buttons(el, [["Arriba", at(0.08)], ["Centro", at(0.5)], ["Abajo", at(0.9)]]);
  }

  // ---------- proyecto ----------

  #projectPanel() {
    const { store } = this;
    const format = this.#section("Formato");
    this.#buttons(format, Object.entries(ASPECTS).map(([label, [w, h]]) => [label, () => store.edit((p) => resize(p, w, h))]),
      (label) => { const [w, h] = ASPECTS[label], p = store.project; return p.width === w && p.height === h; });
    const help = this.#section("Atajos");
    const list = document.createElement("dl");
    for (const [key, what] of [
      ["Espacio", "Reproducir"], ["S", "Cortar en el cursor"], ["Q / W", "Quitar lo de antes / después"],
      ["Supr", "Borrar y cerrar el hueco"], ["Mayús+Supr", "Borrar y dejar el hueco"], ["J", "Pantalla y cámara juntas o por separado"], ["Mayús+clic", "Elegir varios"],
      ["← →", "Un cuadro (Mayús: 1 s)"], ["Ctrl+rueda", "Acercar"], ["Ctrl+Z / Y", "Deshacer / rehacer"], ["T", "Texto"],
    ]) {
      const dt = document.createElement("dt"), dd = document.createElement("dd");
      dt.textContent = key;
      dd.textContent = what;
      list.append(dt, dd);
    }
    help.append(list);
  }

  #silencePanel() {
    const { silence } = this;
    const el = this.#section("Quitar silencios");
    const slider = (label, range, format, key) => this.#slider(el, label, range, format, () => silence.options[key], (v) => silence.set({ [key]: v }));
    // En decibelios: el oído (y el deslizador) no son lineales.
    this.#slider(el, "Nivel", [-60, -10, 1], (v) => `${v} dB`, () => Math.round(20 * Math.log10(silence.options.level)), (v) => silence.set({ level: 10 ** (v / 20) }));
    slider("Mínimo", [0.2, 3, 0.1], seconds, "min");
    slider("Margen", [0, 0.5, 0.05], (v) => `${v.toFixed(2)} s`, "margin");
    const summary = document.createElement("p");
    el.append(summary);
    const go = this.#action(el, "Quitar", () => silence.apply());
    go.classList.add("strong");
    this.#action(el, "Cancelar", () => silence.close());
    this.fields.push(() => {
      const frames = silence.ranges.reduce((sum, [a, b]) => sum + b - a, 0);
      summary.textContent = silence.ranges.length ? `${silence.ranges.length} silencios · ${seconds(frames / this.store.project.fps)} menos` : "No hay silencios con estos ajustes";
      go.disabled = !silence.ranges.length;
    });
  }
}
