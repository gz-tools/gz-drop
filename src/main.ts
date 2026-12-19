import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { $, archivos, el, iconos, tamano, tiempo } from "./dom";

type Tipo = "escritorio" | "portatil" | "movil" | "tablet";
interface Dispositivo { id: string; alias: string; tipo: Tipo; ip: string; puerto: number; huella: string }
interface Inicio { yo: { id: string; alias: string; tipo: Tipo; equipo: string }; carpeta: string; dispositivos: Dispositivo[]; puerto: number }
interface Medida { ruta: string; nombre: string; carpeta: boolean; archivos: number; tamano: number }
interface EventoEnvio { id: number; destino: string; fase: string; bytes: number; total: number; mensaje: string | null }
interface EventoRecibo { id: number; fase: string; bytes: number; total: number; mensaje: string | null }
interface Solicitud { id: number; de: string; ip: string; n: number; total: number; archivos: { ruta: string; tamano: number }[] }

interface Fila {
  li: HTMLLIElement; estado: HTMLElement; barra: HTMLElement; acciones: HTMLElement;
  sentido: "sale" | "entra"; terminada: boolean;
  muestras: { t: number; b: number }[];
}

let equipo = "";
let dispositivos: Dispositivo[] = [];
const vistos = new Set<string>();
let salida: Medida[] = [];
const filas = new Map<string, Fila>();
const cola: Solicitud[] = [];

// ---------- Quién soy ----------

function pintarAlias(alias: string) {
  $("alias").textContent = alias;
}

$("alias").onclick = () => {
  const input = $<HTMLInputElement>("alias-input");
  input.value = $("alias").textContent ?? "";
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
  const alias = await invoke<string>("cambiar_alias", { alias: $<HTMLInputElement>("alias-input").value });
  pintarAlias(alias);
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
  salida = salida.concat(medidas);
  pintarSalida();
}

function pintarSalida() {
  const lista = $("lista");
  lista.replaceChildren(
    ...salida.map((m) => {
      const li = el("li");
      const ico = el("span", "ico");
      ico.innerHTML = m.carpeta ? iconos.carpeta : iconos.archivo;
      const nombre = el("span", "nombre", m.nombre);
      nombre.title = m.ruta;
      const tam = el("span", "tam", m.carpeta ? `${archivos(m.archivos)} · ${tamano(m.tamano)}` : tamano(m.tamano));
      const quitar = el("button", "quieto quitar", "Quitar");
      quitar.type = "button";
      quitar.onclick = () => {
        salida = salida.filter((x) => x !== m);
        pintarSalida();
      };
      li.append(ico, nombre, tam, quitar);
      return li;
    }),
  );
  const hay = salida.length > 0;
  $("zona-vacia").hidden = hay;
  $("vaciar").hidden = !hay;
  const n = salida.reduce((a, m) => a + m.archivos, 0);
  const b = salida.reduce((a, m) => a + m.tamano, 0);
  $("resumen").textContent = hay ? `${archivos(n)} · ${tamano(b)}. Elige a quién mandarlo.` : "";
  if (hay) $("pista").hidden = true;
  pintarDispositivos();
}

$("vaciar").onclick = () => {
  salida = [];
  pintarSalida();
};
$("mas-archivos").onclick = async () => anadir(await invoke<string[]>("elegir_archivos"));
$("mas-carpeta").onclick = async () => {
  const c = await invoke<string | null>("elegir_carpeta");
  if (c) anadir([c]);
};

getCurrentWebview().onDragDropEvent((e) => {
  const zona = $("zona");
  const p = e.payload;
  if (p.type === "enter" || p.type === "over") zona.classList.add("encima");
  else if (p.type === "leave") zona.classList.remove("encima");
  else if (p.type === "drop") {
    zona.classList.remove("encima");
    anadir(p.paths);
  }
});

// ---------- Cerca de ti ----------

const nombreTipo: Record<Tipo, string> = { escritorio: "Ordenador", portatil: "Portátil", movil: "Móvil", tablet: "Tablet" };

function pintarDispositivos() {
  const ul = $("dispositivos");
  ul.replaceChildren(
    ...dispositivos.map((d) => {
      const li = el("li");
      const b = el("button", "disp");
      b.type = "button";
      if (!salida.length) b.classList.add("sin-nada");
      if (!vistos.has(d.id)) b.classList.add("nuevo");
      const ico = el("span", "ico");
      ico.innerHTML = iconos[d.tipo] ?? iconos.escritorio;
      const textos = el("span");
      textos.append(el("div", "alias", d.alias), el("div", "detalle", `${nombreTipo[d.tipo] ?? "Dispositivo"} · ${d.ip}`));
      b.append(ico, textos, el("span", "enviar", "Enviar"));
      b.onclick = () => enviarA(d);
      li.append(b);
      return li;
    }),
  );
  dispositivos.forEach((d) => vistos.add(d.id));
  $("nadie").hidden = dispositivos.length > 0;
}

async function enviarA(d: Dispositivo) {
  if (!salida.length) {
    const pista = $("pista");
    pista.hidden = false;
    pista.classList.remove("sacude");
    void pista.offsetWidth;
    pista.classList.add("sacude");
    return;
  }
  const n = salida.reduce((a, m) => a + m.archivos, 0);
  const b = salida.reduce((a, m) => a + m.tamano, 0);
  try {
    const id = await invoke<number>("enviar", { dispositivo: d.id, rutas: salida.map((m) => m.ruta) });
    const f = fila(`s${id}`, "sale", `A ${d.alias}`, `${archivos(n)} · ${tamano(b)}`);
    f.estado.textContent = "Conectando…";
  } catch (err) {
    aviso(String(err));
  }
}

$<HTMLFormElement>("ip-form").onsubmit = async (e) => {
  e.preventDefault();
  const ip = $<HTMLInputElement>("ip").value.trim();
  if (!ip) return;
  const aviso = $("ip-aviso");
  try {
    await invoke("sondear", { ip });
    aviso.textContent = `Preguntando a ${ip}…`;
    setTimeout(() => {
      aviso.textContent = dispositivos.some((d) => d.ip === ip)
        ? "Encontrado."
        : "No contesta. Comprueba que tiene GZ Drop abierto y que estáis en la misma red.";
    }, 2500);
  } catch (err) {
    aviso.textContent = String(err);
  }
};

// ---------- Envíos y recepciones ----------

function fila(clave: string, sentido: "sale" | "entra", titulo: string, sub: string): Fila {
  const li = el("li", `fila ${sentido}`);
  const flecha = el("span", "sentido", sentido === "sale" ? "↑" : "↓");
  const cuerpo = el("div");
  const estado = el("div", "estado");
  const barra = el("i");
  const pista = el("div", "barra");
  pista.append(barra);
  cuerpo.append(el("div", "titulo", `${titulo} · ${sub}`), estado, pista);
  const acciones = el("div", "acciones");
  li.append(flecha, cuerpo, acciones);
  $("filas").prepend(li);
  $("transferencias").hidden = false;
  const f: Fila = { li, estado, barra, acciones, sentido, terminada: false, muestras: [] };
  filas.set(clave, f);
  if (sentido === "sale") {
    const cancelar = el("button", "quieto", "Cancelar");
    cancelar.type = "button";
    cancelar.onclick = () => invoke("cancelar", { id: Number(clave.slice(1)) });
    acciones.append(cancelar);
  }
  return f;
}

function progreso(f: Fila, bytes: number, total: number) {
  const ahora = performance.now();
  f.muestras.push({ t: ahora, b: bytes });
  while (f.muestras.length > 2 && ahora - f.muestras[0].t > 3000) f.muestras.shift();
  const a = f.muestras[0];
  const vel = ahora > a.t ? ((bytes - a.b) / (ahora - a.t)) * 1000 : 0;
  const pct = total ? Math.min(100, (bytes / total) * 100) : 0;
  f.barra.style.width = `${pct}%`;
  const partes = [`${tamano(bytes)} de ${tamano(total)}`];
  if (vel > 0) partes.push(`${tamano(vel)}/s`, `quedan ${tiempo((total - bytes) / vel)}`);
  f.estado.textContent = partes.join(" · ");
}

function terminar(f: Fila, texto: string, bien: boolean, abrir = false) {
  f.terminada = true;
  f.estado.textContent = texto;
  f.li.classList.toggle("hecha", bien);
  f.li.classList.toggle("mal", !bien);
  if (bien) f.barra.style.width = "100%";
  f.acciones.replaceChildren();
  if (abrir) {
    const b = el("button", "quieto", "Abrir carpeta");
    b.type = "button";
    b.onclick = () => invoke("abrir_destino");
    f.acciones.append(b);
  }
}

listen<EventoEnvio>("envio", ({ payload: e }) => {
  const f = filas.get(`s${e.id}`);
  if (!f || f.terminada) return;
  switch (e.fase) {
    case "conectando": f.estado.textContent = "Conectando…"; break;
    case "esperando": f.estado.textContent = "Esperando a que acepte…"; break;
    case "enviando": progreso(f, e.bytes, e.total); break;
    case "hecho": terminar(f, `Enviado · ${tamano(e.total)}`, true); break;
    case "rechazado": terminar(f, "Ha dicho que no", false); break;
    case "cancelado": terminar(f, "Cancelado", false); break;
    default: terminar(f, `No se pudo enviar: ${e.mensaje ?? "error desconocido"}`, false);
  }
});

listen<EventoRecibo>("recepcion", ({ payload: e }) => {
  if (e.fase === "caducado" || e.fase === "rechazado") quitarSolicitud(e.id);
  const f = filas.get(`r${e.id}`);
  if (!f || f.terminada) return;
  switch (e.fase) {
    case "recibiendo": progreso(f, e.bytes, e.total); break;
    case "hecho": terminar(f, `Recibido · ${tamano(e.total)}`, true, true); break;
    case "error": terminar(f, `Se cortó: ${e.mensaje ?? ""}. Si te lo reenvía, seguirá donde se quedó.`, false); break;
  }
});

$("limpiar").onclick = () => {
  for (const [k, f] of filas) {
    if (f.terminada) {
      f.li.remove();
      filas.delete(k);
    }
  }
  $("transferencias").hidden = filas.size === 0;
};

// ---------- Alguien quiere enviarme ----------

const dialogo = $<HTMLDialogElement>("solicitud");

function mostrarSolicitud() {
  const s = cola[0];
  if (!s) {
    if (dialogo.open) dialogo.close();
    return;
  }
  $("sol-titulo").textContent = `${s.de} quiere enviarte ${s.n === 1 ? "un archivo" : `${s.n.toLocaleString("es")} archivos`}`;
  $("sol-detalle").textContent = `${tamano(s.total)} en total · desde ${s.ip}`;
  const items = s.archivos.map((a) => {
    const li = el("li");
    li.append(el("span", "", a.ruta), el("span", "", tamano(a.tamano)));
    return li;
  });
  if (s.n > s.archivos.length) items.push(el("li", "flojo", `y ${(s.n - s.archivos.length).toLocaleString("es")} más`) as HTMLLIElement);
  $("sol-archivos").replaceChildren(...items);
  if (!dialogo.open) dialogo.showModal();
  $("sol-si").focus();
}

function quitarSolicitud(id: number) {
  const i = cola.findIndex((s) => s.id === id);
  if (i < 0) return;
  cola.splice(i, 1);
  mostrarSolicitud();
}

function responder(aceptar: boolean) {
  const s = cola[0];
  if (!s) return;
  invoke("responder", { id: s.id, aceptar });
  if (aceptar) {
    const f = fila(`r${s.id}`, "entra", `De ${s.de}`, `${archivos(s.n)} · ${tamano(s.total)}`);
    f.estado.textContent = "Empezando…";
  }
  quitarSolicitud(s.id);
}

$("sol-si").onclick = () => responder(true);
$("sol-no").onclick = () => responder(false);
dialogo.oncancel = (e) => {
  e.preventDefault();
  responder(false);
};

listen<Solicitud>("solicitud", ({ payload }) => {
  cola.push(payload);
  if (cola.length === 1) mostrarSolicitud();
});

// ---------- Destino y avisos ----------

function pintarDestino(c: string) {
  const b = $("destino");
  b.textContent = c;
  b.title = `${c}\nPulsa para cambiarla`;
}

$("destino").onclick = async () => {
  const c = await invoke<string | null>("elegir_destino");
  if (c) pintarDestino(c);
};
$("abrir").onclick = () => invoke("abrir_destino");

function aviso(texto: string) {
  const p = $("pista");
  p.textContent = texto;
  p.hidden = false;
  setTimeout(() => {
    p.hidden = true;
    p.textContent = "Primero elige qué enviar.";
  }, 5000);
}

// ---------- Arranque ----------

listen<Dispositivo[]>("dispositivos", ({ payload }) => {
  dispositivos = payload;
  pintarDispositivos();
});

const ini = await invoke<Inicio>("inicio");
equipo = ini.yo.equipo;
pintarAlias(ini.yo.alias);
pintarDestino(ini.carpeta);
dispositivos = ini.dispositivos;
pintarSalida();
