export const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

export function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls = "", text = "") {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text) e.textContent = text;
  return e;
}

const num = new Intl.NumberFormat("es", { maximumFractionDigits: 1 });

export function tamano(b: number) {
  if (b >= 1e9) return `${num.format(b / 1e9)} GB`;
  if (b >= 1e6) return `${num.format(b / 1e6)} MB`;
  if (b >= 1e3) return `${num.format(b / 1e3)} kB`;
  return `${b} B`;
}

export function archivos(n: number) {
  return n === 1 ? "1 archivo" : `${n.toLocaleString("es")} archivos`;
}

export function tiempo(s: number) {
  if (!isFinite(s) || s < 0) return "";
  s = Math.ceil(s);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  return m < 60 ? `${m} min ${s % 60} s` : `${Math.floor(m / 60)} h ${m % 60} min`;
}

const svg = (d: string) =>
  `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${d}</svg>`;

/** Iconos de dispositivo y de archivo, dibujados a mano. */
export const iconos = {
  escritorio: svg('<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M9 20h6M12 16v4"/>'),
  portatil: svg('<rect x="5" y="5" width="14" height="10" rx="1.5"/><path d="M2.5 19h19l-2-4h-15z"/>'),
  movil: svg('<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/>'),
  tablet: svg('<rect x="4" y="2.5" width="16" height="19" rx="2.5"/><path d="M11 18.5h2"/>'),
  archivo: svg('<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>'),
  carpeta: svg('<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>'),
};
