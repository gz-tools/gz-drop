import { $, el } from "./dom";

const calma = matchMedia("(prefers-reduced-motion: reduce)");
let volando = false;
type Punto = { x: number; y: number };

export const enVuelo = () => volando;

/** Hace destellar el sitio donde la golondrina suelta el sobre. */
export function destellar(sitio: Element | null) {
  if (!sitio) return;
  sitio.classList.remove("destello");
  void (sitio as HTMLElement).offsetWidth;
  sitio.classList.add("destello");
  sitio.addEventListener("animationend", () => sitio.classList.remove("destello"), { once: true });
}

/**
 * El vuelo de la urraca de GZ Downloader, en tres puntos con arco, para la golondrina:
 * - "entregar": sale con el sobre, lo suelta en el aparato (que destella) y vuelve.
 * - "recoger": va sin nada, coge el sobre del aparato y vuelve con él en el pico.
 * Si ya está volando, la ventana no se ve o se pide menos movimiento, no vuela y ya está.
 */
export async function volar(modo: "entregar" | "recoger", destino: Element | null) {
  if (!destino || volando || calma.matches || document.hidden) return;
  volando = true;
  const percha = $("ave");
  const capa = el("div", "vuelo");
  const ave = percha.cloneNode(true) as SVGElement;
  ave.removeAttribute("id");
  ave.querySelectorAll("[id]").forEach((n) => n.removeAttribute("id"));
  ave.classList.toggle("lleva", modo === "entregar");
  capa.append(ave);
  document.body.append(capa);
  percha.style.visibility = "hidden";

  // El punto de la capa son las patas del pájaro; nunca sale de la ventana.
  const dentro = (r: DOMRect): Punto => ({
    x: Math.min(Math.max(r.left + r.width / 2, 64), innerWidth - 64),
    y: Math.min(Math.max(r.top + r.height / 2, 100), innerHeight - 24),
  });
  const tramo = (a: Punto, b: Punto, ms: number) => {
    ave.classList.toggle("left", b.x < a.x - 20);
    const t = (x: number, y: number) => `translate(${x}px, ${y}px)`;
    return capa.animate(
      [
        { transform: t(a.x, a.y), easing: "cubic-bezier(0.3, 0, 0.6, 1)" },
        { transform: t((a.x + b.x) / 2, Math.min(a.y, b.y) - 50), easing: "cubic-bezier(0.3, 0, 0.3, 1)" },
        { transform: t(b.x, b.y) },
      ],
      { duration: ms, fill: "forwards" },
    ).finished;
  };
  const casa = percha.getBoundingClientRect();
  const inicio = { x: casa.left + casa.width * 0.55, y: casa.bottom - 4 };
  try {
    const alli = dentro(destino.getBoundingClientRect());
    await tramo(inicio, alli, 620);
    if (modo === "entregar") {
      ave.classList.remove("lleva");
      destellar(destino);
    } else ave.classList.add("lleva");
    await tramo(alli, inicio, 520);
  } finally {
    percha.style.visibility = "";
    capa.remove();
    volando = false;
  }
}

/** Se duerme tras un minuto sin que nadie toque nada; cualquier gesto la despierta. */
export function siestas(ocupada: () => boolean) {
  let reloj = 0;
  const despierta = () => {
    document.body.classList.remove("asleep");
    clearTimeout(reloj);
    reloj = window.setTimeout(() => (ocupada() ? despierta() : document.body.classList.add("asleep")), 60_000);
  };
  for (const e of ["pointermove", "pointerdown", "keydown", "wheel", "focus"]) addEventListener(e, despierta, { passive: true });
  despierta();
  return despierta;
}
