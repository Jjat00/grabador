// Convierte el proyecto en el trabajo que exporta el core (core/src/editor/export.rs).

import { audible, duration, joined } from "./model.js";
import { cornerRadius, drawText } from "./draw.js";

const { invoke } = window.__TAURI__.core;

async function saveCanvas(width, height, paint) {
  const canvas = new OffscreenCanvas(width, height);
  paint(canvas.getContext("2d"));
  const blob = await canvas.convertToBlob({ type: "image/png" });
  return invoke("save_asset", new Uint8Array(await blob.arrayBuffer()));
}

/** `height` es la altura del video final; el resto se escala con ella. */
export async function buildJob(p, media, { height, quality, loudness, output }) {
  const k = height / p.height;
  const even = (n) => Math.max(2, Math.round(n / 2) * 2);
  const clips = joined(p);
  const masks = new Map(); // muchos cortes comparten la misma forma
  const layers = [];
  for (const c of clips.filter((c) => c.track > 0 && c.box && c.kind !== "audio")) {
    const w = even(c.box.w * k), h = even(c.box.h * k);
    let path = c.path, mask = null;
    if (c.kind === "text") {
      path = await saveCanvas(w, h, (ctx) => drawText(ctx, c.text, c.box, w / c.box.w));
    } else if (c.radius > 0) {
      const key = `${w}x${h}:${c.radius}`;
      if (!masks.has(key)) {
        masks.set(key, await saveCanvas(w, h, (ctx) => {
          ctx.fillStyle = "#000";
          ctx.fillRect(0, 0, w, h);
          ctx.fillStyle = "#fff";
          ctx.beginPath();
          ctx.roundRect(0, 0, w, h, cornerRadius(c.radius, w, h));
          ctx.fill();
        }));
      }
      mask = masks.get(key);
    }
    const m = media(c.path);
    layers.push({
      path, mask, still: c.kind !== "video", mjpegWidth: m?.codec === "mjpeg" ? m.width : null, mislabeled: Boolean(m?.mislabeled),
      start: c.start, frames: c.frames, sourceIn: c.in, speed: c.speed,
      x: Math.round((c.box.x * k) / 2) * 2, y: Math.round((c.box.y * k) / 2) * 2, width: w, height: h,
      crop: c.crop, opacity: c.opacity, look: c.look ?? null, fadeIn: c.fadeIn, fadeOut: c.fadeOut,
    });
  }
  const sounds = clips
    .map((c) => audible(p, c))
    .filter((c) => c.frames > 0)
    .filter((c) => (c.kind === "video" || c.kind === "audio") && c.volume > 0 && media(c.path)?.hasAudio)
    .map((c) => ({ path: c.path, start: c.start, frames: c.frames, sourceIn: c.in, speed: c.speed, volume: c.volume, fadeIn: c.fadeIn, fadeOut: c.fadeOut }));
  return { width: even(p.width * k), height: even(height), fps: p.fps, frames: duration(p), quality, output, loudness, layers, sounds };
}
