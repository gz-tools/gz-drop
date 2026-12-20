import { ingles, t } from "./i18n";

export const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

export function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls = "", text = "") {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text) e.textContent = text;
  return e;
}

const loc = () => (ingles ? "en" : "es");

export function tamano(b: number) {
  const f = (n: number) => n.toLocaleString(loc(), { maximumFractionDigits: 1 });
  if (b >= 1e9) return `${f(b / 1e9)} GB`;
  if (b >= 1e6) return `${f(b / 1e6)} MB`;
  if (b >= 1e3) return `${f(b / 1e3)} kB`;
  return `${b} B`;
}

export function archivos(n: number) {
  return n === 1 ? t("un_archivo") : t("n_archivos", { n: n.toLocaleString(loc()) });
}

export function numero(n: number) {
  return n.toLocaleString(loc());
}

export function tiempo(s: number) {
  if (!isFinite(s) || s < 0) return "";
  s = Math.ceil(s);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  return m < 60 ? `${m} min ${s % 60} s` : `${Math.floor(m / 60)} h ${m % 60} min`;
}

export function fecha(seg: number) {
  return new Date(seg * 1000).toLocaleString(loc(), { dateStyle: "medium", timeStyle: "short" });
}

const svg = (d: string) =>
  `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${d}</svg>`;

/** Iconos dibujados a mano, todos con el mismo trazo. */
export const iconos = {
  escritorio: svg('<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M9 20h6M12 16v4"/>'),
  portatil: svg('<rect x="5" y="5" width="14" height="10" rx="1.5"/><path d="M2.5 19h19l-2-4h-15z"/>'),
  movil: svg('<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/>'),
  tablet: svg('<rect x="4" y="2.5" width="16" height="19" rx="2.5"/><path d="M11 18.5h2"/>'),
  archivo: svg('<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>'),
  carpeta: svg('<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>'),
  texto: svg('<path d="M5 6h14M5 11h14M5 16h9"/>'),
  estrella: svg('<path d="m12 3.5 2.6 5.3 5.9.9-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.9z"/>'),
};
