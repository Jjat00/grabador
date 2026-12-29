// Estado del editor: proyecto, selección, archivos y deshacer.

import { find } from "./model.js";

const HISTORY = 200;

export class Store {
  project = null;
  selection = new Set();
  media = new Map(); // ruta → datos del archivo (core/src/editor/media.rs)
  #undo = [];
  #redo = [];
  #base = null; // proyecto al empezar un gesto (arrastre, deslizador)
  #listeners = [];

  /** `fn(cambió el proyecto)` se llama tras cada cambio. */
  onChange(fn) {
    this.#listeners.push(fn);
  }

  notify(edited = false) {
    for (const id of this.selection) if (!find(this.project, id)) this.selection.delete(id);
    for (const fn of this.#listeners) fn(edited);
  }

  load(project) {
    this.project = project;
    this.selection.clear();
    this.#undo = [];
    this.#redo = [];
    this.#base = null;
    this.notify();
  }

  /** Aplica un cambio que se deshace de una vez. */
  edit(fn) {
    this.commit();
    this.#base = structuredClone(this.project);
    const result = fn(this.project);
    this.commit();
    return result;
  }

  /** Cambio en vivo de un gesto: `fn` parte siempre del proyecto como estaba al empezar. */
  live(fn) {
    this.#base ??= structuredClone(this.project);
    this.project = structuredClone(this.#base);
    fn(this.project);
    this.notify(true);
  }

  /** Termina el gesto. */
  commit() {
    if (!this.#base) return;
    const before = this.#base;
    this.#base = null;
    if (JSON.stringify(before) !== JSON.stringify(this.project)) {
      this.#undo.push(before);
      if (this.#undo.length > HISTORY) this.#undo.shift();
      this.#redo = [];
    }
    this.notify(true);
  }

  #travel(from, to) {
    this.commit();
    if (!from.length) return;
    to.push(this.project);
    this.project = from.pop();
    this.notify(true);
  }
  undo() { this.#travel(this.#undo, this.#redo); }
  redo() { this.#travel(this.#redo, this.#undo); }
  get canUndo() { return this.#undo.length > 0; }
  get canRedo() { return this.#redo.length > 0; }

  select(ids, add = false) {
    if (!add) this.selection.clear();
    for (const id of ids) {
      if (add && this.selection.has(id)) this.selection.delete(id);
      else this.selection.add(id);
    }
    this.notify();
  }

  get selected() {
    return this.project.clips.filter((c) => this.selection.has(c.id));
  }
}
