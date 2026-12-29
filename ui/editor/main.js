// Editor: une la línea de tiempo, la vista previa, el panel y los comandos de la app.

import * as m from "./model.js";
import { measureText, newText } from "./draw.js";
import { buildJob } from "./export.js";
import { LookRenderer } from "../looks.js";
import { Inspector, toCorner } from "./inspector.js";
import { Player } from "./player.js";
import { Stage } from "./stage.js";
import { Store } from "./store.js";
import { Timeline, timecode } from "./timeline.js";

export { store, player, timeline }; // para las pruebas

const { invoke, Channel } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { open, save } = window.__TAURI__.dialog;
const win = window.__TAURI__.window.getCurrentWindow();
const $ = (id) => document.getElementById(id);

const VIDEO = ["mp4", "mov", "mkv", "webm", "avi", "m4v", "mts"];
const AUDIO = ["mp3", "wav", "m4a", "aac", "ogg", "flac", "wma", "opus"];
const IMAGE = ["png", "jpg", "jpeg", "webp", "bmp"];
const STILL_SECONDS = 5;

const fileName = (path) => path.split(/[\\/]/).pop();
const stem = (path) => fileName(path).replace(/\.[^.]+$/, "");
const folder = (path) => path.slice(0, path.length - fileName(path).length);

const store = new Store();
const player = new Player($("view"), (path) => store.media.get(path), new LookRenderer(() => player.refresh(), (e) => fail(e)), onFrame);
const timeline = new Timeline($("timeline"), store, player);
const stage = new Stage($("stage"), $("view"), store, player);

// ---------- mensajes ----------

let toastTimer;
function toast(text, error = false) {
  $("toast").textContent = text;
  $("toast").className = error ? "error" : "";
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $("toast").classList.add("hidden"), error ? 7000 : 3500);
}
const fail = (e) => toast(String(e), true);

// ---------- silencios ----------

const silence = {
  open: false,
  options: { level: 0.02, min: 0.5, margin: 0.12 },
  ranges: [],
  /** Clips con voz: suenan y se cortan con el video (la música no). */
  voices: () => store.project.clips.filter((c) => (c.track > 0 || c.link) && c.volume > 0 && store.media.get(c.path)?.peaks?.length),
  toggle() {
    if (this.open) return this.close();
    const voices = this.voices();
    if (!voices.length) return fail("No hay clips con voz en la línea de tiempo");
    player.toggle(false);
    this.options.level = m.autoLevel(voices.flatMap((c) => {
      const from = Math.floor(c.in * 50), to = from + Math.ceil((c.frames / store.project.fps) * c.speed * 50);
      return store.media.get(c.path).peaks.slice(from, to);
    }));
    this.open = true;
    refresh();
  },
  set(options) {
    Object.assign(this.options, options);
    refresh();
  },
  update() {
    this.ranges = this.open ? m.quietRanges(store.project, this.voices(), (c) => store.media.get(c.path).peaks, this.options) : [];
    timeline.marks = this.ranges;
  },
  apply() {
    const { ranges } = this;
    this.open = false;
    store.edit((p) => m.cutRanges(p, ranges));
    player.seek(0);
    toast(`✓ ${ranges.length} silencios quitados`);
  },
  close() {
    this.open = false;
    refresh();
  },
};
const inspector = new Inspector($("inspector"), store, silence, player);

// ---------- refresco ----------

function onFrame(frame, playing) {
  const p = store.project;
  $("time").textContent = `${timecode(frame, p.fps)} / ${timecode(m.duration(p), p.fps)}`;
  $("play").classList.toggle("on", playing);
  if (playing) timeline.follow();
  stage.update();
  timeline.draw();
}

let shape;
function refresh(edited = false) {
  const p = store.project;
  player.setProject(p);
  const now = `${p.width}x${p.height}`;
  if (shape !== now) {
    shape = now;
    stage.layout();
  }
  silence.update();
  inspector.render();
  onFrame(player.frame, player.playing);
  $("undo").disabled = !store.canUndo;
  $("redo").disabled = !store.canRedo;
  $("empty").classList.toggle("hidden", p.clips.length > 0);
  for (const id of ["split", "remove", "export", "silences"]) $(id).disabled = !p.clips.length;
  if (edited) scheduleSave();
}
store.onChange(refresh);

// ---------- proyectos ----------

let saveTimer;
function scheduleSave() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(saveNow, 500);
}
async function saveNow() {
  clearTimeout(saveTimer);
  saveTimer = null;
  const p = store.project;
  if (p?.clips.length) await invoke("save_project", { name: p.name, json: JSON.stringify(p) }).catch(fail);
}

async function listProjects() {
  const list = await invoke("list_projects");
  const select = $("projects"), { name } = store.project;
  select.innerHTML = "";
  if (!list.some((q) => q.name === name)) select.add(new Option(name, name));
  for (const q of list.slice(0, 30)) select.add(new Option(q.name, q.name));
  select.add(new Option("+ Proyecto nuevo", ""));
  select.value = name;
}

function emptyProject() {
  const now = new Date(), two = (n) => String(n).padStart(2, "0");
  const date = `${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}`;
  return m.newProject(`proyecto_${date}_${[now.getHours(), now.getMinutes(), now.getSeconds()].map(two).join("-")}`);
}

async function show(project) {
  if (saveTimer) await saveNow();
  player.toggle(false);
  silence.open = false;
  store.load(project);
  player.seek(0);
  await listProjects();
  await Promise.all([...new Set(project.clips.map((c) => c.path).filter(Boolean))].map(loadMedia));
  refresh(repair(store.project));
  timeline.fit();
}

/** En los proyectos de la versión 1, cambiar de formato encogía las capas cada vez. */
function repair(p) {
  if (p.version !== 1) return false;
  p.version = 2;
  for (const c of p.clips) {
    const media = store.media.get(c.path);
    if (!c.box || !media || c.box.w >= p.width * 0.15) continue;
    const [l, t, r, b] = c.crop;
    if (c.track === 1) c.box = m.fit(p, media.width * (1 - l - r), media.height * (1 - t - b));
    else toCorner(p, c, media, [1, 1]);
  }
  return true;
}

async function openProject(name) {
  const json = await invoke("load_project", { name });
  if (json) await show(JSON.parse(json));
  return Boolean(json);
}

/** Abre una grabación: su proyecto si ya se editó, o uno nuevo ya montado. */
async function openRecording(files) {
  const name = stem(files[0]).replace(/_camara$/, "");
  if (await openProject(name)) return;
  await show(m.newProject(name));
  const [main, camera] = await Promise.all(files.map(loadMedia));
  if (!main) return;
  store.live((p) => {
    adopt(p, main);
    const link = camera ? m.newId() : null;
    const screen = place(p, main, { track: 1, link });
    if (!camera) return;
    // Las dos grabaciones llevan el mismo audio: suena solo el de la pantalla.
    const cam = place(p, camera, { track: 2, link, volume: main.hasAudio ? 0 : 1, radius: 0.15 });
    toCorner(p, cam, camera, [1, 1]);
    if (Math.abs(cam.frames - screen.frames) < p.fps) cam.frames = screen.frames = Math.min(cam.frames, screen.frames);
  });
  store.load(store.project); // recién montado: no hay nada que deshacer
  await saveNow();
  await listProjects();
  timeline.fit();
}

// ---------- archivos ----------

const loading = new Map(); // ruta → { promesa, avance }

function showLoading() {
  const jobs = [...loading.entries()];
  $("loading").classList.toggle("hidden", !jobs.length);
  $("loading").textContent = jobs.map(([path, j]) => `Preparando ${fileName(path)} · ${Math.round(j.progress * 100)} %`).join("\n");
}

function loadMedia(path) {
  if (store.media.has(path)) return Promise.resolve(store.media.get(path));
  if (loading.has(path)) return loading.get(path).promise;
  const job = { progress: 0 };
  const progress = new Channel();
  progress.onmessage = (v) => { job.progress = v; showLoading(); };
  job.promise = invoke("editor_media", { path, progress })
    .then((media) => { store.media.set(path, media); return media; }, (e) => { fail(e); return null; })
    .finally(() => { loading.delete(path); showLoading(); });
  loading.set(path, job);
  showLoading();
  return job.promise;
}

/** El primer video decide el formato y los cuadros por segundo del proyecto. */
function adopt(p, media) {
  if (p.clips.length || media.kind === "audio") return;
  Object.assign(p, media.height > media.width ? { width: 1080, height: 1920 } : { width: 1920, height: 1080 });
  if (media.kind === "video") p.fps = media.fps > 45 ? 60 : 30;
}

function place(p, media, props) {
  const frames = media.kind === "image" ? STILL_SECONDS * p.fps : Math.max(1, Math.floor(media.duration * p.fps));
  const clip = m.newClip(media.kind, { path: media.path, frames, look: media.look ?? null, box: media.kind === "audio" ? null : m.fit(p, media.width, media.height), ...props });
  p.clips.push(clip);
  return clip;
}

/** Agrega archivos en el cursor, o donde se soltaron (`y` en la línea de tiempo). */
async function addFiles(paths, frame = Math.round(player.frame), y = null) {
  const known = paths.filter((p) => [...VIDEO, ...AUDIO, ...IMAGE].includes(p.split(".").pop().toLowerCase()));
  if (known.length < paths.length) fail("Algunos archivos no son de video, audio ni imagen");
  const files = (await Promise.all(known.map(loadMedia))).filter(Boolean);
  if (!files.length) return;
  const fresh = !store.project.clips.length;
  const ids = store.edit((p) => {
    adopt(p, files.find((f) => f.kind === "video") ?? files[0]);
    // Con el cursor al final, lo nuevo va a continuación y no encima.
    if (y === null && frame >= m.duration(p) - 1) frame = m.duration(p);
    return files.map((media) => {
      const audio = media.kind === "audio";
      const start = audio && y === null && !fresh && frame >= m.duration(p) ? 0 : frame;
      const clip = place(p, media, { start });
      p.clips.pop();
      const left = m.duration(p) - start;
      if (audio && left > 0) clip.frames = Math.min(clip.frames, left); // la música no alarga el video
      clip.track = y === null ? m.freeTrack(p, audio ? -1 : 1, start, m.end(clip)) : timeline.dropTrack(y, audio, start, clip.frames);
      p.clips.push(clip);
      if (!audio) frame = m.end(clip);
      return clip.id;
    });
  });
  store.select(ids);
  if (fresh) timeline.fit();
}

async function pickFiles() {
  const paths = await open({ multiple: true, filters: [{ name: "Video, audio e imagen", extensions: [...VIDEO, ...AUDIO, ...IMAGE] }] });
  if (paths) await addFiles(paths);
}

window.__TAURI__.webview.getCurrentWebview().onDragDropEvent(({ payload }) => {
  document.body.classList.toggle("dropping", payload.type === "enter" || payload.type === "over");
  if (payload.type !== "drop" || !payload.paths.length) return;
  const x = payload.position.x / devicePixelRatio, y = payload.position.y / devicePixelRatio;
  const area = $("timeline").getBoundingClientRect();
  if (y > area.top && store.project.clips.length) addFiles(payload.paths, timeline.frameAt(x - area.left), y - area.top).catch(fail);
  else addFiles(payload.paths).catch(fail);
});

// ---------- acciones ----------

const cursor = () => Math.round(player.frame);

function split() {
  const at = cursor(), chosen = m.withLinks(store.project, [...store.selection]);
  const hit = store.project.clips.filter((c) => chosen.includes(c.id) && c.start < at && m.end(c) > at);
  store.edit((p) => m.split(p, at, hit.length ? hit.map((c) => c.id) : undefined));
}

function remove({ ripple = true, alt = false } = {}) {
  if (!store.selection.size) return;
  store.edit((p) => m.remove(p, timeline.group([...store.selection], alt), ripple));
  player.seek(player.frame);
}

/** Pantalla y cámara juntas, o cada una por su lado. Se recuerda. */
function setTogether(on) {
  timeline.together = on;
  localStorage.setItem("juntas", on ? "1" : "0");
  $("together").classList.toggle("on", on);
  $("together").setAttribute("aria-pressed", on);
  timeline.draw();
}

/** Quita desde el corte anterior hasta el cursor, o del cursor al siguiente. */
function trimToCursor(before) {
  const at = cursor();
  const clip = store.project.clips.filter((c) => c.track > 0 && c.start <= at && m.end(c) > at).sort((a, b) => a.track - b.track)[0];
  if (!clip) return;
  const range = before ? [clip.start, at] : [at, m.end(clip)];
  store.edit((p) => m.cutRanges(p, [range]));
  player.seek(range[0]);
}

function addText() {
  const start = cursor();
  const id = store.edit((p) => {
    const frames = 3 * p.fps;
    const text = newText(Math.round(Math.min(p.width, p.height) * 0.07));
    const size = measureText(text);
    const top = Math.max(0, ...p.clips.filter((c) => c.start < start + frames && m.end(c) > start).map((c) => c.track));
    const box = { x: Math.round((p.width - size.w) / 2), y: Math.round((p.height - size.h) * 0.85), ...size };
    const clip = m.newClip("text", { text, start, frames, box, track: m.freeTrack(p, top + 1, start, start + frames) });
    p.clips.push(clip);
    return clip.id;
  });
  store.select([id]);
  $("inspector").querySelector("textarea")?.select();
}

const actions = {
  add: () => pickFiles().catch(fail),
  text: addText,
  split,
  remove: () => remove(),
  silences: () => silence.toggle(),
  together: () => { setTogether(!timeline.together); toast(timeline.together ? "Pantalla y cámara juntas" : "Cada clip por separado (Mayús+clic elige varios)"); },
  undo: () => store.undo(),
  redo: () => store.redo(),
  play: () => player.toggle(),
  first: () => player.seek(0),
  zoomIn: () => timeline.zoom(1.5),
  zoomOut: () => timeline.zoom(1 / 1.5),
  fit: () => timeline.fit(),
  min: () => win.minimize(),
  max: () => win.toggleMaximize(),
  close: () => win.close(),
};
for (const [id, action] of Object.entries(actions)) {
  $(id).onclick = () => { $(id).blur(); action(); };
}

const keys = {
  " ": () => player.toggle(),
  s: split,
  q: () => trimToCursor(true),
  w: () => trimToCursor(false),
  t: addText,
  j: () => setTogether(!timeline.together),
  Delete: (e) => remove({ ripple: !e.shiftKey, alt: e.altKey }),
  Backspace: (e) => remove({ ripple: !e.shiftKey, alt: e.altKey }),
  ArrowLeft: (e) => { player.toggle(false); player.seek(cursor() - (e.shiftKey ? store.project.fps : 1)); },
  ArrowRight: (e) => { player.toggle(false); player.seek(cursor() + (e.shiftKey ? store.project.fps : 1)); },
  Home: () => player.seek(0),
  End: () => player.seek(m.duration(store.project)),
  "+": () => timeline.zoom(1.5),
  "-": () => timeline.zoom(1 / 1.5),
  Escape: () => (silence.open ? silence.close() : store.select([])),
};
const ctrlKeys = {
  z: (e) => (e.shiftKey ? store.redo() : store.undo()),
  y: () => store.redo(),
  a: () => store.select(store.project.clips.map((c) => c.id)),
  s: () => saveNow().then(() => toast("✓ Guardado (se guarda solo)")),
};
addEventListener("keydown", (e) => {
  if ($("dialog").open || e.target.matches("textarea, input:not([type=range])")) {
    if (e.key === "Escape") e.target.blur();
    return;
  }
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  const action = (e.ctrlKey ? ctrlKeys : keys)[key];
  if (!action) return;
  e.preventDefault();
  action(e);
});

$("projects").onchange = async () => {
  const { value } = $("projects");
  $("projects").blur();
  try {
    if (value) await openProject(value);
    else await show(emptyProject());
  } catch (e) { fail(e); }
};

// ---------- exportar ----------

let exporting = false;

function exportStep(step) {
  for (const el of $("dialog").querySelectorAll("[data-step]")) el.classList.toggle("hidden", el.dataset.step !== step);
}

$("export").onclick = () => {
  player.toggle(false);
  const missing = store.project.clips.find((c) => c.path && !store.media.has(c.path));
  if (missing) return fail(`Falta ${fileName(missing.path)}: vuelve a ponerlo en su lugar o quita ese clip`);
  exportStep("options");
  $("dialog").showModal();
};
$("dialog").oncancel = (e) => { if (exporting) e.preventDefault(); };
$("dismiss").onclick = $("done").onclick = () => $("dialog").close();

$("exportGo").onclick = async () => {
  const p = store.project;
  const source = p.clips.find((c) => c.path)?.path;
  const output = await save({ defaultPath: `${source ? folder(source) : ""}${p.name}_editado.mp4`, filters: [{ name: "Video MP4", extensions: ["mp4"] }] });
  if (!output) return;
  const side = Number($("size").value);
  const progress = new Channel();
  progress.onmessage = (v) => {
    $("bar").value = v;
    $("percent").textContent = `${Math.floor(v * 100)} %`;
  };
  progress.onmessage(0);
  exportStep("progress");
  exporting = true;
  try {
    const job = await buildJob(p, (path) => store.media.get(path), {
      height: Math.round((p.height * side) / Math.min(p.width, p.height)), quality: $("quality").value, loudness: $("loudness").checked, output,
    });
    await invoke("export_video", { job, progress });
    $("output").textContent = output;
    exportStep("done");
  } catch (e) {
    $("dialog").close();
    fail(e);
  } finally {
    exporting = false;
  }
};
$("exportCancel").onclick = () => invoke("cancel_export");
$("playExported").onclick = () => invoke("show_exported", { play: true }).catch(fail);
$("showExported").onclick = () => invoke("show_exported", { play: false }).catch(fail);

// ---------- inicio ----------

win.onCloseRequested(async (e) => {
  if (exporting) {
    e.preventDefault();
    return toast("Se está exportando: espera o cancela primero", true);
  }
  await saveNow();
});

listen("abrir", ({ payload }) => openRecording(payload).catch(fail));

setTogether(localStorage.getItem("juntas") !== "0");

(async () => {
  await document.fonts.load('700 20px "Inter"');
  inspector.looks = await invoke("list_looks");
  const files = await invoke("editor_files");
  if (files.length) return openRecording(files);
  const [last] = await invoke("list_projects");
  if (!last || !(await openProject(last.name))) await show(emptyProject());
})().catch(fail);
