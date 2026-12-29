// Dibujo compartido por la vista previa y la exportación: lo que se ve es lo que sale.

const FONT = '"Inter", system-ui, sans-serif';
const LINE = 1.25;
let measurer;

export const newText = (size) => ({ content: "Título", size, color: "#ffffff", background: true, bold: true });

const fontOf = (t, k = 1) => `${t.bold ? 700 : 400} ${t.size * k}px ${FONT}`;
const padding = (t) => (t.background ? { x: t.size * 0.5, y: t.size * 0.28 } : { x: t.size * 0.1, y: t.size * 0.05 });

/** Tamaño que ocupa un texto, en píxeles del proyecto. */
export function measureText(t) {
  measurer ??= document.createElement("canvas").getContext("2d");
  measurer.font = fontOf(t);
  const lines = t.content.split("\n");
  const pad = padding(t);
  const width = Math.max(t.size * 0.5, ...lines.map((l) => measurer.measureText(l).width));
  return { w: Math.ceil(width + pad.x * 2), h: Math.ceil(lines.length * t.size * LINE + pad.y * 2) };
}

/** Dibuja el texto en (0, 0) con escala `k`. */
export function drawText(ctx, t, box, k) {
  const pad = padding(t);
  if (t.background) {
    ctx.fillStyle = "rgba(0,0,0,.72)";
    ctx.beginPath();
    ctx.roundRect(0, 0, box.w * k, box.h * k, t.size * 0.18 * k);
    ctx.fill();
  }
  ctx.font = fontOf(t, k);
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  if (!t.background) {
    ctx.shadowColor = "rgba(0,0,0,.65)";
    ctx.shadowBlur = t.size * 0.14 * k;
  }
  ctx.fillStyle = t.color;
  t.content.split("\n").forEach((line, i) => ctx.fillText(line, (box.w / 2) * k, (pad.y + (i + 0.5) * t.size * LINE) * k));
}

/** Radio de las esquinas en píxeles; `radius` 1 = círculo. */
export const cornerRadius = (radius, w, h) => (radius * Math.min(w, h)) / 2;

/** Opacidad (y volumen) de un clip en un cuadro por sus fundidos. */
export function fadeAt(c, frame) {
  const into = frame - c.start, left = c.start + c.frames - frame;
  let a = 1;
  if (c.fadeIn) a = Math.min(a, into / c.fadeIn);
  if (c.fadeOut) a = Math.min(a, left / c.fadeOut);
  return Math.min(1, Math.max(0, a));
}
