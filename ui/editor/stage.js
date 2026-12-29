// Marco sobre la vista previa: elegir, mover y cambiar de tamaño las capas.

import { end } from "./model.js";
import { measureText } from "./draw.js";

const SNAP = 8; // píxeles de pantalla

export class Stage {
  constructor(area, canvas, store, player) {
    Object.assign(this, { area, canvas, store, player });
    this.frame = document.createElement("div");
    this.frame.className = "frame hidden";
    this.frame.innerHTML = ["nw", "ne", "sw", "se"].map((h) => `<i data-h="${h}"></i>`).join("");
    area.append(this.frame);
    new ResizeObserver(() => this.layout()).observe(area);
    area.addEventListener("pointerdown", (e) => this.#down(e));
  }

  /** Ajusta el canvas al espacio disponible con la proporción del proyecto. */
  layout() {
    const p = this.store.project;
    if (!p) return;
    const { clientWidth: w, clientHeight: h } = this.area;
    this.k = Math.max(0.01, Math.min((w - 40) / p.width, (h - 40) / p.height));
    const cw = p.width * this.k, ch = p.height * this.k;
    Object.assign(this.canvas.style, { width: `${cw}px`, height: `${ch}px`, left: `${(w - cw) / 2}px`, top: `${(h - ch) / 2}px` });
    const pixels = Math.round(Math.min(p.width, cw * devicePixelRatio));
    if (this.canvas.width !== pixels) {
      this.canvas.width = pixels;
      this.canvas.height = Math.round((pixels * p.height) / p.width);
    }
    this.player.refresh();
    this.update();
  }

  /** Capas visibles en el cursor, la de encima primero. */
  #visible() {
    const f = Math.floor(this.player.frame);
    return this.store.project.clips.filter((c) => c.track > 0 && c.box && c.start <= f && end(c) > f).sort((a, b) => b.track - a.track);
  }

  current() {
    return this.#visible().find((c) => this.store.selection.has(c.id));
  }

  update() {
    const c = this.player.playing ? null : this.current();
    this.frame.classList.toggle("hidden", !c);
    if (!c) return;
    const left = parseFloat(this.canvas.style.left), top = parseFloat(this.canvas.style.top);
    Object.assign(this.frame.style, {
      left: `${left + c.box.x * this.k}px`, top: `${top + c.box.y * this.k}px`,
      width: `${c.box.w * this.k}px`, height: `${c.box.h * this.k}px`,
    });
  }

  #down(e) {
    if (e.button !== 0) return;
    const { store, area } = this;
    const bounds = this.canvas.getBoundingClientRect();
    const x = (e.clientX - bounds.left) / this.k, y = (e.clientY - bounds.top) / this.k;
    const handle = e.target.dataset.h;
    let clip = this.current();
    if (!handle) {
      const inside = ({ box: b }) => x >= b.x && x < b.x + b.w && y >= b.y && y < b.y + b.h;
      const over = this.#visible().find(inside);
      if (!over) return store.select([]);
      if (over !== clip) store.select([over.id], e.shiftKey);
      clip = over;
    }
    this.player.toggle(false);
    const start = { ...clip.box }, size = clip.text?.size;
    const visible = new Set(this.#visible().map((c) => c.id));
    const ids = [...store.selection].filter((id) => id === clip.id || !visible.has(id)); // los demás tramos elegidos de esa capa
    const same = (c) => ids.includes(c.id) && c.track === clip.track;
    const onMove = (ev) => {
      const dx = (ev.clientX - e.clientX) / this.k, dy = (ev.clientY - e.clientY) / this.k;
      if (Math.hypot(dx, dy) * this.k < 3) return;
      const box = handle ? this.#resized(start, handle, dx, dy) : this.#moved(start, dx, dy, ev.altKey);
      store.live((p) => {
        for (const c of p.clips.filter(same)) {
          if (c.text) {
            c.text.size = Math.max(8, Math.round((size * box.w) / start.w));
            c.box = handle ? { ...box, ...measureText(c.text) } : { ...c.box, x: box.x, y: box.y };
          } else c.box = { ...box };
        }
      });
    };
    area.setPointerCapture(e.pointerId);
    area.addEventListener("pointermove", onMove);
    area.addEventListener("lostpointercapture", () => {
      area.removeEventListener("pointermove", onMove);
      store.commit();
    }, { once: true });
  }

  /** Mueve la capa; se pega a los bordes, al centro y a un margen (Alt lo evita). */
  #moved(b, dx, dy, free) {
    const p = this.store.project, margin = Math.round(Math.min(p.width, p.height) * 0.03);
    const stick = (pos, size, total) => {
      if (free) return Math.round(pos);
      const targets = [0, margin, (total - size) / 2, total - size - margin, total - size];
      const near = targets.find((t) => Math.abs(t - pos) * this.k < SNAP);
      return Math.round(near ?? pos);
    };
    return { ...b, x: stick(b.x + dx, b.w, p.width), y: stick(b.y + dy, b.h, p.height) };
  }

  /** Cambia el tamaño con la esquina opuesta fija y sin deformar. */
  #resized(b, handle, dx, dy) {
    const left = handle.includes("w"), top = handle.includes("n");
    const k = Math.max(20 / Math.min(b.w, b.h), 1 + ((left ? -dx : dx) / b.w + (top ? -dy : dy) / b.h) / 2);
    const w = Math.round(b.w * k), h = Math.round(b.h * k);
    return { x: left ? b.x + b.w - w : b.x, y: top ? b.y + b.h - h : b.y, w, h };
  }
}
