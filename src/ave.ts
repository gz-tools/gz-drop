import { $ } from "./dom";

/**
 * La golondrina: un solo pájaro en una capa sobre toda la ventana, que nunca se copia ni se
 * esconde. Todo lo que hace (posarse, volar, llevar el sobre, dormir) sale del mismo esqueleto,
 * movido por muelles; por eso cualquier gesto puede cortar al anterior sin dar saltos.
 *
 * Su punto de apoyo son las patas, (288, 426) en las coordenadas del dibujo.
 */

type Punto = { x: number; y: number };
type Sitio = Punto & { e: number };
type Ojo = "" | "feliz" | "cerrado" | "triste";

const PATAS = { x: 288, y: 426 };
/** Del centro del cuerpo a las patas, en unidades del dibujo. */
const CUERPO = 172;
const calma = matchMedia("(prefers-reduced-motion: reduce)");
const limita = (n: number, a: number, b: number) => Math.min(b, Math.max(a, n));
const azar = (a: number, b: number) => a + Math.random() * (b - a);
const quieta = () => calma.matches || document.hidden;

// ---------- Muelles ----------

class Muelle {
  v = 0;
  constructor(public x: number, private k: number, private c: number, public obj = x) {}
  paso(dt: number) {
    this.v += ((this.obj - this.x) * this.k - this.v * this.c) * dt;
    this.x += this.v * dt;
  }
  fija(x = this.obj) { this.x = this.obj = x; this.v = 0; }
  get quieto() { return Math.abs(this.obj - this.x) < 0.004 * (1 + Math.abs(this.obj)) && Math.abs(this.v) < 0.02 * (1 + Math.abs(this.obj)); }
}

/** Las articulaciones. Los ángulos van en grados. */
const m = {
  cab: new Muelle(0, 190, 17), cabx: new Muelle(0, 190, 20), caby: new Muelle(0, 190, 20),
  pico: new Muelle(0, 700, 38), cola: new Muelle(0, 130, 11), ala: new Muelle(0, 260, 24),
  aplasta: new Muelle(0, 420, 17), giro: new Muelle(0, 90, 15), vuelo: new Muelle(0, 150, 23),
  lado: new Muelle(1, 260, 25), carta: new Muelle(0, 380, 19), balanceo: new Muelle(0, 70, 6),
  fuerza: new Muelle(0, 60, 14),
};
const juntas = Object.values(m);

interface Pose { cab: number; cabx: number; caby: number; pico: number; cola: number; ala: number; aplasta: number; giro: number; lado: number; ojo: Ojo }
const NEUTRA: Pose = { cab: 0, cabx: 0, caby: 0, pico: 0, cola: 0, ala: 0, aplasta: 0, giro: 0, lado: 1, ojo: "" };

// ---------- Estado ----------

/** Lo que le cuenta la app; ella decide cómo se nota. */
const estado = { lleva: false, buscando: false, dormida: false, sitio: null as HTMLElement | null };

let x = 0, y = 0, escala = 0.3, vx = 0, vy = 0;
let colocada = false;
let aleteo = 0;
/** Velocidad del aleteo, en vueltas por segundo. */
let ritmo = 5;
let brinco = 0, brincoV = 0, brincos = 0;
/** La carta mientras hay un viaje; fuera de él manda `estado.lleva`. */
let cartaViaje: boolean | null = null;
let gesto: { pasos: [number, Partial<Pose>][]; t: number } | null = null;
let humorOjo: Ojo = "";
let humorHasta = 0;
let mira: Punto | null = null;
let girando = 0;

interface Tramo { lado: number; de: Sitio; a: () => Sitio; ms: number; arco: number; t: number; posa: boolean; impulso: Punto; acaba: () => void }
let tramo: Tramo | null = null;
let rizo: { t: number; ms: number; r: number; cx: number; cy: number; acaba: () => void } | null = null;
/** Persiguiendo lo que se arrastra sobre la ventana. */
let caza: Punto | null = null;
/** El viaje de un envío: `p` va de 0 (aquí) a 1 (el otro aparato). */
let ruta: { sentido: "sale" | "entra"; p: number; obj: number; crucero: boolean; saliendo?: boolean } | null = null;

export const enVuelo = () => tramo !== null || rizo !== null || ruta !== null || caza !== null;

// ---------- Los sitios ----------

const DIALOGO_ANCHO = 190;

/** Dónde se posa: el hueco de la percha o, si hay un diálogo suyo abierto, encima de él. */
function posadero(): Sitio {
  const d = estado.sitio;
  if (d) {
    const r = d.getBoundingClientRect();
    const e = Math.min(DIALOGO_ANCHO / 462, (r.top - 6) / 350);
    if (e > 0.14) return { x: r.left + 40 + 250 * e, y: r.top + 3, e };
  }
  const r = $("percha").getBoundingClientRect();
  const e = r.width / 462;
  return { x: r.left + (PATAS.x - 30) * e, y: r.bottom + 1, e };
}

function parada() {
  return $("parada").getBoundingClientRect();
}

/** La ruta del viaje por el cielo de la cabecera: devuelve el centro del cuerpo. */
function curva(p: number): Punto {
  const casa = $("percha").getBoundingClientRect(), alli = parada();
  const ancho = casa.width * 0.5;
  const x0 = casa.left + casa.width * 0.55, y0 = casa.bottom - casa.height * 0.55;
  const x1 = alli.left - ancho * 0.75, y1 = alli.top + alli.height * 0.5;
  const alto = Math.min(38, casa.height * 0.3);
  return { x: x0 + (x1 - x0) * p, y: y0 + (y1 - y0) * p - Math.sin(p * Math.PI) * alto * 0.4 + Math.sin(p * Math.PI * 4) * alto * 0.5 };
}

function enRuta(p: number): Sitio {
  const e = $("percha").getBoundingClientRect().width / 462;
  const c = curva(p);
  return { x: c.x, y: c.y + CUERPO * e, e };
}

let trazada = "";
function pintarRuta() {
  const svg = $("ruta") as unknown as SVGSVGElement;
  const caja = svg.getBoundingClientRect();
  if (!caja.width) return;
  let d = "";
  for (let i = 0; i <= 48; i++) {
    const c = curva(i / 48);
    d += `${i ? "L" : "M"}${(c.x - caja.left).toFixed(1)} ${(c.y - caja.top).toFixed(1)}`;
  }
  const [toda, hecha] = svg.querySelectorAll("path");
  if (d !== trazada) {
    trazada = d;
    toda.setAttribute("d", d);
    hecha.setAttribute("d", d);
  }
  const p = ruta ? limita(ruta.p, 0, 1) : 0;
  const largo = !ruta ? 0 : ruta.sentido === "sale" ? p : 1 - p;
  hecha.style.strokeDasharray = `${largo} 2`;
  hecha.style.strokeDashoffset = ruta?.sentido === "entra" ? `${-p}` : "0";
  hecha.style.opacity = largo > 0.005 ? "1" : "0";
}

// ---------- Moverse ----------

/** Vuela hasta un sitio, que puede moverse mientras tanto. Lo que hubiera a medias se da por hecho. */
function volarA(a: () => Sitio, posa: boolean, arco = 70, prisa = 1, lado = 0): Promise<void> {
  soltarTramo();
  if (quieta() || !colocada) {
    const s = a();
    ({ x, y } = s);
    escala = s.e;
    despertar();
    return Promise.resolve();
  }
  gesto = null;
  const s = a();
  const lejos = Math.hypot(s.x - x, s.y - y);
  const ms = limita(330 + lejos * 0.75, 420, 1050) / prisa;
  const enSuelo = m.vuelo.x < 0.3;
  if (enSuelo) plumas(2);
  return new Promise((acaba) => {
    tramo = { lado, de: { x, y, e: escala }, a, ms, arco, t: enSuelo ? -110 : 0, posa, impulso: { x: vx, y: vy }, acaba };
    // Si la ventana deja de pintarse a medio vuelo, el envío no se queda esperando al pájaro.
    const este = tramo;
    setTimeout(() => { if (tramo === este) { colocar(a()); soltarTramo(); } }, ms + 1600);
    despertar();
  });
}

function colocar(s: Sitio) {
  ({ x, y } = s);
  escala = s.e;
}
function soltarTramo() {
  const fin = [tramo?.acaba, rizo?.acaba];
  tramo = null;
  rizo = null;
  fin.forEach((f) => f?.());
}

function hacerRizo(): Promise<void> {
  if (quieta()) return Promise.resolve();
  return new Promise((acaba) => {
    const r = 150 * escala;
    rizo = { t: 0, ms: 620, r, cx: x, cy: y - r, acaba };
    const este = rizo;
    setTimeout(() => { if (rizo === este) soltarTramo(); }, 2200);
    despertar();
  });
}

/** Al tocar la barra, la barra lo nota. */
function aterriza() {
  m.aplasta.v += 7;
  m.cola.v += 260;
  const suelo = estado.sitio ?? $("zona");
  if (!quieta()) suelo.animate([{ translate: "0 0" }, { translate: "0 6px" }, { translate: "0 -1px" }, { translate: "0 0" }], { duration: 340, easing: "ease-out" });
}

/** Persigue el progreso del envío sin dar tirones. */
function sigueRuta(dt: number) {
  if (ruta) ruta.p += limita((ruta.obj - ruta.p) * 3.2, -0.75, 0.75) * dt;
}

function avanza(dt: number) {
  const ax = x, ay = y;
  let objVuelo = 0, objGiro = 0, fuerza = 0, objLado = 0;
  ritmo = 5;
  // Al despegar ya va tras el progreso: no espera parada en la salida.
  if (tramo && ruta?.sentido === "sale" && ruta.saliendo) sigueRuta(dt);
  if (rizo) {
    rizo.t += dt * 1000;
    const u = limita(rizo.t / rizo.ms, 0, 1);
    const ang = u * Math.PI * 2;
    const s = m.lado.obj < 0 ? -1 : 1;
    x = rizo.cx + Math.sin(ang) * rizo.r * s;
    y = rizo.cy + Math.cos(ang) * rizo.r;
    girando = -360 * u;
    objVuelo = 1;
    fuerza = 0.35;
    if (u >= 1) {
      girando = 0;
      const f = rizo.acaba;
      rizo = null;
      f();
    }
  } else if (tramo) {
    const v = tramo;
    v.t += dt * 1000;
    if (v.t < 0) {
      // Se agacha para coger impulso.
      m.aplasta.obj = 0.3;
      objLado = v.lado || Math.sign(v.a().x - v.de.x);
    } else {
      const b = v.a();
      const t = limita(v.t / v.ms, 0, 1);
      const u = v.impulso.x || v.impulso.y ? 1 - (1 - t) ** 2 : 0.5 - 0.5 * Math.cos(Math.PI * t);
      const dx = b.x - v.de.x;
      const k = v.ms / 6000;
      const p1 = { x: v.de.x + dx * 0.15 + v.impulso.x * k, y: v.de.y - v.arco + v.impulso.y * k };
      const p2 = { x: b.x - dx * 0.2, y: b.y - v.arco * (v.posa ? 1.1 : 0.4) };
      const w = 1 - u;
      x = w ** 3 * v.de.x + 3 * w * w * u * p1.x + 3 * w * u * u * p2.x + u ** 3 * b.x;
      y = w ** 3 * v.de.y + 3 * w * w * u * p1.y + 3 * w * u * u * p2.y + u ** 3 * b.y;
      escala = v.de.e + (b.e - v.de.e) * u;
      // Que no se salga por arriba de la ventana.
      y = Math.max(y, Math.min(b.y, 385 * escala));
      const frena = v.posa && t > 0.72;
      objVuelo = v.posa && t > 0.86 ? 0.25 : 1;
      fuerza = 1;
      ritmo = frena ? 9 : 6.5;
      objGiro = frena ? -24 : NaN;
      if (v.lado) objLado = v.lado;
      else if (Math.abs(dx) > 24) objLado = Math.sign(dx);
      if (t >= 1) {
        const posa = v.posa;
        tramo = null;
        if (posa) aterriza();
        v.acaba();
      }
    }
  } else if (caza) {
    // Persigue lo que se arrastra, con el pico abierto.
    const e = limita(innerWidth / 3200, 0.26, 0.36);
    const lado = caza.x > innerWidth * 0.3 ? 1 : -1;
    const ox = caza.x - 135 * e * lado, oy = caza.y + 250 * e;
    const k = 1 - Math.exp(-dt * 7);
    x += (ox - x) * k;
    y += (oy - y) * k;
    escala += (e - escala) * k;
    objVuelo = 0.75;
    fuerza = 1;
    ritmo = 7;
    objLado = lado;
    objGiro = limita((vx * lado) / 40, -14, 18);
  } else if (ruta?.crucero && !calma.matches) {
    const r = ruta;
    sigueRuta(dt);
    const s = enRuta(r.p);
    const k = 1 - Math.exp(-dt * 14);
    x += (s.x - x) * k;
    y += (s.y + Math.sin(performance.now() / 430) * 6 - y) * k;
    escala += (s.e - escala) * k;
    objVuelo = 1;
    // Unas batidas y planea, como las golondrinas.
    const ciclo = (performance.now() / 1000) % 2.1;
    fuerza = ciclo < 1.35 ? 0.9 : 0;
    ritmo = 4.2;
    objLado = r.sentido === "sale" ? 1 : -1;
    objGiro = Math.sin(performance.now() / 430 + 1.2) * 5;
  } else if (ruta?.sentido === "sale" && !calma.matches) {
    // Ha llegado: aletea en el sitio mientras cae el sobre.
    objVuelo = 0.85;
    fuerza = 1;
    ritmo = 7;
    objGiro = -8;
  } else {
    const s = posadero();
    const salto = Math.hypot(s.x - x, s.y - y);
    if (!colocada || quieta()) {
      colocar(s);
      colocada = true;
    } else if (salto > 26 || Math.abs(s.e - escala) > 0.06) {
      volarA(posadero, true, limita(salto * 0.4, 30, 90));
    } else colocar(s);
  }
  if (dt > 0) {
    vx = vx * 0.6 + ((x - ax) / dt) * 0.4;
    vy = vy * 0.6 + ((y - ay) / dt) * 0.4;
  }
  if (Number.isNaN(objGiro)) objGiro = limita((Math.atan2(vy, Math.abs(vx) + 60) * 180) / Math.PI, -52, 42);

  // El brinco es balístico: sube, cae y rebota.
  if (brincos > 0 || brinco > 0) {
    brincoV -= 1750 * dt;
    brinco += brincoV * dt;
    if (brinco <= 0) {
      brinco = 0;
      aterriza();
      if (--brincos > 0) brincoV = 430;
      else brincoV = 0;
    }
  }

  // La pose: base, más el gesto en curso.
  const enAire = objVuelo > 0.5;
  const p = base(enAire);
  if (gesto) {
    gesto.t += dt * 1000;
    let t = gesto.t;
    let paso: Partial<Pose> | null = null;
    for (const [ms, q] of gesto.pasos) {
      if (t < ms) { paso = q; break; }
      t -= ms;
    }
    if (paso) Object.assign(p, paso);
    else { gesto = null; programarGesto(); }
  }
  const agachada = tramo !== null && tramo.t < 0;
  for (const k of ["cab", "cabx", "caby", "pico", "cola", "ala"] as const) m[k].obj = p[k];
  if (!agachada) m.aplasta.obj = p.aplasta;
  m.giro.obj = objGiro + p.giro;
  m.vuelo.obj = objVuelo;
  m.fuerza.obj = fuerza || (brinco > 0 ? 0.7 : 0);
  if (brinco > 0) m.ala.obj = 0.9;
  if (objLado) m.lado.obj = objLado;
  else if (!enVuelo()) m.lado.obj = p.lado;
  m.carta.obj = (cartaViaje ?? estado.lleva) ? 1 : 0;
  m.balanceo.obj = limita(Math.hypot(vx, vy) * 0.045, 0, 34) - limita(brincoV * 0.03, -14, 14);
  aleteo += dt * ritmo * Math.PI * 2;
  ojo(performance.now() < humorHasta ? humorOjo : p.ojo);
}

function base(enAire: boolean): Pose {
  const p = { ...NEUTRA };
  if (enAire) {
    p.ala = 1;
    if (caza) p.pico = 1;
    return p;
  }
  if (estado.dormida) return { ...p, cab: 22, cabx: 0, caby: 16, cola: 5, aplasta: 0.1, ojo: "cerrado" };
  if (mira) {
    const cx = x, cy = y - 240 * escala;
    const dx = mira.x - cx, dy = mira.y - cy;
    if (dx < -170 * escala) p.lado = -1;
    p.cab = limita((Math.atan2(dy, Math.abs(dx) + 90) * 180) / Math.PI, -26, 24) * 0.75;
    p.cabx = limita(Math.abs(dx) / 60, 0, 7);
  }
  return p;
}

function ojo(cual: Ojo) {
  const a = $("ave");
  if (a.dataset.ojo !== cual) a.dataset.ojo = cual;
}

// ---------- Pintar ----------

const pieza = (n: string) => document.querySelector<SVGGElement>(`#ave .${n}`)!;
const g = {
  todo: pieza("todo"), patas: pieza("patas"), cuerpo: pieza("cuerpo"), cola: pieza("cola"), cabeza: pieza("cabeza"), bola: pieza("bola"), garganta: pieza("garganta"),
  bolaRecorte: document.querySelector<SVGElement>(".bola-recorte")!,
  plegada: pieza("plegada"), cerca: pieza("ala-cerca"), lejos: pieza("ala-lejos"),
  arriba: pieza("pico-arriba"), abajo: pieza("pico-abajo"), carta: pieza("carta"),
};
const pon = (e: SVGElement, t: string) => e.setAttribute("transform", t);
const n = (v: number) => v.toFixed(2);
const estela: (Punto & { t: number })[] = [];

function pinta() {
  const vuelo = limita(m.vuelo.x, 0, 1.15);
  const abre = limita(Math.max(m.ala.x, m.vuelo.x), 0, 1);
  // La batida: arriba (1), abajo (-0.8); planeando, a media altura.
  const f = limita(m.fuerza.x, 0, 1);
  const bate = Math.cos(aleteo) * 0.92 * f + 0.1 * f + (1 - f) * (0.5 + 0.35 * (1 - vuelo));
  const bate2 = Math.cos(aleteo - 0.45) * 0.92 * f + 0.1 * f + (1 - f) * (0.62 + 0.3 * (1 - vuelo));
  const gira = 28 * vuelo + m.giro.x + girando;
  const vaiven = Math.sin(aleteo) * 11 * f * vuelo;
  // Se estira al subir y se aplasta al caer.
  const q = limita(m.aplasta.x - limita(brincoV / 9000, -0.05, 0.05), -0.25, 0.4);

  // Al darse la vuelta nunca se queda en un hilo.
  const perfil = (m.lado.x < 0 ? -1 : 1) * Math.max(0.4, Math.abs(m.lado.x));
  $("ave").style.transform = `translate(${n(x)}px, ${n(y)}px) scale(${(escala * perfil).toFixed(4)}, ${escala.toFixed(4)})`;
  pon(g.todo, `translate(0 ${n(-brinco + vaiven)}) translate(${PATAS.x} ${PATAS.y}) scale(${(1 + q * 0.45).toFixed(3)} ${(1 - q).toFixed(3)}) translate(${-PATAS.x} ${-PATAS.y})`);
  pon(g.patas, `translate(0 ${n(-84 * Math.min(1, vuelo * 1.4))})`);
  pon(g.cuerpo, `rotate(${n(gira)} 262 258)`);
  pon(g.cola, `rotate(${n(m.cola.x - 3 * vuelo - vaiven * 0.6 - limita(vy / 60, -9, 9) * vuelo)} 226 322)`);
  const cab = m.cab.x - (28 + m.giro.x * 0.55) * vuelo;
  // La bola de la cabeza solo se desplaza; la garganta gira la mitad, como un cuello, y va recortada
  // a la silueta, así que las piezas encajan en cualquier postura.
  const lleva = `translate(${n(m.cabx.x + 10 * vuelo)} ${n(m.caby.x + 4 * vuelo)})`;
  pon(g.bola, lleva);
  pon(g.bolaRecorte, lleva);
  pon(g.garganta, `${lleva} rotate(${n(limita(cab * 0.5, -20, 12))} 284 184)`);
  pon(g.cabeza, `${lleva} rotate(${n(cab)} 284 184)`);
  const abrePico = limita(m.pico.x, 0, 1.2);
  pon(g.arriba, `rotate(${n(-20 * abrePico)} 362 167)`);
  pon(g.abajo, `rotate(${n(24 * abrePico)} 362 167)`);
  const c = Math.max(0, m.carta.x);
  g.carta.style.display = c < 0.02 ? "none" : "";
  pon(g.carta, `translate(400 170) rotate(${n(-gira - cab + m.balanceo.x)}) scale(${c.toFixed(3)})`);

  g.plegada.style.opacity = abre > 0.18 ? "0" : "1";
  const abierta = abre > 0.18 ? "" : "none";
  g.cerca.style.display = g.lejos.style.display = abierta;
  const tam = 0.55 + 0.45 * abre;
  const ala = (b: number, dx: number, dy: number) =>
    `translate(${dx} ${dy}) rotate(${n(-gira * 0.75 - 34 * abre * (1 - Math.min(1, vuelo)) - Math.sin(aleteo) * 13 * f)}) scale(${tam.toFixed(3)} ${(tam * (Math.abs(b) < 0.2 ? (b < 0 ? -0.2 : 0.2) : b)).toFixed(3)})`;
  pon(g.cerca, ala(bate, 296, 246));
  pon(g.lejos, ala(bate2, 322, 232));

  pintaEstela();
  pintarRuta();
}

/** La estela blanca de los vuelos sueltos; en los viajes ya está la ruta. */
function pintaEstela() {
  const ahora = performance.now();
  const veloz = Math.hypot(vx, vy) > 220 && (tramo || rizo) && !quieta();
  if (veloz) {
    estela.push({ x, y: y - CUERPO * escala, t: ahora });
  }
  while (estela.length && ahora - estela[0].t > 300) estela.shift();
  const camino = document.querySelector("#estela path")!;
  if (estela.length < 3) return camino.setAttribute("d", "");
  const lado1: string[] = [], lado2: string[] = [];
  estela.forEach((p, i) => {
    const q = estela[Math.min(i + 1, estela.length - 1)], o = estela[Math.max(i - 1, 0)];
    const l = Math.hypot(q.x - o.x, q.y - o.y) || 1;
    const w = 26 * escala * (1 - (ahora - p.t) / 300);
    const nx = (-(q.y - o.y) / l) * w, ny = ((q.x - o.x) / l) * w;
    lado1.push(`${n(p.x + nx)} ${n(p.y + ny)}`);
    lado2.unshift(`${n(p.x - nx)} ${n(p.y - ny)}`);
  });
  camino.setAttribute("d", `M${lado1.join("L")}L${lado2.join("L")}Z`);
}

// ---------- El bucle: solo corre mientras algo se mueve ----------

let cuadro = 0, antes = 0;
function despertar() {
  if (cuadro) return;
  antes = 0;
  cuadro = requestAnimationFrame(bucle);
}
function bucle(ahora: number) {
  const dt = antes ? Math.min(0.05, (ahora - antes) / 1000) : 1 / 60;
  antes = ahora;
  avanza(dt);
  if (calma.matches) juntas.forEach((j) => j.fija());
  else {
    const pasos = Math.ceil(dt / 0.006);
    for (let i = 0; i < pasos; i++) juntas.forEach((j) => j.paso(dt / pasos));
  }
  pinta();
  const parado = !enVuelo() && !gesto && !brincos && !estela.length && ahora > humorHasta && juntas.every((j) => j.quieto);
  cuadro = parado ? 0 : requestAnimationFrame(bucle);
}

// ---------- Partículas ----------

const COLORES = ["#1b3c8f", "#ffffff", "#e8553e", "#cfe5ff"];
function suelta(html: string, px: number, py: number, pasos: Keyframe[], ms: number, retraso = 0) {
  if (quieta()) return;
  const e = document.createElement("div");
  e.className = "particula";
  e.style.left = `${px}px`;
  e.style.top = `${py}px`;
  e.innerHTML = html;
  $("volador").append(e);
  e.animate(pasos, { duration: ms, delay: retraso, fill: "both", easing: "linear" }).finished.finally(() => e.remove());
}

function plumas(cuantas: number, px = x, py = y - CUERPO * escala) {
  for (let i = 0; i < cuantas; i++) {
    const dx = azar(-90, 90), gira = azar(-160, 160), t = azar(0.8, 1.3), s = azar(0.7, 1.2);
    suelta(
      `<svg width="34" height="16" viewBox="0 0 34 16"><path d="M2 8C10-1 24 0 32 5 27 14 11 17 2 8Z" fill="${COLORES[i % 2 ? 1 : 0]}" stroke="#13211d" stroke-width="2"/><path d="M2 8 24 7" stroke="#13211d" stroke-width="1.5"/></svg>`,
      px, py,
      [
        { transform: `translate(0, 0) rotate(0deg) scale(${s})`, opacity: 1, easing: "cubic-bezier(0.1, 0.8, 0.4, 1)" },
        { transform: `translate(${dx}px, ${azar(-60, -15)}px) rotate(${gira / 2}deg) scale(${s})`, opacity: 1, offset: 0.3, easing: "ease-in-out" },
        { transform: `translate(${dx * 0.6}px, 50px) rotate(${gira}deg) scale(${s})`, opacity: 1, offset: 0.7, easing: "ease-in-out" },
        { transform: `translate(${dx * 1.1}px, 110px) rotate(${gira * 0.6}deg) scale(${s})`, opacity: 0 },
      ],
      1500 * t,
    );
  }
}

/** Rayos y confeti donde se entrega el sobre. */
function estallido(sitio: DOMRect) {
  const cx = sitio.left + sitio.width / 2, cy = sitio.top + sitio.height / 2;
  for (let i = 0; i < 12; i++) {
    const a = (i / 12) * 360;
    suelta(`<i class="rayo"></i>`, cx, cy, [
      { transform: `rotate(${a}deg) translateX(30px) scaleX(0)`, easing: "cubic-bezier(0.1, 0.9, 0.3, 1)" },
      { transform: `rotate(${a}deg) translateX(${i % 2 ? 62 : 76}px) scaleX(1)`, offset: 0.45 },
      { transform: `rotate(${a}deg) translateX(${i % 2 ? 92 : 112}px) scaleX(0)` },
    ], 560);
  }
  for (let i = 0; i < 20; i++) {
    const a = azar(0, Math.PI * 2), l = azar(60, 190), s = azar(0.6, 1.3);
    const dx = Math.cos(a) * l, dy = Math.sin(a) * l - 40;
    suelta(`<i class="${i % 3 ? "papel" : "papel redondo"}" style="background:${COLORES[i % 4]}"></i>`, cx, cy, [
      { transform: `translate(0, 0) scale(${s})`, easing: "cubic-bezier(0.05, 0.8, 0.3, 1)" },
      { transform: `translate(${dx}px, ${dy}px) rotate(${azar(-300, 300)}deg) scale(${s})`, offset: 0.45, easing: "cubic-bezier(0.5, 0, 0.9, 0.6)" },
      { transform: `translate(${dx * 1.15}px, ${dy + 170}px) rotate(${azar(-700, 700)}deg) scale(0)` },
    ], azar(900, 1400));
  }
}

const SOBRE = `<svg width="72" height="50" viewBox="-4 -4 100 70"><use href="#sobre"/></svg>`;
/** El sobre cae del pico al sitio. */
function dejarCaer(r: DOMRect): Promise<void> {
  if (quieta()) return Promise.resolve();
  const s = m.lado.x < 0 ? -1 : 1;
  const px = x + 130 * escala * s, py = y - 235 * escala;
  const dx = r.left + r.width / 2 - px, dy = r.top + r.height / 2 - py;
  suelta(SOBRE, px, py, [
    { transform: "translate(-50%, 0) scale(0.7)", easing: "cubic-bezier(0.3, -0.4, 0.8, 0.6)" },
    { transform: `translate(calc(-50% + ${dx}px), ${dy}px) rotate(200deg) scale(0.25)` },
  ], 260);
  return new Promise((ok) => setTimeout(ok, 240));
}

function nota(i: number) {
  const s = m.lado.x < 0 ? -1 : 1;
  suelta(`<svg width="26" height="30" viewBox="0 0 26 30"><path d="M9 24V5l13-3v18" fill="none" stroke="#13211d" stroke-width="3" stroke-linejoin="round"/><circle cx="6" cy="24" r="4.5" fill="#13211d"/><circle cx="19" cy="20" r="4.5" fill="#13211d"/></svg>`,
    x + 135 * escala * s, y - 285 * escala, [
      { transform: "translate(0, 0) scale(0.2)", opacity: 1, easing: "cubic-bezier(0.1, 0.8, 0.4, 1)" },
      { transform: `translate(${(26 + i * 12) * s}px, -26px) rotate(-12deg) scale(1)`, opacity: 1, offset: 0.35 },
      { transform: `translate(${(44 + i * 20) * s}px, -84px) rotate(14deg) scale(0.9)`, opacity: 0 },
    ], 1300);
}

function late(e: Element) {
  if (!quieta()) e.animate([{ scale: "1" }, { scale: "0.82 1.12" }, { scale: "1.22 0.9" }, { scale: "0.96 1.04" }, { scale: "1" }], { duration: 520, easing: "ease-out" });
}

/** Hace destellar el sitio donde la golondrina suelta el sobre. */
export function destellar(sitio: Element | null) {
  if (!sitio) return;
  sitio.classList.remove("destello");
  void (sitio as HTMLElement).offsetWidth;
  sitio.classList.add("destello");
  sitio.addEventListener("animationend", () => sitio.classList.remove("destello"), { once: true });
}

// ---------- Gestos ----------

function hacer(...pasos: [number, Partial<Pose>][]) {
  gesto = { pasos, t: 0 };
  despertar();
}
function siente(cual: Ojo, ms: number) {
  humorOjo = cual;
  humorHasta = performance.now() + ms;
  despertar();
}

function trina() {
  hacer([140, { cab: -20, pico: 0.9, aplasta: 0.06 }], [110, { cab: -16, pico: 0.1 }], [140, { cab: -24, pico: 1 }], [110, { cab: -18, pico: 0.1 }], [320, { cab: -28, pico: 1, cola: -8 }], [160, {}]);
  siente("feliz", 980);
  [0, 250, 500].forEach((ms, i) => setTimeout(() => nota(i), ms));
}
const gestos: (() => void)[] = [
  // Ladea la cabeza, curiosa.
  () => hacer([700, { cab: -20, cabx: 4 }], [600, { cab: 15 }], [200, {}]),
  // Se acicala el ala.
  () => hacer([260, { cab: 66, cabx: 2, caby: 7, ojo: "cerrado" }], ...[1, 2, 3].flatMap((): [number, Partial<Pose>][] => [[110, { cab: 78, cabx: 0, caby: 12, pico: 0.4, ojo: "cerrado" }], [110, { cab: 62, cabx: 2, caby: 6, ojo: "cerrado" }]]), [260, { cab: -10 }]),
  // Estira las alas.
  () => hacer([180, { aplasta: 0.12 }], [760, { ala: 1, aplasta: -0.1, cab: -14, cola: 6 }], [220, { ala: 0.4 }], [160, {}]),
  // Sacude la cola.
  () => hacer([100, { cola: -16 }], [100, { cola: 12 }], [100, { cola: -14 }], [160, { cola: 6 }]),
  // Un saltito.
  () => saltar(1),
  trina,
];
const otear = () =>
  hacer([650, { lado: 1, cab: -16, cabx: 8, aplasta: -0.08 }], [600, { lado: 1, cab: 14, cabx: 8 }], [700, { lado: -1, cab: -16, cabx: 8, aplasta: -0.08 }], [600, { lado: -1, cab: 12, cabx: 8 }], [300, { lado: 1 }]);

let relojGesto = 0;
let ultimo = -1;
function programarGesto() {
  clearTimeout(relojGesto);
  relojGesto = window.setTimeout(() => {
    if (quieta() || enVuelo() || estado.dormida || gesto || brincos) return programarGesto();
    if (estado.buscando) return otear();
    let i = ultimo;
    while (i === ultimo) i = Math.floor(Math.random() * gestos.length);
    // Con el sobre en el pico ni canta ni se acicala.
    if (m.carta.obj && (i === 1 || gestos[i] === trina)) i = 0;
    ultimo = i;
    gestos[i]();
    programarGesto();
  }, estado.buscando ? azar(500, 1100) : azar(3200, 7000));
}

export function saltar(veces = 2) {
  siente("feliz", veces * 520);
  if (quieta() || enVuelo()) return;
  gesto = null;
  brincos = veces;
  brincoV = 480;
  brinco = 0.1;
  despertar();
}

/** Dice que no con la cabeza, y se le cae alguna pluma del susto. */
export function negar() {
  siente("triste", 1700);
  if (quieta()) return;
  plumas(5);
  const seguir = () => {
    m.aplasta.v += 4;
    hacer(...[1, 2, 3].flatMap((): [number, Partial<Pose>][] => [[120, { cabx: -20, cab: 2, caby: 8 }], [120, { cabx: 14, cab: 14, caby: 8 }]]), [650, { cab: 20, caby: 14, cola: 8 }], [150, {}]);
  };
  if (enVuelo()) setTimeout(seguir, 900);
  else seguir();
}

// ---------- Lo que le pide la app ----------

export function contar(e: Omit<typeof estado, "dormida">) {
  const cambiaSitio = e.sitio !== estado.sitio;
  const cambiaBusca = e.buscando !== estado.buscando;
  Object.assign(estado, e);
  if (cambiaSitio) {
    // En la capa superior solo cuando se posa en un diálogo; si no, bajo su fondo oscuro.
    const v = $("volador");
    if (v.matches(":popover-open")) v.hidePopover();
    if (e.sitio) v.showPopover();
  }
  if (cambiaBusca) {
    if (!enVuelo()) gesto = null;
    programarGesto();
  }
  despertar();
}

/** Mira un punto de la ventana: el puntero, el dedo o el aparato con el que habla. */
export function mirarA(px: number, py: number) {
  mira = { x: px, y: py };
  const cx = x + 12 * escala * m.lado.x, cy = y - 266 * escala;
  const dx = px - cx, dy = py - cy, d = Math.hypot(dx, dy) || 1;
  const k = Math.min(1, d / 120) * 11;
  document.querySelector<SVGElement>("#ave .pupil")!.style.transform = `translate(${(dx / d) * k * (m.lado.x < 0 ? -1 : 1) - 4}px, ${(dy / d) * k}px)`;
  despertar();
}
export function mirar(sitio: Element | null) {
  if (!sitio) return;
  const r = sitio.getBoundingClientRect();
  mirarA(r.left + r.width / 2, r.top + r.height / 2);
}

/** Algo se arrastra por la ventana: va a por ello. Con `null`, se acabó. */
export function perseguir(p: Punto | null) {
  if (p && (ruta || quieta())) return;
  if (p && !caza) {
    soltarTramo();
    plumas(3);
  }
  // Lo que se le escapa lo mira; el tramo de vuelta lo pone el bucle.
  caza = p;
  if (p) mirarA(p.x, p.y);
  despertar();
}

/** Sale de casa con el sobre; luego `avance` la lleva por el cielo. */
export async function salir() {
  ruta = { sentido: "sale", p: 0, obj: 0, crucero: false, saliendo: true };
  cartaViaje = true;
  const este = ruta;
  await volarA(() => enRuta(este.p), false, 60, 1, 1);
  if (este.saliendo) este.crucero = true;
  este.saliendo = false;
}

export function avance(p: number) {
  if (!ruta) return;
  ruta.obj = ruta.sentido === "sale" ? p * 0.96 : 1 - p * 0.94;
  if (quieta()) ruta.p = ruta.obj;
  despertar();
}

/** Llega al otro aparato, suelta el sobre, lo celebra con un rizo y vuelve. */
export async function entregar(alSoltar: () => void) {
  ruta ??= { sentido: "sale", p: 0, obj: 1, crucero: false };
  cartaViaje = true;
  const este = ruta;
  este.crucero = este.saliendo = false;
  este.obj = 1;
  const de = este.p, inicio = performance.now();
  await volarA(() => {
    // La línea crece con ella hasta el final.
    este.p = Math.max(este.p, Math.min(1, de + (1 - de) * ((performance.now() - inicio) / 700)));
    return enRuta(1);
  }, false, 20, 1, 1);
  este.p = 1;
  cartaViaje = false;
  await dejarCaer(parada());
  late($("parada"));
  estallido(parada());
  siente("feliz", 1500);
  alSoltar();
  await hacerRizo();
  await volarA(posadero, true, 60);
  await festejar(este);
}

/** Va de vacío al otro aparato y coge el sobre. */
export async function recoger() {
  ruta = { sentido: "entra", p: 1, obj: 1, crucero: false };
  cartaViaje = false;
  const este = ruta;
  await volarA(() => enRuta(1), false, 60, 1.25);
  if (ruta !== este) return;
  late($("parada"));
  cartaViaje = true;
  este.crucero = true;
  despertar();
}

/** Llega a casa con el sobre y lo suelta en la barra. */
export async function traer(alSoltar: () => void) {
  const este = ruta;
  if (este) este.crucero = false;
  await volarA(posadero, true, 40);
  cartaViaje = false;
  const z = $("zona").getBoundingClientRect();
  const r = new DOMRect(x + 90 * escala, z.top, 80 * escala, z.height);
  await dejarCaer(r);
  estallido(r);
  alSoltar();
  await festejar(este);
}

/** Da sus saltos antes de que la cabecera vuelva a su tamaño. */
async function festejar(este: typeof ruta) {
  acabarViaje(este);
  saltar();
  if (!quieta()) await new Promise((ok) => setTimeout(ok, 1050));
}

/** Se tuerce el viaje: vuelve a casa sin entregar. */
export async function abortar() {
  const este = ruta;
  if (!este) return;
  este.crucero = este.saliendo = false;
  plumas(6);
  await volarA(posadero, true, 80, 1.2);
  acabarViaje(este);
}

function acabarViaje(este: typeof ruta) {
  if (ruta !== este) return;
  ruta = null;
  cartaViaje = null;
  despertar();
}

// ---------- Siesta y arranque ----------

/** Se duerme tras un minuto sin que nadie toque nada; cualquier gesto la despierta. */
export function siestas(ocupada: () => boolean) {
  let reloj = 0;
  const duerme = (si: boolean) => {
    if (si === estado.dormida) return;
    estado.dormida = si;
    document.body.classList.toggle("asleep", si);
    gesto = null;
    if (!si) saltar(1);
    despertar();
  };
  const toca = () => {
    duerme(false);
    clearTimeout(reloj);
    reloj = window.setTimeout(() => (ocupada() ? toca() : duerme(true)), 60_000);
  };
  for (const e of ["pointermove", "pointerdown", "keydown", "wheel", "focus"]) addEventListener(e, toca, { passive: true });
  toca();
}

// Tocarla le hace gracia.
$("percha").onpointerdown = () => {
  if (enVuelo() || estado.dormida) return;
  if (m.carta.obj || Math.random() < 0.4) saltar();
  else trina();
};

document.addEventListener("visibilitychange", () => {
  // Con la ventana escondida no hay cuadros: lo que estuviera volando, llega ya.
  if (document.hidden) {
    if (tramo) colocar(tramo.a());
    soltarTramo();
  } else despertar();
});
const vigia = new ResizeObserver(despertar);
[document.body, $("percha"), $("zona")].forEach((e) => vigia.observe(e));
document.fonts.ready.then(despertar);
calma.addEventListener("change", despertar);
programarGesto();
