// node --test "ui-tests/*.mjs"
import test from "node:test";
import assert from "node:assert/strict";
import * as m from "../ui/editor/model.js";

// Pantalla (1) y cámara (2) vinculadas, 100 cuadros, y música (−1).
function sample() {
  const p = m.newProject("x");
  p.clips.push(
    m.newClip("video", { id: "s", link: "L", path: "s.mp4", track: 1, frames: 100 }),
    m.newClip("video", { id: "c", link: "L", path: "c.mov", track: 2, frames: 100 }),
    m.newClip("audio", { id: "m", path: "m.mp3", track: -1, frames: 300 }),
  );
  return p;
}
const on = (p, track) => p.clips.filter((c) => c.track === track).sort((a, b) => a.start - b.start).map((c) => [c.start, c.frames, +(c.in * 30).toFixed(3)]);

test("cortar parte pantalla y cámara, y cada mitad queda vinculada", () => {
  const p = sample();
  m.split(p, 40);
  assert.deepEqual(on(p, 1), [[0, 40, 0], [40, 60, 40]]);
  assert.deepEqual(on(p, 2), on(p, 1));
  assert.deepEqual(on(p, -1), [[0, 300, 0]]);
  const right = p.clips.filter((c) => c.start === 40);
  assert.equal(right[0].link, right[1].link);
  assert.notEqual(right[0].link, "L");
});

test("quitar rangos junta lo que queda y no toca la música", () => {
  const p = sample();
  m.cutRanges(p, [[10, 20], [50, 60], [55, 70], [90, 100]]);
  assert.deepEqual(on(p, 1), [[0, 10, 0], [10, 30, 20], [40, 20, 70]]);
  assert.deepEqual(on(p, 2), on(p, 1));
  assert.deepEqual(on(p, -1), [[0, 300, 0]]);
});

test("borrar cierra el hueco solo si queda vacío", () => {
  const p = sample();
  const right = m.split(p, 40);
  m.remove(p, ["c"], true); // solo la cámara: la pantalla sigue ahí
  assert.equal(m.find(p, right[0]).start, 40);
  m.remove(p, ["s"], true);
  assert.deepEqual([on(p, 1), on(p, 2)], [[[0, 60, 40]], [[0, 60, 40]]]);
});

test("mover no encima clips ni sale del inicio", () => {
  const p = sample();
  const right = m.split(p, 40);
  assert.equal(m.move(p, right, -10), false);
  assert.equal(m.move(p, right, 25), true);
  assert.deepEqual(on(p, 1), [[0, 40, 0], [65, 60, 40]]);
  assert.equal(m.move(p, ["m"], 0, () => 1), false);
  assert.equal(m.move(p, right, -999), false);
});

test("recortar respeta el archivo y los vecinos", () => {
  const p = sample();
  const right = m.split(p, 40);
  const length = () => 100 / 30;
  m.trim(p, right, "start", 0, length); // choca con la mitad izquierda
  assert.deepEqual(on(p, 1)[1], [40, 60, 40]);
  m.trim(p, right, "start", 50, length);
  assert.deepEqual(on(p, 1)[1], [50, 50, 50]);
  m.trim(p, right, "end", 500, length); // no hay más video
  assert.deepEqual(on(p, 2)[1], [50, 50, 50]);
  m.trim(p, right, "start", 45, length);
  assert.deepEqual(on(p, 1)[1], [45, 55, 45]);
});

test("cambiar la velocidad corre lo que sigue", () => {
  const p = sample();
  m.split(p, 40);
  m.setSpeed(p, ["s", "c"], 2);
  assert.deepEqual(on(p, 1), [[0, 20, 0], [20, 60, 40]]);
  assert.deepEqual(on(p, 2), on(p, 1));
});

test("encuentra silencios con margen", () => {
  const p = sample(); // 100 cuadros = 3,33 s = 167 picos
  const peaks = Array(167).fill(200);
  peaks.fill(5, 50, 100); // 1 s a 2 s
  peaks.fill(5, 120, 125); // 0,1 s: muy corto
  const cfg = { level: 0.02, min: 0.4, margin: 0.1 };
  assert.deepEqual(m.silences(p, m.find(p, "s"), peaks, cfg), [[33, 57]]);
  const c = m.find(p, "s");
  Object.assign(c, { in: 1, start: 300, speed: 2, frames: 30 });
  assert.deepEqual(m.silences(p, c, peaks, cfg), [[300, 313]]);
});

test("une cortes que no quitaron nada", () => {
  const p = sample();
  m.split(p, 40);
  assert.equal(m.joined(p).length, 3);
  m.find(p, "s").volume = 0.5;
  assert.equal(m.joined(p).length, 4);
});

test("pasar a vertical mantiene la cámara en su esquina", () => {
  const p = sample();
  m.find(p, "s").box = { x: 0, y: 0, w: 1920, h: 1080 };
  m.find(p, "c").box = { x: 1400, y: 770, w: 480, h: 270 };
  m.resize(p, 1080, 1920);
  assert.deepEqual(m.find(p, "s").box, { x: 0, y: 656, w: 1080, h: 608 });
  const c = m.find(p, "c").box;
  assert.ok(c.x + c.w > 1040 && c.y + c.h > 1800 && c.x + c.w <= 1080 && c.y + c.h <= 1920, JSON.stringify(c));
});

test("solo es silencio si callan todas las voces", () => {
  const p = sample();
  const a = Array(167).fill(200), b = Array(167).fill(5);
  a.fill(5, 50, 100); // 1 s a 2 s
  b.fill(200, 70, 80); // la otra voz habla de 1,4 s a 1,6 s
  const voices = [m.find(p, "s"), m.find(p, "c")];
  const quiet = m.quietRanges(p, voices, (c) => (c.id === "s" ? a : b), { level: 0.02, min: 0.3, margin: 0 });
  assert.deepEqual(quiet, [[30, 42], [48, 60]]);
});

test("el nivel automático queda entre el ruido y la voz", () => {
  const amp = (x) => Math.sqrt(x) * 255;
  const level = m.autoLevel([...Array(50).fill(amp(0.004)), ...Array(50).fill(amp(0.4))]);
  assert.ok(level > 0.01 && level < 0.1, String(level));
});

test("un clic suelto no parte un silencio, una palabra corta sí", () => {
  const p = sample();
  const peaks = Array(167).fill(200);
  peaks.fill(5, 50, 100);
  peaks.fill(200, 70, 73); // 0,06 s
  const quiet = () => m.silences(p, m.find(p, "s"), peaks, { level: 0.02, min: 0.3, margin: 0 }).length;
  assert.equal(quiet(), 1);
  peaks.fill(200, 70, 80); // 0,2 s
  assert.equal(quiet(), 2);
});

test("cambiar de formato muchas veces no encoge nada", () => {
  const p = sample();
  const screen = m.find(p, "s"), camera = m.find(p, "c");
  screen.box = { x: 0, y: 0, w: 1920, h: 1080 };
  camera.box = { x: 1408, y: 778, w: 480, h: 270 };
  const text = m.newClip("text", { id: "t", track: 3, frames: 9, text: { size: 76 }, box: { x: 300, y: 800, w: 1300, h: 200 } });
  p.clips.push(text);
  const before = structuredClone([screen.box, camera.box, text.box, text.text.size]);
  for (let i = 0; i < 20; i++) {
    for (const [w, h] of [[1080, 1920], [1080, 1080], [1080, 1350]]) {
      m.resize(p, w, h);
      assert.equal(screen.box.w, w); // llena el ancho
      assert.equal(camera.box.w, 480);
      for (const { box } of p.clips.filter((c) => c.box)) {
        assert.ok(box.x >= 0 && box.y >= 0 && box.x + box.w <= w && box.y + box.h <= h, JSON.stringify(box));
      }
    }
  }
  m.resize(p, 1920, 1080);
  assert.deepEqual([screen.box, camera.box, text.box, text.text.size], before);
});

test("lo que se mueve en un formato manda en los siguientes", () => {
  const p = sample();
  const camera = m.find(p, "c");
  camera.box = { x: 1408, y: 778, w: 480, h: 270 };
  m.resize(p, 1080, 1920);
  camera.box = { x: 0, y: 0, w: 600, h: 338 };
  m.resize(p, 1920, 1080);
  assert.deepEqual(camera.box, { x: 0, y: 0, w: 600, h: 338 });
});

test("un corte sin hueco a los lados se mueve subiendo de pista", () => {
  const p = sample();
  m.split(p, 40);
  assert.equal(m.moveOrStack(p, ["c"], 10), true); // solo la cámara
  assert.deepEqual([m.find(p, "c").track, m.find(p, "c").start, m.find(p, "s").start], [3, 10, 0]);
  const q = sample();
  m.split(q, 40);
  assert.equal(m.moveOrStack(q, ["s", "c"], 10), true); // las dos, en el mismo orden
  assert.deepEqual([m.find(q, "s").track, m.find(q, "c").track], [3, 4]);
});
