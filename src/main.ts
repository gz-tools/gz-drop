import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { $, archivos, el, fecha, iconos, numero, tamano, tiempo } from "./dom";
import { elegirIdioma, t, textoError } from "./i18n";
import * as ave from "./ave";

type Tipo = "escritorio" | "portatil" | "movil" | "tablet";
interface Dispositivo { id: string; alias: string; tipo: Tipo; ip: string; puerto: number; huella: string; protocolo: "gzdrop" | "localsend"; favorito: boolean }
interface Favorito { id: string; alias: string; huella: string }
interface Ajustes {
  alias: string; carpeta: string; tema: string; idioma: string; recepcion: "preguntar" | "favoritos" | "todos";
  pin: string; favoritos: Favorito[]; bandeja: boolean; copiar_textos: boolean; localsend: boolean; segundo_plano: boolean;
}
interface Inicio { tipo: Tipo; equipo: string; ajustes: Ajustes; dispositivos: Dispositivo[]; escritorio: boolean; version: string }
interface Medida { ruta: string; nombre: string; carpeta: boolean; archivos: number; tamano: number }
interface EventoEnvio { id: number; fase: string; bytes: number; total: number; mensaje: string | null }
interface EventoRecibo { id: string; fase: string; bytes: number; total: number; mensaje: string | null }
interface Solicitud { id: string; de: string; ip: string; n: number; total: number; favorito: boolean; aceptada: boolean; archivos: { ruta: string; tamano: number }[] }
interface TextoRecibido { de: string; texto: string; copiado: boolean }
interface Historial { fecha: number; sentido: "sale" | "entra"; dispositivo: string; archivos: number; bytes: number; estado: string; nombres: string[]; carpeta: string | null; texto: string | null }

/** Un envío de archivos en marcha o cortado, como lo guarda la app para poder reanudarlo. */
interface Salida {
  id: number; dispositivo: Destino; rutas: string[]; n: number; bytes: number; activa: boolean;
  confirma: boolean; faltan: number; nombres: string[]; fallo: string | null;
}
type Destino = Pick<Dispositivo, "id" | "alias" | "ip">;

interface Fila {
  li: HTMLLIElement; estado: HTMLElement; barra: HTMLElement; pct: HTMLElement; acciones: HTMLElement;
  terminada: boolean; muestras: { t: number; b: number }[];
  /** Para la golondrina: hacia dónde va, con quién habla y en qué fase está. */
  sentido: "sale" | "entra"; quien: string; ip: string; fase: string; recogido?: boolean;
  /** El vuelo de recogida en curso: el sobre se suelta cuando ha vuelto. */
  vuelo?: Promise<void>;
  /** Para reintentar, con PIN o sin él. */
  reintento?: { dispositivo: Destino; rutas: string[]; texto: string | null };
  /** El último envío de esta fila: el reintento sigue donde se quedó. */
  envio?: number;
  /** Dónde se guarda lo que llega (la carpeta puede cambiar después). */
  carpeta?: string;
}

let ajustes: Ajustes;
let equipo = "";
let version = "";
let dispositivos: Dispositivo[] = [];
const vistos = new Set<string>();
let salida: Medida[] = [];
let textoSalida: string | null = null;
const filas = new Map<string, Fila>();
const cola: Solicitud[] = [];

// ---------- Tema e idioma ----------

function aplicarTema() {
  document.documentElement.dataset.tema = ajustes.tema;
}

async function cambiar(cambio: Partial<Ajustes>) {
  ajustes = await invoke<Ajustes>("cambiar_ajustes", { cambio });
  aplicarTema();
  elegirIdioma(ajustes.idioma);
  repintarTodo();
}

const esMovil = () => document.body.classList.contains("movil");
/** Las apps con las que se entiende, según los ajustes. */
const apps = () => (ajustes.localsend ? t("apps_ls") : "GZ Drop");

function pintarAlias() {
  $("alias").textContent = ajustes.alias;
  $("alias").setAttribute("aria-label", `${t("te_ven")} ${ajustes.alias}. ${t("cambiar_alias")}`);
}

function repintarTodo() {
  pintarAlias();
  $("nadie-detalle").textContent = t("nadie_detalle", { apps: apps() });
  if (versionNueva && !$<HTMLButtonElement>("act-si").disabled) mostrarActualizacion(versionNueva);
  pintarSalida();
  pintarDispositivos();
  pintarDestino();
  humor();
  $("aj-version").textContent = t("aj_version", { v: version });
}

// ---------- Quién soy ----------

$("alias").onclick = () => {
  const input = $<HTMLInputElement>("alias-input");
  input.value = ajustes.alias;
  input.placeholder = equipo;
  $("alias").hidden = true;
  $("alias-form").hidden = false;
  input.select();
};

const cerrarAlias = () => {
  $("alias-form").hidden = true;
  $("alias").hidden = false;
};

$<HTMLFormElement>("alias-form").onsubmit = async (e) => {
  e.preventDefault();
  ajustes.alias = await invoke<string>("cambiar_alias", { alias: $<HTMLInputElement>("alias-input").value });
  pintarAlias();
  cerrarAlias();
};
$("alias-input").onkeydown = (e) => {
  if (e.key === "Escape") cerrarAlias();
};
$("alias-input").onblur = () => setTimeout(() => {
  if (!$("alias-form").contains(document.activeElement)) cerrarAlias();
}, 0);

// ---------- Qué enviar ----------

async function anadir(rutas: string[]) {
  const nuevas = rutas.filter((r) => !salida.some((m) => m.ruta === r));
  if (!nuevas.length) return;
  const medidas = await invoke<Medida[]>("medir", { rutas: nuevas });
  // Mientras se medían pueden haber llegado otras: se suman a lo que haya ahora.
  textoSalida = null;
  salida = salida.concat(medidas.filter((m) => !salida.some((x) => x.ruta === m.ruta)));
  pintarSalida();
  if (medidas.length < nuevas.length) aviso(t("no_leido"));
}

function ponerTexto(texto: string) {
  texto = texto.trim();
  if (!texto) return;
  salida = [];
  textoSalida = texto;
  pintarSalida();
}

const hayAlgo = () => salida.length > 0 || textoSalida !== null;

function pintarSalida() {
  const items: HTMLLIElement[] = [];
  if (textoSalida !== null) {
    const li = el("li");
    const ico = el("span", "ico");
    ico.innerHTML = iconos.texto;
    const nombre = el("span", "nombre", textoSalida.replace(/\s+/g, " ").slice(0, 120));
    const quitar = el("button", "quieto quitar", t("quitar"));
    quitar.type = "button";
    quitar.onclick = () => {
      textoSalida = null;
      pintarSalida();
    };
    li.append(ico, nombre, el("span", "tam", t("texto_item")), quitar);
    items.push(li);
  }
  for (const m of salida) {
    const li = el("li");
    const ico = el("span", "ico");
    ico.innerHTML = m.carpeta ? iconos.carpeta : iconos.archivo;
    const nombre = el("span", "nombre", m.nombre);
    nombre.title = m.ruta;
    const tam = el("span", "tam", m.carpeta ? `${archivos(m.archivos)} · ${tamano(m.tamano)}` : tamano(m.tamano));
    const quitar = el("button", "quieto quitar", t("quitar"));
    quitar.type = "button";
    quitar.onclick = () => {
      salida = salida.filter((x) => x !== m);
      pintarSalida();
    };
    li.append(ico, nombre, tam, quitar);
    items.push(li);
  }
  $("lista").replaceChildren(...items);
  const hay = hayAlgo();
  $("salida").hidden = !hay;
  $("vaciar").hidden = !hay;
  $("por-enlace").hidden = salida.length === 0;
  const n = salida.reduce((a, m) => a + m.archivos, 0);
  const b = salida.reduce((a, m) => a + m.tamano, 0);
  $("resumen").textContent = salida.length ? `${archivos(n)} · ${tamano(b)}. ${t("elige_destino")}` : textoSalida !== null ? t("elige_destino") : "";
  if (hay) $("pista").hidden = true;
  pintarDispositivos();
  humor();
}

// ---------- La golondrina ----------

let encima = false;
let buscandoIp = false;
/** Lo recibido que aún trae en el pico, de vuelta a casa. */
let trayendo: Fila | null = null;
/** El envío al que acompaña volando: uno cada vez; los demás solo se cuentan. */
let guia: Fila | null = null;
/** Los diálogos que son cosa suya: se posa encima. */
const SUYOS = ["solicitud", "texto-recibido", "pedir-pin", "enlace"];
let frase: string | null = null;
let fraseReloj = 0;

const activas = () => [...filas.values()].filter((f) => !f.terminada);
const abierto = (id: string) => (document.getElementById(id) as HTMLDialogElement | null)?.open ?? false;

/** Lo que dice la golondrina: resume siempre el estado de la app. */
function voz(): string {
  if (encima) return t("voz_encima");
  if (frase) return frase;
  if (trayendo) return t("voz_trayendo", { d: trayendo.quien });
  if (abierto("pedir-pin") && filaPin) return t("voz_pin", { d: filaPin.quien });
  const a = activas();
  // Ya ha acabado, pero ella aún va de camino.
  if (!a.length && guia) return t(guia.sentido === "sale" ? "voz_volando" : "voz_trayendo", { d: guia.quien });
  if (a.length > 1) return t("voz_varias", { n: a.length });
  if (a.length === 1) {
    const f = a[0];
    if (f.sentido === "entra") return f.recogido ? t("voz_trayendo", { d: f.quien }) : t("voz_recogiendo");
    if (f.fase === "conectando") return t("voz_llamando", { d: f.quien });
    if (f.fase === "esperando") return t("voz_esperando", { d: f.quien });
    return t("voz_volando", { d: f.quien });
  }
  if (abierto("solicitud") && cola[0]) return t("voz_quiere", { d: cola[0].de });
  if (abierto("enlace")) return t("voz_enlace");
  if (buscandoIp || dispositivos.length === 0) return t("voz_buscando");
  return hayAlgo() ? t("voz_a_quien") : t("voz_reposo");
}

function humor() {
  const a = activas();
  const b = document.body.classList;
  const viaje = a.length > 0 || guia !== null;
  const buscando = (buscandoIp || dispositivos.length === 0) && !viaje && !frase && !encima;
  const destino = guia ?? a[0];
  // Con algo encima no cambia de tamaño: se mueve ella, no la barra donde se suelta.
  b.toggle("reposo", !hayAlgo() && filas.size === 0);
  b.toggle("encima", encima);
  b.toggle("buscando-red", buscando);
  b.toggle("viaje", viaje);
  b.toggle("llamando", viaje && !guia);
  if (destino) {
    const tipo = dispositivos.find((d) => d.ip === destino.ip)?.tipo ?? "escritorio";
    if ($("parada").dataset.tipo !== tipo) {
      $("parada").dataset.tipo = tipo;
      $("parada").innerHTML = iconos[tipo];
    }
  }
  const sitio = SUYOS.map((id) => $<HTMLDialogElement>(id)).find((d) => d.open) ?? null;
  sitio?.classList.add("con-ave");
  $("limpiar").hidden = a.length === filas.size;
  // El sobre: lo que has elegido, lo que está saliendo o lo que te traen.
  const lleva = a.some((f) => f.sentido === "sale" || f.recogido) || abierto("enlace") || abierto("solicitud") || trayendo !== null || (hayAlgo() && !frase);
  ave.contar({ lleva, buscando, sitio });
  const texto = voz();
  if ($("voz").textContent !== texto) $("voz").textContent = texto;
}

/** Una frase de un momento ("¡Entregado!"); luego vuelve a contar el estado. */
function decir(texto: string, ms = 2800) {
  frase = texto;
  clearTimeout(fraseReloj);
  fraseReloj = window.setTimeout(() => {
    frase = null;
    humor();
  }, ms);
  humor();
}

/** La tarjeta del aparato en "Cerca de ti"; si no está, la sección entera. */
function tarjeta(f: Fila): Element | null {
  return document.querySelector(`.disp[data-ip="${CSS.escape(f.ip)}"]`) ?? $("cerca");
}

/** Acompaña un envío por el cielo, si no está ya con otro. */
function seguir(f: Fila, p: number) {
  if (!guia && !trayendo) {
    guia = f;
    if (f.sentido === "sale") ave.salir();
    else f.vuelo = recoger(f);
    humor();
  }
  if (guia === f) ave.avance(p);
}

async function entregar(f: Fila) {
  const entregado = () => {
    ave.destellar(tarjeta(f));
    decir(t("voz_entregado"));
  };
  guia ??= f;
  if (guia !== f) {
    entregado();
    return;
  }
  humor();
  await ave.entregar(entregado);
  guia = null;
  humor();
}

async function recoger(f: Fila) {
  await ave.recoger();
  f.recogido = true;
  humor();
}

async function traido(f: Fila) {
  if (!guia) {
    guia = f;
    f.vuelo = recoger(f);
  }
  if (guia === f) {
    trayendo = f;
    humor();
    await f.vuelo;
    await ave.traer(() => recibido(f));
    guia = null;
    humor();
  } else {
    recibido(f);
    ave.saltar();
  }
}

function recibido(f: Fila) {
  f.recogido = false;
  if (trayendo === f) trayendo = null;
  ave.destellar($("zona"));
  decir(t("voz_recibido"));
}

/** El envío no ha llegado: si iba con él, da media vuelta. */
async function dejar(f: Fila) {
  f.recogido = false;
  if (guia !== f) return;
  await ave.abortar();
  guia = null;
  humor();
}

function fallo(texto: string) {
  ave.negar();
  decir(texto);
}

document.addEventListener("pointermove", (e) => ave.mirarA(e.clientX, e.clientY));
document.addEventListener("pointerdown", (e) => ave.mirarA(e.clientX, e.clientY));

ave.siestas(() => activas().length > 0 || ave.enVuelo());

$("vaciar").onclick = () => {
  salida = [];
  textoSalida = null;
  pintarSalida();
};
$("mas-archivos").onclick = async () => anadir(await invoke<string[]>("elegir_archivos"));
$("mas-carpeta").onclick = async () => {
  const c = await invoke<string | null>("elegir_carpeta");
  if (c) anadir([c]);
};

const escribir = $<HTMLDialogElement>("escribir");
$("mas-texto").onclick = () => {
  $<HTMLTextAreaElement>("es-texto").value = textoSalida ?? "";
  escribir.showModal();
};
$("es-cancelar").onclick = () => escribir.close();
$("es-listo").onclick = () => {
  ponerTexto($<HTMLTextAreaElement>("es-texto").value);
  escribir.close();
};
$("mas-portapapeles").onclick = async () => {
  try {
    ponerTexto(await invoke<string>("portapapeles"));
  } catch (err) {
    aviso(textoError(err));
  }
};

getCurrentWebview().onDragDropEvent((e) => {
  const p = e.payload;
  const antes = encima;
  if (p.type === "enter" || p.type === "over") encima = true;
  else encima = false;
  if (encima !== antes) humor();
  if (p.type === "enter" || p.type === "over") ave.perseguir({ x: p.position.x / devicePixelRatio, y: p.position.y / devicePixelRatio });
  else ave.perseguir(null);
  if (p.type === "drop") anadir(p.paths);
});

// Ctrl+V fuera de un campo de texto: pega lo copiado como texto para enviar.
document.addEventListener("keydown", (e) => {
  if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "v") return;
  const a = document.activeElement;
  if (a instanceof HTMLInputElement || a instanceof HTMLTextAreaElement || document.querySelector("dialog[open]")) return;
  e.preventDefault();
  $("mas-portapapeles").click();
});

// ---------- Compartir por enlace ----------

/** Copia y lo confirma en el propio botón. */
async function copiarCon(b: HTMLElement, texto: string) {
  await invoke("copiar", { texto });
  b.textContent = t("copiado");
  setTimeout(() => (b.textContent = t("copiar")), 1500);
}

const dEnlace = $<HTMLDialogElement>("enlace");
$("por-enlace").onclick = async () => {
  try {
    const r = await invoke<{ url: string; qr: string }>("compartir_enlace", { rutas: salida.map((m) => m.ruta) });
    $("en-qr").innerHTML = r.qr;
    $("en-url").textContent = r.url;
    $("en-descargas").textContent = t("enlace_descargas", { n: 0 });
    dEnlace.showModal();
    humor();
  } catch (err) {
    aviso(textoError(err));
  }
};
$("en-copiar").onclick = () => copiarCon($("en-copiar"), $("en-url").textContent ?? "");
$("en-parar").onclick = () => dEnlace.close();
dEnlace.onclose = () => invoke("parar_enlace");
listen<number>("enlace", ({ payload }) => {
  $("en-descargas").textContent = t("enlace_descargas", { n: payload });
});

// ---------- Cerca de ti ----------

function pintarDispositivos() {
  const ul = $("dispositivos");
  ul.replaceChildren(
    ...dispositivos.map((d) => {
      const li = el("li");
      const card = el("div", "disp");
      if (!hayAlgo()) card.classList.add("sin-nada");
      if (!vistos.has(d.id)) card.classList.add("nuevo");
      if (d.favorito) card.classList.add("favorito");
      card.dataset.ip = d.ip;
      const principal = el("button", "principal");
      principal.type = "button";
      principal.setAttribute("aria-label", `${t("enviar")}: ${d.alias}`);
      principal.onclick = () => enviarA(d);
      const ico = el("span", "ico");
      ico.innerHTML = iconos[d.tipo] ?? iconos.escritorio;
      const textos = el("span", "textos");
      const detalle = el("div", "detalle");
      detalle.append(`${t(d.tipo)} · ${d.ip}`);
      if (d.protocolo === "localsend") detalle.append(el("span", "sello", "LocalSend"));
      textos.append(el("div", "alias", d.alias), detalle);
      const estrella = el("button", "estrella");
      estrella.type = "button";
      estrella.innerHTML = iconos.estrella;
      estrella.title = d.favorito ? t("favorito_si") : t("favorito_no");
      estrella.setAttribute("aria-label", estrella.title);
      estrella.setAttribute("aria-pressed", String(d.favorito));
      estrella.onclick = async () => {
        try {
          await invoke("favorito", { id: d.id, si: !d.favorito });
          ajustes = (await invoke<Inicio>("inicio")).ajustes;
        } catch (err) {
          aviso(textoError(err));
        }
      };
      card.append(principal, ico, textos, el("span", "enviar", t("enviar")), estrella);
      li.append(card);
      return li;
    }),
  );
  dispositivos.forEach((d) => vistos.add(d.id));
  $("nadie").hidden = dispositivos.length > 0;
  humor();
}

function enviarA(d: Dispositivo) {
  if (!hayAlgo()) {
    aviso(t("primero"));
    return;
  }
  lanzar(d, salida.map((m) => m.ruta), textoSalida, null);
}

async function lanzar(d: Destino, rutas: string[], texto: string | null, pin: string | null, fila_?: Fila) {
  const n = salida.reduce((a, m) => a + m.archivos, 0);
  const b = salida.reduce((a, m) => a + m.tamano, 0);
  try {
    const id = await invoke<number>("enviar", { dispositivo: d.id, rutas, texto, pin, anterior: fila_?.envio ?? null });
    const sub = texto !== null ? t("texto_item") : `${archivos(n)} · ${tamano(b)}`;
    const f = fila_ ? recolocar(fila_, `s${id}`) : fila(`s${id}`, "sale", `${t("h_sale", { d: d.alias })}`, sub, d.alias, d.ip, Number(id));
    f.reintento = { dispositivo: d, rutas, texto };
    f.envio = id;
    f.estado.textContent = t("conectando");
  } catch (err) {
    aviso(textoError(err));
  }
}

/** Reutiliza la fila de un envío para el reintento. */
function recolocar(f: Fila, clave: string): Fila {
  for (const [k, v] of filas) if (v === f) filas.delete(k);
  filas.set(clave, f);
  f.terminada = false;
  f.fase = "conectando";
  humor();
  f.li.classList.remove("mal", "hecha");
  f.muestras = [];
  f.barra.style.width = "0";
  f.li.querySelector(".faltan")?.remove();
  const id = Number(clave.slice(1));
  f.acciones.replaceChildren(botonCancelar(id));
  return f;
}

$<HTMLFormElement>("ip-form").onsubmit = async (e) => {
  e.preventDefault();
  const ip = $<HTMLInputElement>("ip").value.trim();
  if (!ip) return;
  const avisoIp = $("ip-aviso");
  try {
    avisoIp.textContent = t("ip_preguntando", { ip });
    buscandoIp = true;
    humor();
    await invoke("sondear", { ip });
    setTimeout(() => {
      buscandoIp = false;
      const hay = dispositivos.some((d) => d.ip === ip);
      avisoIp.textContent = hay ? t("ip_encontrado") : t("ip_no", { apps: apps() });
      if (hay) ave.saltar();
      humor();
    }, 2500);
  } catch (err) {
    buscandoIp = false;
    avisoIp.textContent = textoError(err);
    fallo(t("voz_camino"));
  }
};

// ---------- Envíos y recepciones ----------

function boton(texto: string, alPulsar: (b: HTMLButtonElement) => void) {
  const b = el("button", "quieto", texto);
  b.type = "button";
  b.onclick = () => alPulsar(b);
  return b;
}
const botonCancelar = (id: number) => boton(t("cancelar"), () => invoke("cancelar", { id }));

function fila(clave: string, sentido: "sale" | "entra", titulo: string, sub: string, quien: string, ip: string, idEnvio?: number): Fila {
  const li = el("li", `fila ${sentido}`);
  const flecha = el("span", "sentido", sentido === "sale" ? "↑" : "↓");
  const cuerpo = el("div");
  const estado = el("div", "estado");
  const barra = el("i");
  const pista = el("div", "barra");
  pista.append(barra);
  cuerpo.append(el("div", "titulo", `${titulo} · ${sub}`), estado, pista);
  const acciones = el("div", "acciones");
  const pct = el("div", "pct");
  const lado = el("div", "lado");
  lado.append(pct, acciones);
  li.append(flecha, cuerpo, lado);
  $("filas").prepend(li);
  $("transferencias").hidden = false;
  const f: Fila = { li, estado, barra, pct, acciones, terminada: false, muestras: [], sentido, quien, ip, fase: "conectando" };
  filas.set(clave, f);
  humor();
  if (idEnvio !== undefined) acciones.append(botonCancelar(idEnvio));
  return f;
}

function progreso(f: Fila, bytes: number, total: number) {
  const ahora = performance.now();
  f.muestras.push({ t: ahora, b: bytes });
  while (f.muestras.length > 2 && ahora - f.muestras[0].t > 3000) f.muestras.shift();
  const a = f.muestras[0];
  const vel = ahora > a.t ? ((bytes - a.b) / (ahora - a.t)) * 1000 : 0;
  const p = total ? Math.min(100, (bytes / total) * 100) : 0;
  f.barra.style.width = `${p}%`;
  f.pct.textContent = `${Math.floor(p)} %`;
  seguir(f, p / 100);
  const partes = [`${tamano(bytes)} ${t("de")} ${tamano(total)}`];
  if (vel > 0) partes.push(`${tamano(vel)}/s`, `${t("quedan")} ${tiempo((total - bytes) / vel)}`);
  f.estado.textContent = partes.join(" · ");
}

function terminar(f: Fila, texto: string, bien: boolean) {
  f.terminada = true;
  f.estado.textContent = texto;
  f.li.classList.toggle("hecha", bien);
  f.li.classList.toggle("mal", !bien);
  if (bien) f.barra.style.width = "100%";
  else dejar(f);
  f.pct.textContent = "";
  humor();
  f.acciones.replaceChildren();
  // En Android no se puede abrir una carpeta desde aquí.
  if (bien && f.carpeta && !esMovil()) f.acciones.append(boton(t("abrir_carpeta"), () => invoke("abrir", { ruta: f.carpeta })));
  if (!bien && f.reintento) {
    const b = boton(t("reintentar"), () => reintentar(f));
    f.acciones.append(b);
    if (f.reintento.texto === null) pintarFaltan(f, b);
  }
}

/** Qué archivos no llegaron: el que falló, delante. */
async function pintarFaltan(f: Fila, reanudar: HTMLElement) {
  const s = await invoke<Salida | null>("salida", { id: f.envio });
  // Mientras tanto puede haberse reintentado.
  if (!s || !f.terminada || s.id !== f.envio) return;
  if (s.confirma && s.faltan < s.n) reanudar.textContent = t("reanudar");
  // Quien recibe tiene una versión que no lo dice: solo se sabe si hubo uno que no se pudo leer.
  const nombres = s.confirma ? s.nombres : s.fallo ? [s.fallo] : [];
  if (!nombres.length) return;
  const d = el("details", "faltan");
  const items = nombres.map((n) => {
    const li = el("li", n === s.fallo ? "roto" : "", n);
    if (n === s.fallo) li.append(el("small", "", t("ilegible")));
    return li;
  });
  if (s.confirma && s.faltan > nombres.length) items.push(el("li", "flojo", t("y_mas", { n: numero(s.faltan - nombres.length) })));
  const ul = el("ul");
  ul.append(...items);
  d.append(el("summary", "", s.confirma ? t("faltan", { n: numero(s.faltan), de: numero(s.n) }) : t("no_leido_uno")), ul);
  f.li.querySelector(".faltan")?.remove();
  f.estado.after(d);
}

/** Al abrir la app: lo que se quedó a medias, y lo que siga en marcha si Android rehízo la ventana. */
async function recuperarSalidas() {
  for (const s of await invoke<Salida[]>("salidas")) {
    if (filas.has(`s${s.id}`)) continue;
    const f = fila(`s${s.id}`, "sale", t("h_sale", { d: s.dispositivo.alias }), `${archivos(s.n)} · ${tamano(s.bytes)}`, s.dispositivo.alias, s.dispositivo.ip, s.id);
    f.reintento = { dispositivo: s.dispositivo, rutas: s.rutas, texto: null };
    f.envio = s.id;
    if (s.activa) f.estado.textContent = t("conectando");
    else terminar(f, t("a_medias"), false);
  }
}

function reintentar(f: Fila) {
  if (f.fase === "pin") pedirPin(f);
  else if (f.reintento) lanzar(f.reintento.dispositivo, f.reintento.rutas, f.reintento.texto, null, f);
}

// PIN: se pregunta y se reintenta con la misma fila.
const dPin = $<HTMLDialogElement>("pedir-pin");
let filaPin: Fila | null = null;
function pedirPin(f: Fila) {
  // Con otro PIN a medias, este espera en su fila, con «Reintentar».
  if (!f.reintento || dPin.open) return;
  filaPin = f;
  $("pin-detalle").textContent = t("pin_detalle", { de: f.reintento.dispositivo.alias });
  $<HTMLInputElement>("pin-input").value = "";
  dPin.showModal();
  humor();
}
$("pin-cancelar").onclick = () => { dPin.close(); decir(t("voz_cancelado")); };
dPin.oncancel = () => decir(t("voz_cancelado"));
$<HTMLFormElement>("pin-form").onsubmit = (e) => {
  e.preventDefault();
  const pin = $<HTMLInputElement>("pin-input").value.trim();
  dPin.close();
  if (filaPin?.reintento && pin) {
    const r = filaPin.reintento;
    lanzar(r.dispositivo, r.rutas, r.texto, pin, filaPin);
  }
};

listen<EventoEnvio>("envio", ({ payload: e }) => {
  const f = filas.get(`s${e.id}`);
  if (!f || f.terminada) return;
  const cambia = f.fase !== e.fase;
  f.fase = e.fase;
  switch (e.fase) {
    case "conectando": f.estado.textContent = t("conectando"); break;
    case "esperando": f.estado.textContent = t("esperando"); ave.mirar($("parada")); break;
    case "enviando": progreso(f, e.bytes, e.total); break;
    case "hecho": terminar(f, t("enviado"), true); entregar(f); break;
    case "rechazado": terminar(f, t("dijo_no"), false); fallo(t("voz_rechazado", { d: f.quien })); break;
    case "cancelado":
      if (e.mensaje === "receptor") { terminar(f, t("cancelo_otro"), false); fallo(t("voz_rechazado", { d: f.quien })); }
      else { terminar(f, t("cancelado"), false); decir(t("voz_cancelado")); }
      break;
    case "pin": terminar(f, t("pin_titulo"), false); pedirPin(f); break;
    default: terminar(f, `${t("no_se_pudo")} ${textoError(e.mensaje ?? "")}`, false); fallo(t("voz_camino"));
  }
  if (cambia) humor();
});

listen<EventoRecibo>("recepcion", ({ payload: e }) => {
  if (e.fase === "caducado" || e.fase === "rechazado") quitarSolicitud(e.id);
  const f = filas.get(`r${e.id}`);
  if (!f || f.terminada) return;
  f.fase = e.fase;
  switch (e.fase) {
    case "recibiendo": progreso(f, e.bytes, e.total); break;
    case "hecho": terminar(f, t("recibido"), true); traido(f); break;
    case "cancelado": terminar(f, t("cancelado"), false); decir(t("voz_cancelado")); break;
    // Lo de LocalSend no se puede retomar: llega entero o nada.
    case "error": terminar(f, t(e.id.startsWith("ls") ? "se_corto_ls" : "se_corto"), false); fallo(t("voz_camino")); break;
  }
});

$("limpiar").onclick = () => {
  for (const [k, f] of filas) {
    if (f.terminada) {
      if (f.envio !== undefined) invoke("olvidar_salida", { id: f.envio });
      f.li.remove();
      filas.delete(k);
    }
  }
  $("transferencias").hidden = filas.size === 0;
  humor();
};

// ---------- Alguien quiere enviarme ----------

const dialogo = $<HTMLDialogElement>("solicitud");

function mostrarSolicitud() {
  const s = cola[0];
  if (!s) {
    if (dialogo.open) dialogo.close();
    return;
  }
  $("sol-titulo").textContent = s.n === 1 ? t("quiere_uno", { de: s.de }) : t("quiere_n", { de: s.de, n: numero(s.n) });
  $("sol-detalle").textContent = t("en_total", { t: tamano(s.total), ip: s.ip });
  const items = s.archivos.map((a) => {
    const li = el("li");
    li.append(el("span", "", a.ruta), el("span", "", tamano(a.tamano)));
    return li;
  });
  if (s.n > s.archivos.length) items.push(el("li", "flojo", t("y_mas", { n: numero(s.n - s.archivos.length) })) as HTMLLIElement);
  $("sol-archivos").replaceChildren(...items);
  if (!dialogo.open) dialogo.showModal();
  humor();
  $("sol-si").focus();
}

function quitarSolicitud(id: string) {
  const i = cola.findIndex((s) => s.id === id);
  if (i < 0) return;
  cola.splice(i, 1);
  mostrarSolicitud();
}

function filaEntrante(s: Solicitud) {
  const titulo = t("h_entra", { d: s.de });
  const f = fila(`r${s.id}`, "entra", titulo, `${archivos(s.n)} · ${tamano(s.total)}`, s.de, s.ip);
  f.estado.textContent = t("empezando");
  f.carpeta = ajustes.carpeta;
  f.acciones.append(boton(t("cancelar"), () => invoke("cancelar_recepcion", { id: s.id })));
}

function responder(aceptar: boolean) {
  const s = cola[0];
  if (!s) return;
  invoke("responder", { id: s.id, aceptar });
  if (aceptar) filaEntrante(s);
  quitarSolicitud(s.id);
}

$("sol-si").onclick = () => responder(true);
$("sol-no").onclick = () => responder(false);
dialogo.oncancel = (e) => {
  e.preventDefault();
  responder(false);
};

function nuevaSolicitud(s: Solicitud) {
  if (s.aceptada) {
    if (!filas.has(`r${s.id}`)) filaEntrante(s);
    return;
  }
  if (cola.some((x) => x.id === s.id)) return;
  cola.push(s);
  if (cola.length === 1) mostrarSolicitud();
}
listen<Solicitud>("solicitud", ({ payload }) => nuevaSolicitud(payload));

// Android: contestada desde la notificación (Aceptar o Rechazar sin abrir la app).
listen<{ id: string; aceptar: boolean }>("respondida", ({ payload }) => {
  const s = cola.find((x) => x.id === payload.id);
  if (s && payload.aceptar) filaEntrante(s);
  quitarSolicitud(payload.id);
});

// Las que llegaron con la app en segundo plano y siguen sin contestar; y fuera las ya contestadas.
async function recogerPendientes() {
  const p = await invoke<Solicitud[]>("pendientes").catch(() => [] as Solicitud[]);
  for (const s of [...cola]) if (!p.some((x) => x.id === s.id)) quitarSolicitud(s.id);
  p.forEach(nuevaSolicitud);
}

// ---------- Me han enviado un texto ----------

const dTexto = $<HTMLDialogElement>("texto-recibido");
const textos: TextoRecibido[] = [];
function mostrarTexto() {
  const r = textos[0];
  if (!r) return;
  $("tr-titulo").textContent = t("te_envia_texto", { de: r.de });
  $("tr-texto").textContent = r.texto;
  $("tr-copiado").hidden = !r.copiado;
  $("tr-copiar").textContent = t("copiar");
  if (!dTexto.open) dTexto.showModal();
}
function siguienteTexto() {
  textos.shift();
  if (textos.length) mostrarTexto();
  else dTexto.close();
}
$("tr-cerrar").onclick = siguienteTexto;
$("tr-copiar").onclick = async () => {
  await invoke("copiar", { texto: textos[0]?.texto ?? "" });
  $("tr-copiar").textContent = t("copiado");
  setTimeout(siguienteTexto, 600);
};
listen<TextoRecibido>("texto", ({ payload }) => {
  textos.push(payload);
  if (textos.length === 1) mostrarTexto();
  ave.saltar();
  decir(t("voz_texto"));
});

// ---------- Historial ----------

const dHist = $<HTMLDialogElement>("historial");
$("ver-historial").onclick = async () => {
  const h = await invoke<Historial[]>("historial");
  const estados: Record<string, string> = { rechazado: t("h_rechazado"), error: t("h_error"), cancelado: t("h_cancelado") };
  $("hi-lista").replaceChildren(
    ...h.map((x) => {
      const li = el("li", `hi ${x.sentido}${x.estado === "hecho" ? "" : " mal"}`);
      const cuerpo = el("div");
      const titulo = x.sentido === "sale" ? t("h_sale", { d: x.dispositivo }) : t("h_entra", { d: x.dispositivo });
      const que = x.texto !== null ? `«${x.texto.slice(0, 80)}»` : `${archivos(x.archivos)} · ${tamano(x.bytes)}${x.nombres.length ? ` · ${x.nombres.join(", ")}` : ""}`;
      cuerpo.append(el("div", "titulo", titulo), el("div", "sub", que), el("div", "sub estado-h", `${fecha(x.fecha)} · ${x.estado === "hecho" ? t(x.sentido === "sale" ? "enviado" : "recibido") : (estados[x.estado] ?? x.estado)}`));
      const acc = el("div");
      if (x.texto !== null) {
        const texto = x.texto;
        acc.append(boton(t("copiar"), (b) => copiarCon(b, texto)));
      } else if (x.carpeta && x.estado === "hecho" && !esMovil()) {
        acc.append(boton(t("abrir_carpeta"), () => invoke("abrir", { ruta: x.carpeta })));
      }
      li.append(el("span", "sentido", x.sentido === "sale" ? "↑" : "↓"), cuerpo, acc);
      return li;
    }),
  );
  $("hi-vacio").hidden = h.length > 0;
  $("hi-borrar").hidden = h.length === 0;
  sinConfirmar();
  dHist.showModal();
};
$("hi-cerrar").onclick = () => dHist.close();
// No se puede deshacer: el primer clic avisa y el segundo borra.
let confirmarReloj = 0;
function sinConfirmar() {
  clearTimeout(confirmarReloj);
  confirmarReloj = 0;
  $("hi-borrar").textContent = t("borrar_historial");
}
$("hi-borrar").onclick = async () => {
  if (!confirmarReloj) {
    $("hi-borrar").textContent = t("borrar_seguro");
    confirmarReloj = window.setTimeout(sinConfirmar, 4000);
    return;
  }
  sinConfirmar();
  await invoke("borrar_historial");
  $("hi-lista").replaceChildren();
  $("hi-vacio").hidden = false;
  $("hi-borrar").hidden = true;
};

// ---------- Ajustes ----------

const dAj = $<HTMLDialogElement>("ajustes");

function pintarFavoritos() {
  $("aj-favoritos").replaceChildren(
    ...ajustes.favoritos.map((f) => {
      const li = el("li");
      const b = el("button", "quieto", t("quitar"));
      b.type = "button";
      b.onclick = async () => {
        ajustes = await invoke<Ajustes>("quitar_favorito", { huella: f.huella });
        pintarFavoritos();
      };
      li.append(el("span", "", f.alias), b);
      return li;
    }),
  );
  $("aj-sin-favoritos").hidden = ajustes.favoritos.length > 0;
}

$("ver-ajustes").onclick = async () => {
  $<HTMLSelectElement>("aj-tema").value = ajustes.tema;
  $<HTMLSelectElement>("aj-idioma").value = ajustes.idioma;
  document.querySelectorAll<HTMLInputElement>('input[name="recepcion"]').forEach((r) => (r.checked = r.value === ajustes.recepcion));
  $<HTMLInputElement>("aj-pin").value = ajustes.pin;
  $<HTMLInputElement>("aj-copiar").checked = ajustes.copiar_textos;
  $<HTMLInputElement>("aj-bandeja").checked = ajustes.bandeja;
  $<HTMLInputElement>("aj-localsend").checked = ajustes.localsend;
  $<HTMLInputElement>("aj-segundo").checked = ajustes.segundo_plano;
  pintarAhorro();
  $("aj-act-estado").textContent = "";
  pintarFavoritos();
  dAj.showModal();
  if (!esMovil()) {
    $<HTMLInputElement>("aj-inicio").checked = await invoke<boolean>("iniciar_con_sistema", { si: null }).catch(() => false);
  }
};
$("aj-cerrar").onclick = () => dAj.close();
$<HTMLSelectElement>("aj-tema").onchange = (e) => cambiar({ tema: (e.target as HTMLSelectElement).value });
$<HTMLSelectElement>("aj-idioma").onchange = (e) => cambiar({ idioma: (e.target as HTMLSelectElement).value });
document.querySelectorAll<HTMLInputElement>('input[name="recepcion"]').forEach((r) => {
  r.onchange = () => cambiar({ recepcion: r.value as Ajustes["recepcion"] });
});
$<HTMLInputElement>("aj-pin").onchange = (e) => cambiar({ pin: (e.target as HTMLInputElement).value });
$<HTMLInputElement>("aj-copiar").onchange = (e) => cambiar({ copiar_textos: (e.target as HTMLInputElement).checked });
$<HTMLInputElement>("aj-bandeja").onchange = (e) => cambiar({ bandeja: (e.target as HTMLInputElement).checked });
$<HTMLInputElement>("aj-localsend").onchange = (e) => cambiar({ localsend: (e.target as HTMLInputElement).checked });
$<HTMLInputElement>("aj-segundo").onchange = async (e) => {
  await cambiar({ segundo_plano: (e.target as HTMLInputElement).checked });
  pintarAhorro();
};
// Android: si el ahorro de batería puede dormir la app, se ofrece quitarlo.
async function pintarAhorro() {
  const sin = await invoke<boolean | null>("sin_ahorro").catch(() => null);
  $("aj-ahorro").hidden = sin !== false || !ajustes.segundo_plano;
}
$("aj-ahorro-btn").onclick = () => invoke("pedir_sin_ahorro");
$<HTMLInputElement>("aj-inicio").onchange = async (e) => {
  const c = e.target as HTMLInputElement;
  c.checked = await invoke<boolean>("iniciar_con_sistema", { si: c.checked }).catch(() => !c.checked);
};
$("aj-act").onclick = async () => {
  $("aj-act-estado").textContent = "…";
  try {
    const v = await buscarActualizacion(false);
    // Si la hay, se cierran los ajustes: el botón de actualizar está en la franja de la ventana.
    if (v) dAj.close();
    else $("aj-act-estado").textContent = t("aj_al_dia");
  } catch {
    $("aj-act-estado").textContent = t("act_sin_red");
  }
};
$("aj-salir").onclick = () => invoke("salir");

// ---------- Actualizaciones ----------

// Se busca al abrir la app, cada 6 horas mientras está abierta (también en la bandeja) y con el
// botón de los ajustes. En Windows y Linux se instala y reinicia; en Android se abre el instalador.
const CADA_ACT = 6 * 60 * 60 * 1000;
let ultimaBusqueda = 0;
let versionNueva: string | null = null;

function mostrarActualizacion(v: string) {
  versionNueva = v;
  $("act-texto").textContent = t("act_hay", { v });
  $("actualizacion").hidden = false;
}

/** Busca una versión nueva; si `discreta`, los errores (sin red…) no se enseñan. */
async function buscarActualizacion(discreta = true): Promise<string | null> {
  ultimaBusqueda = Date.now();
  try {
    const v = await invoke<string | null>("buscar_actualizacion");
    if (v) {
      const nueva = v !== versionNueva;
      mostrarActualizacion(v);
      // Si la ventana está escondida (bandeja, móvil en segundo plano), notificación del sistema.
      if (nueva) invoke("avisar_actualizacion", { version: v }).catch(() => {});
    }
    return v;
  } catch (err) {
    if (!discreta) throw err;
    return null;
  }
}

function programarActualizaciones() {
  setTimeout(() => buscarActualizacion(), 4000);
  setInterval(() => buscarActualizacion(), CADA_ACT);
  // Los temporizadores se paran con el móvil o el equipo dormidos: al volver, si toca, se busca.
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && Date.now() - ultimaBusqueda >= CADA_ACT) buscarActualizacion();
  });
}

listen<{ bytes: number; total: number }>("actualizando", ({ payload: p }) => {
  $("act-texto").textContent = p.total
    ? t("act_descargando", { p: `${Math.floor((p.bytes / p.total) * 100)} %` })
    : t("act_descargando", { p: tamano(p.bytes) });
});

$("act-si").onclick = async () => {
  const b = $<HTMLButtonElement>("act-si");
  b.disabled = true;
  try {
    await invoke("actualizar");
    // En Android se ha abierto el instalador del sistema; en escritorio la app ya se habría reiniciado.
    $("act-texto").textContent = t("act_instalador");
  } catch (err) {
    $("act-texto").textContent = String(err) === "permiso" ? t("act_permiso") : `${t("act_error")}: ${err}`;
  }
  b.disabled = false;
};

// ---------- Destino y avisos ----------

function pintarDestino() {
  const b = $<HTMLButtonElement>("destino");
  // En Android no se elige: siempre Descargas, y se dice con su nombre en vez de con la ruta.
  b.disabled = esMovil();
  b.textContent = ajustes.carpeta.replace(/^\/storage\/emulated\/0\/Download/, t("descargas"));
  b.title = b.disabled ? ajustes.carpeta : `${ajustes.carpeta}\n${t("cambiar_carpeta")}`;
  b.setAttribute("aria-label", `${t("se_guarda")} ${b.textContent}${b.disabled ? "" : `. ${t("cambiar_destino")}`}`);
}

$("destino").onclick = async () => {
  const c = await invoke<string | null>("elegir_destino");
  if (c) {
    ajustes.carpeta = c;
    pintarDestino();
  }
};
$("abrir").onclick = () => invoke("abrir");

let avisoTimer = 0;
function aviso(texto: string) {
  const p = $("pista");
  p.textContent = texto;
  p.hidden = false;
  p.classList.remove("sacude");
  void p.offsetWidth;
  p.classList.add("sacude");
  clearTimeout(avisoTimer);
  avisoTimer = window.setTimeout(() => (p.hidden = true), 5000);
}

// ---------- Arranque ----------

document.querySelectorAll("dialog").forEach((d) => d.addEventListener("close", () => humor()));

listen<Dispositivo[]>("dispositivos", ({ payload }) => {
  const nuevo = payload.some((d) => !vistos.has(d.id));
  dispositivos = payload;
  pintarDispositivos();
  if (nuevo && !ave.enVuelo()) ave.saltar();
});
listen<string[]>("anadir", ({ payload }) => anadir(payload));

const ini = await invoke<Inicio>("inicio");
ajustes = ini.ajustes;
equipo = ini.equipo;
dispositivos = ini.dispositivos;
if (!ini.escritorio) {
  document.body.classList.add("movil");
  $("consejo").dataset.t = "consejo_movil";
}
aplicarTema();
elegirIdioma(ajustes.idioma);
version = ini.version;
repintarTodo();
recuperarSalidas();
anadir(await invoke<string[]>("rutas_iniciales"));

// Android: lo compartido con GZ Drop desde otras apps, al abrirla y cada vez que vuelve delante.
async function recogerCompartidos() {
  const c = await invoke<{ rutas: string[]; texto: string | null }>("compartidos");
  if (c.texto) ponerTexto(c.texto);
  if (c.rutas.length) anadir(c.rutas);
}
if (!ini.escritorio) {
  recogerCompartidos();
  recogerPendientes();
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") return;
    recogerCompartidos();
    recogerPendientes();
    if (dAj.open) pintarAhorro();
  });
}

// Actualizaciones automáticas, en todos los sistemas (no en desarrollo).
if (!import.meta.env.DEV) programarActualizaciones();
