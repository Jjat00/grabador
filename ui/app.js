import { Gallery, LookRenderer, lookName } from "./looks.js";

const { invoke } = window.__TAURI__.core;
const { getCurrentWindow, LogicalSize } = window.__TAURI__.window;
const win = getCurrentWindow();
const $ = (id) => document.getElementById(id);

const MCP_COMMAND = "claude mcp add grabador -- grabador mcp";
const SYSTEM_HINT = /desktop|stereo|estéreo|mix|loopback|what u hear|virtual audio/i;

let cfg = {};
let state = { status: "idle" };
let monitors = [];
let cameras = [];
let lastFile;
let busy = false;
let flashTimer;

// ---------- utilidades ----------

const pad = (n) => String(n).padStart(2, "0");
const clock = (s) => `${pad(Math.floor(s / 3600))}:${pad(Math.floor((s % 3600) / 60))}:${pad(Math.floor(s % 60))}`;
const basename = (p) => p.split(/[\\/]/).pop();
const isActive = (s) => ["starting", "recording", "finishing"].includes(s);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Fuente que se graba ahora (o se grabaría): pantalla, camara o ambas.
const source = () => (isActive(state.status) && state.source) || cfg.source || "pantalla";
const usesCamera = () => source() !== "pantalla";

// Cámara elegida (o la primera) y su modo máximo.
function camera() {
  if (isActive(state.status) && state.camera_mode) return { name: state.camera, best: state.camera_mode };
  return cameras.find((c) => c.name === cfg.camera) ?? cameras[0];
}
// En vertical se guarda solo la imagen, sin las barras negras (core/src/vertical.rs).
const isTall = (img) => Boolean(img) && img.naturalHeight > img.naturalWidth;
function camMode(c, tall = false) {
  if (!c?.best) return "";
  const { width, height, fps } = c.best;
  return `${tall ? Math.round(height * 9 / 256) * 16 : width}×${height}·${Math.round(fps)}`;
}

// Lo que se graba (o se grabaría) a su resolución nativa.
function resolution() {
  const m = monitors.find((m) => m.index === state.target);
  const screen = m ? (monitors.length > 1 ? `MONITOR ${m.index + 1} · ` : "") + `${m.width}×${m.height}` : "";
  const cam = camMode(camera(), isTall(cameraView));
  return { pantalla: screen, camara: cam ? `CÁM ${cam}` : "", ambas: [m && `${m.width}×${m.height}`, cam && `CÁM ${cam}`].filter(Boolean).join(" + ") }[source()];
}

// Mensaje temporal en la línea de info: "error" u "ok".
function flash(msg, kind = "error", ms = 5000) {
  $("meta").textContent = msg;
  $("meta").className = `meta ${kind}`;
  clearTimeout(flashTimer);
  flashTimer = setTimeout(() => { $("meta").className = "meta"; render(); }, ms);
}
const showError = (e) => flash(String(e));

async function run(fn) {
  if (busy) return;
  busy = true;
  render();
  try { await fn(); }
  catch (e) { showError(e); }
  finally { busy = false; await poll(); }
}

// Maximizada, la ventana manda y la vista previa ocupa el espacio (style.css, body.max).
let maximized = false;
const WIDTH = 400;

async function fitWindow() {
  if (maximized) return;
  const height = Math.ceil($("app").getBoundingClientRect().height);
  await win.setSize(new LogicalSize(WIDTH, height));
}

// ---------- vista previa ----------

// La vista previa llega como stream MJPEG desde un servidor local de la app
// (src-tauri/src/stream.rs): la <img> muestra cada cuadro en cuanto llega, sin
// una llamada por cuadro (por IPC iba a 10-15 fps y con retraso).
let streamBase;

// Conecta (o cambia) el stream de una <img>; "" lo corta.
function setStream(img, url) {
  if (img.dataset.url === url) return;
  img.dataset.url = url;
  if (url) img.src = `${url}?t=${Date.now()}`;
  else img.removeAttribute("src");
}

// Si el stream se corta (la app se suspendió, se reinició el servidor...), reconecta.
["preview", "pip"].forEach((id) => $(id).addEventListener("error", () => {
  const img = $(id), url = img.dataset.url;
  img.dataset.url = "";
  setTimeout(() => setStream(img, url), 500);
}));

// La ventana toma la proporción de lo que se muestra (pantalla o cámara).
function fitAspect() {
  const img = $("preview");
  let ratio = `${img.naturalWidth} / ${img.naturalHeight}`;
  if (isTall(img)) {
    // Maximizada no se usa; y mientras cambia de tamaño (`maximized` llega un poco
    // después), ajustar el alto la devolvería a pequeña.
    if (maximized || innerWidth > WIDTH + 20) ratio = $("screen").style.aspectRatio;
    else {
      // A todo el ancho, la ventana no cabría en la pantalla: usa el alto que queda.
      const { width, height } = $("screen").getBoundingClientRect();
      const free = screen.availHeight - ($("app").getBoundingClientRect().height - height) - 8;
      ratio = `${Math.round(width)} / ${Math.round(Math.max(200, Math.min(free, (width * 16) / 9)))}`;
    }
  }
  $("screen").classList.toggle("tall", isTall(img));
  $("screen").classList.toggle("tall-pip", isTall($("pip")));
  if (img.naturalWidth && $("screen").style.aspectRatio !== ratio) {
    $("screen").style.aspectRatio = ratio;
    fitWindow();
  }
}

// Con "ambas", la cámara va en miniatura sobre la pantalla; un clic en la
// miniatura las intercambia (solo en la vista, no en lo que se graba).
let swapped = false;
$("pip").onclick = () => { swapped = !swapped; refreshPreview(); };

function refreshPreview() {
  if (!streamBase) return;
  const src = source();
  const cameraBig = src === "camara" || (src === "ambas" && swapped);
  setStream($("preview"), `${streamBase}/${cameraBig ? "camera" : "screen"}`);
  setStream($("pip"), src === "ambas" ? `${streamBase}/${cameraBig ? "screen" : "camera"}` : "");
  $("pip").classList.toggle("hidden", src !== "ambas");
  cameraView = usesCamera() ? $(cameraBig ? "preview" : "pip") : null;
  fitAspect();
}

// ---------- filtros ----------

// El filtro se ve en vivo, pero no se quema: el video se guarda original, con el
// elegido anotado, y el editor lo aplica (core/src/looks.rs).
const renderer = new LookRenderer();
let cameraView = null; // la <img> donde está la cámara
let looks = [];
let gallery;
let drawnAt = 0;

const look = () => (cfg.look ? { id: cfg.look, strength: cfg.look_strength } : null);

function drawLook(now) {
  if (now - drawnAt <= 30) return; // la vista previa llega a 30 fps
  drawnAt = now;
  const view = $("look"), wanted = look(), { naturalWidth: w = 0, naturalHeight: h = 0 } = cameraView ?? {};
  // Solo los píxeles que se ven: al grabar, la GPU es para la grabación. En la
  // miniatura, no menos de la mitad del original, o se vería dentada.
  const { clientWidth, clientHeight } = cameraView ?? {};
  const shown = wanted && w ? Math.max(Math.min(clientWidth, (clientHeight * w) / h) * devicePixelRatio, cameraView === $("pip") ? w / 2 : 0) : 0;
  const k = Math.min(1, shown / (w || 1));
  const filtered = shown && renderer.draw(cameraView, Math.round(w * k), Math.round(h * k), wanted);
  view.classList.toggle("hidden", !filtered);
  if (!filtered) return;
  view.classList.toggle("pip", cameraView === $("pip"));
  if (view.width !== filtered.width || view.height !== filtered.height) Object.assign(view, { width: filtered.width, height: filtered.height });
  view.getContext("2d").drawImage(filtered, 0, 0);
}

async function toggleLooks(open = $("looks").classList.contains("hidden")) {
  if (open) {
    looks = await invoke("list_looks");
    // Mismo alto que los ajustes: la ventana no cambia de tamaño.
    $("looks").style.height = `${$("settings").offsetHeight}px`;
    gallery = new Gallery($("looks"), renderer, looks, {
      source: () => cameraView,
      current: look,
      onPick: (picked) => saveConfig(picked ? { look: picked.id, look_strength: picked.strength } : { look: "" }),
    });
  } else gallery = null;
  $("looks").classList.toggle("hidden", !open);
  $("settings").classList.toggle("hidden", open);
  $("lookOpen").setAttribute("aria-expanded", open);
  document.body.classList.toggle("choosing", open);
}
$("lookOpen").onclick = () => toggleLooks().catch(showError);
setInterval(() => gallery?.refresh(), 700);

// ---------- ajustes ----------

// Valor activo de cada selector; el de monitor es "auto" si sigue al puntero.
const segValue = (key) => (key === "monitor" && cfg.follow_mouse ? "auto" : String(cfg[key]));

function paintSegments() {
  document.querySelectorAll(".seg").forEach((seg) => {
    seg.querySelectorAll("button").forEach((b) => b.classList.toggle("on", b.dataset.v === segValue(seg.dataset.key)));
  });
}

async function saveConfig(patch) {
  cfg = await invoke("set_config", { config: { ...cfg, ...patch } });
  paintSegments();
  render();
}

function segPatch(key, v) {
  if (key === "quality" || key === "source") return { [key]: v };
  if (key === "monitor") return v === "auto" ? { follow_mouse: true } : { follow_mouse: false, monitor: Number(v) };
  return { [key]: Number(v) };
}

document.querySelectorAll(".seg").forEach((seg) => {
  seg.addEventListener("click", (e) => {
    const v = e.target.closest("button")?.dataset.v;
    if (v !== undefined) saveConfig(segPatch(seg.dataset.key, v));
  });
});

function fillSelect(el, devices, value) {
  el.innerHTML = "";
  [["", "Ninguno"], ...devices.map((d) => [d, d])].forEach(([v, label]) => el.add(new Option(label, v)));
  el.value = devices.includes(value) ? value : "";
}

async function loadAudio() {
  const devices = await invoke("devices").catch(() => []);
  const sys = cfg.audio.find((a) => SYSTEM_HINT.test(a));
  const mic = cfg.audio.find((a) => a !== sys);
  fillSelect($("sys"), devices, sys);
  fillSelect($("mic"), devices, mic);
}

["sys", "mic"].forEach((id) => $(id).addEventListener("change", () => {
  saveConfig({ audio: [...new Set([$("sys").value, $("mic").value].filter(Boolean))] });
}));

// Cámaras con su modo máximo. Se vuelve a sondear cada poco por si conectas una.
async function loadCameras() {
  if (document.activeElement === $("cam") || isActive(state.status)) return;
  cameras = await invoke("cameras").catch(() => []);
  const el = $("cam");
  el.innerHTML = "";
  if (!cameras.length) el.add(new Option("Sin cámaras", ""));
  cameras.forEach((c) => el.add(new Option(c.best ? `${c.name} · ${camMode(c)}` : c.name, c.name)));
  el.value = camera()?.name ?? "";
  render();
}

$("cam").addEventListener("change", () => saveConfig({ camera: $("cam").value }));

// Se vuelve a llamar cada pocos segundos por si conectas o desconectas una pantalla.
async function loadMonitors() {
  const list = await invoke("monitors").catch(() => []);
  const changed = list.length !== monitors.length;
  monitors = list;
  if (!changed) return;
  $("monitors").innerHTML = `<button data-v="auto">Auto</button>`
    + monitors.map((m) => `<button data-v="${m.index}">${m.index + 1}</button>`).join("");
  $("monitorCell").classList.toggle("hidden", monitors.length < 2);
  paintSegments();
}

// ---------- última grabación ----------

async function loadLast() {
  const [r] = await invoke("recordings", { limit: 1 });
  const btn = $("last");
  btn.disabled = !r;
  btn.dataset.file = r?.file ?? "";
  btn.querySelector(".name").textContent = r ? basename(r.file) : "Aún no hay grabaciones";
  btn.querySelector(".size").textContent = r ? `${r.size_mb} MB` : "";
}

$("last").onclick = () => invoke("open_file", { path: $("last").dataset.file }).catch(showError);
$("last").oncontextmenu = (e) => {
  e.preventDefault();
  if ($("last").dataset.file) invoke("reveal", { path: $("last").dataset.file }).catch(showError);
};

// El editor se abre con la última grabación, o con el último proyecto si no hay.
$("edit").onclick = () => invoke("open_editor", { path: $("last").dataset.file || null }).catch(showError);

// ---------- estado ----------

function render() {
  const s = state.status;
  const active = isActive(s);
  document.body.classList.toggle("rec", s === "recording");
  document.body.classList.toggle("busy", busy || s === "starting" || s === "finishing");
  $("settings").classList.toggle("locked", active || busy);

  const chip = { starting: "Iniciando", recording: "Rec", finishing: "Guardando" }[s] ?? (busy ? "Iniciando" : "Listo");
  $("chip").querySelector("b").textContent = chip;
  $("recText").textContent = active ? "Detener" : "Grabar";
  $("rec").disabled = busy || s === "starting" || s === "finishing";
  $("shot").disabled = busy;
  $("edit").disabled = active || busy;
  $("lookOpen").classList.toggle("hidden", !usesCamera());
  $("lookOpen").textContent = gallery ? "Listo" : cfg.look ? lookName(looks, cfg.look) : "Filtros";
  $("lookOpen").classList.toggle("on", Boolean(cfg.look));
  if (gallery && (active || !usesCamera())) toggleLooks(false);
  $("res").textContent = resolution();
  if ($("camCell").classList.contains("hidden") === usesCamera()) {
    $("camCell").classList.toggle("hidden", !usesCamera());
    fitWindow();
  }

  if ($("meta").className === "meta") {
    const audio = (state.audio ?? cfg.audio ?? []).length;
    const cam = camera()?.best;
    const camCopy = cam?.format === "mjpeg" && (cfg.quality !== "alta" || source() === "ambas");
    const fps = { pantalla: `${state.fps ?? cfg.fps} FPS`, camara: `${Math.round(cam?.fps ?? 30)} FPS`, ambas: `${state.fps ?? cfg.fps}+${Math.round(cam?.fps ?? 30)} FPS` }[source()];
    $("meta").textContent = [
      fps,
      source() === "camara" && camCopy ? "MJPEG ORIGINAL" : (state.encoder ?? cfg.encoder ?? "H264").toUpperCase(),
      source() === "ambas" && camCopy ? "CÁM ORIGINAL" : cfg.quality === "alta" ? "LIGERA" : "CALIDAD MÁX",
      audio ? `AUDIO ×${audio}` : "SIN AUDIO",
    ].join(" · ");
  }
  if (!active) $("timer").textContent = clock(0);
}

function tick(now = 0) {
  drawLook(now);
  if (state.status === "recording" && state.started_at) {
    $("timer").textContent = clock(Math.max(0, Date.now() / 1000 - state.started_at));
  }
  requestAnimationFrame(tick);
}

async function poll() {
  try { state = await invoke("status"); } catch { return; }
  if (state.last_error && !isActive(state.status) && !busy) showError(state.last_error);
  if (state.last_file !== lastFile) {
    lastFile = state.last_file;
    loadLast();
  }
  render();
}

// ---------- acciones ----------

$("rec").onclick = () => run(() => invoke(isActive(state.status) ? "stop" : "start"));
$("shot").onclick = () => run(async () => flash(`✓ ${basename(await invoke("screenshot"))}`, "ok", 3000));
$("folder").onclick = () => invoke("open_folder").catch(showError);
$("mcp").onclick = async () => {
  await navigator.clipboard.writeText(MCP_COMMAND);
  flash(`✓ Copiado: ${MCP_COMMAND}`, "ok", 3500);
};

$("min").onclick = () => win.minimize();
$("close").onclick = () => win.close();

const toggleMax = () => (maximized ? win.unmaximize() : win.maximize()).catch(showError);
$("max").onclick = toggleMax;
$("preview").ondblclick = toggleMax;
addEventListener("keydown", (e) => { if (e.key === "Escape" && maximized) toggleMax(); });
// También cambia sin el botón (Win+↑, Win+↓).
async function syncMax() {
  const now = await win.isMaximized();
  if (now === maximized) return;
  maximized = now;
  document.body.classList.toggle("max", now);
  $("max").classList.toggle("on", now);
  $("max").title = now ? "Restaurar (Esc)" : "Maximizar";
  fitWindow();
}
win.onResized(syncMax);
let pinned = false;
$("pin").onclick = async () => {
  pinned = !pinned;
  await win.setAlwaysOnTop(pinned);
  $("pin").classList.toggle("on", pinned);
};

// ---------- inicio ----------

(async () => {
  ["preview", "pip"].forEach((id) => ($(id).crossOrigin = "anonymous")); // para leerla desde la GPU
  cfg = await invoke("get_config");
  looks = await invoke("list_looks").catch(() => []);
  paintSegments();
  await Promise.all([loadAudio(), loadMonitors(), loadCameras(), poll()]);
  streamBase = await invoke("preview_url").catch(() => undefined);
  // Esperar el primer cuadro (máx. ~2 s) para mostrar la ventana ya con su tamaño final.
  for (let i = 0; i < 10 && !$("preview").naturalWidth; i++) {
    refreshPreview();
    if (!$("preview").naturalWidth) await sleep(200);
  }
  await fitWindow();
  await win.center();
  await win.show();
  setInterval(poll, 500);
  // Solo sigue cambios de fuente y de proporción: los cuadros llegan por el stream.
  setInterval(refreshPreview, 250);
  setInterval(loadMonitors, 3000);
  setInterval(loadCameras, 10000);
  tick();
})();
