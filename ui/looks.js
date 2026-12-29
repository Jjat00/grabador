// Filtros de color (LUT) en vivo con la GPU, y la galería para elegirlos.
// Los usan la ventana de grabar y el editor. La lista y las tablas: core/src/looks.rs.

const { invoke } = window.__TAURI__.core;

const VERTEX = `#version 300 es
out vec2 uv;
void main() {
  uv = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 2.0;
  gl_Position = vec4(uv * 2.0 - 1.0, 0, 1);
}`;
const FRAGMENT = `#version 300 es
precision highp float;
precision highp sampler3D;
uniform sampler2D picture;
uniform sampler3D lut;
uniform float strength;
in vec2 uv;
out vec4 color;
void main() {
  vec4 c = texture(picture, uv);
  float n = float(textureSize(lut, 0).x);
  vec3 graded = texture(lut, (c.rgb * (n - 1.0) + 0.5) / n).rgb;
  color = vec4(mix(c.rgb, graded, strength) * c.a, c.a);
}`;

export class LookRenderer {
  /** `onLoad` avisa cuando un filtro termina de cargar; `onError`, si no se puede. */
  constructor(onLoad = () => {}, onError = () => {}) {
    Object.assign(this, { onLoad, onError, canvas: document.createElement("canvas"), luts: new Map() });
    const gl = (this.gl = this.canvas.getContext("webgl2"));
    if (!gl) return;
    const program = gl.createProgram();
    for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    gl.useProgram(program);
    gl.uniform1i(gl.getUniformLocation(program, "picture"), 0);
    gl.uniform1i(gl.getUniformLocation(program, "lut"), 1);
    this.strength = gl.getUniformLocation(program, "strength");
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    this.#smooth(gl.TEXTURE_2D);
  }

  #smooth(target) {
    const { gl } = this;
    for (const key of ["TEXTURE_MIN_FILTER", "TEXTURE_MAG_FILTER"]) gl.texParameteri(target, gl[key], gl.LINEAR);
    for (const key of ["TEXTURE_WRAP_S", "TEXTURE_WRAP_T", "TEXTURE_WRAP_R"]) gl.texParameteri(target, gl[key], gl.CLAMP_TO_EDGE);
  }

  #load(id) {
    this.luts.set(id, null); // en camino
    invoke("look_data", { id }).then((bytes) => {
      const { gl } = this, values = new Float32Array(bytes), size = values[0];
      const texture = gl.createTexture();
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_3D, texture);
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
      gl.texImage3D(gl.TEXTURE_3D, 0, gl.RGB16F, size, size, size, 0, gl.RGB, gl.FLOAT, values.subarray(1));
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
      this.#smooth(gl.TEXTURE_3D);
      gl.activeTexture(gl.TEXTURE0);
      this.luts.set(id, texture);
      this.onLoad();
    }).catch(this.onError);
  }

  /** Imagen con el filtro en un canvas (que se reutiliza), o null si aún no está listo. */
  draw(source, width, height, look) {
    const { gl, canvas } = this;
    if (!gl) return null;
    if (!this.luts.has(look.id)) this.#load(look.id);
    const lut = this.luts.get(look.id);
    if (!lut) return null;
    if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
    gl.viewport(0, 0, width, height);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_3D, lut);
    gl.activeTexture(gl.TEXTURE0);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
    gl.uniform1f(this.strength, look.strength);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    return canvas;
  }
}

export const lookName = (looks, id) => looks.find((l) => l.id === id)?.name ?? id.split("/").pop().replace(/\.cube$/i, "");

const LOG = "Conversión D-Log";
const groupOf = (l) => (l.log ? LOG : l.group);
const THUMB = { width: 160, height: 90 };
const THUMB_TALL = { width: 120, height: 120 }; // con la cámara en vertical, para que quepa la cara

/** Selector de filtros con miniaturas en vivo e intensidad. */
export class Gallery {
  /**
   * `source()` da la imagen o video a mostrar; `current()`, el filtro puesto.
   * `onPick(filtro | null, enVivo)` lo cambia; `onEnd()`, al soltar la intensidad.
   */
  constructor(root, renderer, looks, { source, current, onPick, onEnd = () => {} }) {
    Object.assign(this, { renderer, looks, source, current, small: new OffscreenCanvas(THUMB.width, THUMB.height), tiles: [] });
    root.innerHTML = `<select aria-label="Grupo de filtros"></select><div class="look-grid"></div>
      <label class="look-strength">Intensidad<input type="range" min="0" max="1" step="0.01"><output></output></label>`;
    [this.select, this.grid, this.strength] = root.children;
    const groups = [...new Set(looks.filter((l) => !l.log).map((l) => l.group))];
    if (looks.some((l) => l.log)) groups.push(LOG);
    for (const g of groups) this.select.add(new Option(g === LOG ? `${LOG} (solo si grabaste en D-Log)` : g, g));
    const chosen = looks.find((l) => l.id === current()?.id);
    if (chosen) this.select.value = groupOf(chosen);
    this.select.onchange = () => { this.select.blur(); this.#fill(); };
    this.pick = (id) => { onPick(id ? { id, strength: current()?.strength ?? 1 } : null, false); this.refresh(); };
    const input = this.strength.querySelector("input");
    input.oninput = () => { onPick({ ...current(), strength: Number(input.value) }, true); this.refresh(); };
    input.onchange = () => { onEnd(); input.blur(); };
    this.#fill();
  }

  #fill() {
    this.grid.innerHTML = "";
    this.tiles = [];
    const items = [{ id: null, name: "Sin filtro" }, ...this.looks.filter((l) => groupOf(l) === this.select.value)];
    for (const { id, name } of items) {
      const button = document.createElement("button");
      const canvas = Object.assign(document.createElement("canvas"), { width: this.small.width, height: this.small.height }), label = document.createElement("span");
      label.textContent = button.title = name;
      button.append(canvas, label);
      button.onclick = () => { button.blur(); this.pick(id); };
      this.grid.append(button);
      this.tiles.push({ id, button, ctx: canvas.getContext("2d") });
    }
    this.refresh();
  }

  refresh() {
    const look = this.current(), source = this.source();
    const input = this.strength.querySelector("input");
    this.strength.classList.toggle("off", !look);
    if (document.activeElement !== input) input.value = look?.strength ?? 1;
    this.strength.querySelector("output").textContent = `${Math.round((look?.strength ?? 1) * 100)} %`;
    for (const { id, button } of this.tiles) button.classList.toggle("on", id === (look?.id ?? null));
    const width = source?.videoWidth ?? source?.naturalWidth, height = source?.videoHeight ?? source?.naturalHeight;
    if (!width) return;
    // Una sola reducción para todas: después cada filtro cuesta casi nada.
    const { small } = this, size = height > width ? THUMB_TALL : THUMB;
    if (small.width !== size.width) for (const c of [small, ...this.tiles.map((t) => t.ctx.canvas)]) Object.assign(c, size);
    const k = Math.max(size.width / width, size.height / height);
    small.getContext("2d").drawImage(source, (size.width - width * k) / 2, (size.height - height * k) / 2, width * k, height * k);
    for (const { id, ctx } of this.tiles) {
      const picture = id ? this.renderer.draw(small, size.width, size.height, { id, strength: look?.strength ?? 1 }) : small;
      if (picture) ctx.drawImage(picture, 0, 0);
    }
  }
}
