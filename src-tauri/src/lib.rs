//! App de escritorio y Android de GZ Drop sobre el motor (`motor/`).
//!
//! El motor hace la red; aquí se guardan los ajustes y el historial, se traducen sus
//! eventos para la interfaz y se exponen las órdenes que usa `src/main.ts`.

#[cfg(target_os = "android")]
mod android;
mod datos;
mod enlace;
mod localsend;

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use datos::{Ajustes, EntradaHistorial, Favorito, ModoRecepcion};
use motor::{
    descubrimiento::{nombre_equipo, Anuncio, Descubrimiento, DispositivoCercano, TipoDispositivo},
    disco,
    emisor::{self, FaseEnvio, OpcionesEnvio},
    protocolo::{EntradaManifiesto, Rechazado, MOTIVO_PIN, VERSION},
    receptor::{EventoRecepcion, Receptor, Veredicto},
    tls::{self, Identidad},
};
use serde::{Deserialize, Serialize};
use tauri::{async_runtime::JoinHandle, AppHandle, Emitter, Manager, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
#[cfg(not(target_os = "android"))]
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::oneshot;

const PUERTO: u16 = 53318;

/// Un envío o recepción en curso, para apuntarlo en el historial al terminar.
struct EnCurso {
    sentido: &'static str,
    dispositivo: String,
    archivos: usize,
    bytes: u64,
    nombres: Vec<String>,
}

struct Estado {
    ajustes: Mutex<Ajustes>,
    ruta_ajustes: PathBuf,
    ruta_historial: PathBuf,
    historial: Mutex<Vec<EntradaHistorial>>,
    tipo: TipoDispositivo,
    identidad: Identidad,
    desc: Arc<Descubrimiento>,
    receptor: Arc<Receptor>,
    localsend: Mutex<Option<Arc<localsend::LocalSend>>>,
    solicitudes: Mutex<HashMap<String, oneshot::Sender<Veredicto>>>,
    /// Las mismas solicitudes, como se enseñan: si llegan con la app en segundo plano, la
    /// interfaz las pide al volver.
    pendientes: Mutex<HashMap<String, SolicitudUi>>,
    envios: Mutex<HashMap<u64, JoinHandle<()>>>,
    en_curso: Mutex<HashMap<String, EnCurso>>,
    siguiente: AtomicU64,
    enlace: tokio::sync::Mutex<Option<enlace::Enlace>>,
    /// Rutas con las que se abrió la app («Enviar con GZ Drop»), hasta que la interfaz las pida.
    iniciales: Mutex<Vec<String>>,
    /// IP buscadas a mano: se vuelven a preguntar cada poco para que no caduquen en las redes
    /// donde no llega la multidifusión (justo donde hace falta buscar por IP).
    sondeados: Mutex<Vec<IpAddr>>,
}

impl Estado {
    fn ajustes(&self) -> Ajustes {
        self.ajustes.lock().unwrap().clone()
    }

    fn guardar(&self) {
        datos::escribir(&self.ruta_ajustes, &self.ajustes());
    }

    fn localsend(&self) -> Option<Arc<localsend::LocalSend>> {
        self.localsend.lock().unwrap().clone()
    }

    fn apuntar(&self, clave: &str, estado: &str, carpeta: Option<String>, texto: Option<String>) {
        let Some(c) = self.en_curso.lock().unwrap().remove(clave) else { return };
        let e = EntradaHistorial {
            fecha: datos::ahora(),
            sentido: c.sentido.into(),
            dispositivo: c.dispositivo,
            archivos: c.archivos,
            bytes: c.bytes,
            estado: estado.into(),
            nombres: c.nombres,
            carpeta,
            texto,
        };
        let mut h = self.historial.lock().unwrap();
        h.insert(0, e);
        h.truncate(datos::MAX_HISTORIAL);
        datos::escribir(&self.ruta_historial, &*h);
    }

    /// Dispositivos de las dos redes (GZ Drop y LocalSend), favoritos primero.
    fn dispositivos(&self) -> Vec<DispositivoUi> {
        let a = self.ajustes();
        let mut lista: Vec<DispositivoUi> = self.desc.dispositivos().into_iter().map(|d| DispositivoUi::de_gz(d, &a)).collect();
        if let Some(ls) = self.localsend() {
            for d in ls.dispositivos() {
                // Si también tiene GZ Drop, mejor por GZ Drop.
                if lista.iter().any(|x| x.ip == d.ip.to_string()) {
                    continue;
                }
                lista.push(DispositivoUi {
                    favorito: a.es_favorito(Some(&d.huella)),
                    id: d.id(),
                    alias: d.alias,
                    tipo: d.tipo,
                    ip: d.ip.to_string(),
                    puerto: d.puerto,
                    huella: d.huella,
                    protocolo: "localsend",
                });
            }
        }
        lista.sort_by(|x, y| y.favorito.cmp(&x.favorito).then_with(|| x.alias.to_lowercase().cmp(&y.alias.to_lowercase())));
        lista
    }

    fn avisar_dispositivos(&self, app: &AppHandle) {
        let _ = app.emit("dispositivos", self.dispositivos());
    }
}

type Est<'a> = State<'a, Arc<Estado>>;

// ---------- Lo que ve la interfaz ----------

#[derive(Serialize, Clone)]
struct DispositivoUi {
    id: String,
    alias: String,
    tipo: TipoDispositivo,
    ip: String,
    puerto: u16,
    huella: String,
    /// "gzdrop" o "localsend".
    protocolo: &'static str,
    favorito: bool,
}

impl DispositivoUi {
    fn de_gz(d: DispositivoCercano, a: &Ajustes) -> Self {
        Self {
            favorito: a.es_favorito(Some(&d.huella)),
            id: d.id,
            alias: d.alias,
            tipo: d.tipo,
            ip: d.ip.to_string(),
            puerto: d.puerto,
            huella: d.huella,
            protocolo: "gzdrop",
        }
    }
}

#[derive(Serialize)]
struct Inicio {
    tipo: TipoDispositivo,
    equipo: String,
    ajustes: Ajustes,
    dispositivos: Vec<DispositivoUi>,
    escritorio: bool,
    version: String,
}

#[derive(Serialize, Clone)]
struct EventoEnvio {
    id: u64,
    fase: &'static str,
    bytes: u64,
    total: u64,
    mensaje: Option<String>,
}

#[derive(Serialize, Clone)]
struct EventoRecibo {
    id: String,
    fase: &'static str,
    bytes: u64,
    total: u64,
    mensaje: Option<String>,
}

#[derive(Serialize, Clone)]
struct ArchivoUi {
    ruta: String,
    tamano: u64,
}

#[derive(Serialize, Clone)]
struct SolicitudUi {
    id: String,
    de: String,
    ip: String,
    n: usize,
    total: u64,
    favorito: bool,
    /// Ya aceptada sin preguntar (recepción rápida): solo se avisa.
    aceptada: bool,
    /// Los primeros, para enseñarlos en el aviso.
    archivos: Vec<ArchivoUi>,
}

#[derive(Serialize, Clone)]
struct TextoUi {
    de: String,
    texto: String,
    copiado: bool,
}

#[derive(Serialize)]
struct Medida {
    ruta: String,
    nombre: String,
    carpeta: bool,
    archivos: usize,
    tamano: u64,
}

#[derive(Serialize)]
struct EnlaceUi {
    url: String,
    qr: String,
}

// ---------- Equipo ----------

fn tipo_equipo() -> TipoDispositivo {
    if cfg!(target_os = "android") {
        TipoDispositivo::Movil
    } else if tiene_bateria() {
        TipoDispositivo::Portatil
    } else {
        TipoDispositivo::Escritorio
    }
}

#[cfg(windows)]
fn tiene_bateria() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetSystemPowerStatus(&mut s) } != 0;
    // 128 = sin batería, 255 = desconocido.
    ok && s.BatteryFlag != 128 && s.BatteryFlag != 255
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn tiene_bateria() -> bool {
    std::fs::read_dir("/sys/class/power_supply")
        .map(|d| d.filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().starts_with("BAT")))
        .unwrap_or(false)
}

#[cfg(not(any(windows, all(target_os = "linux", not(target_os = "android")))))]
fn tiene_bateria() -> bool {
    false
}

/// Nombre del equipo; en Android, el modelo del teléfono.
fn nombre_dispositivo() -> String {
    #[cfg(target_os = "android")]
    {
        let prop = |k: &str| {
            std::process::Command::new("getprop")
                .arg(k)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(m) = prop("ro.product.model") {
            return m;
        }
    }
    nombre_equipo()
}

fn ajustes_iniciales(app: &AppHandle, ruta: &std::path::Path) -> Ajustes {
    let mut a: Ajustes = datos::leer(ruta).unwrap_or_default();
    if a.id.is_empty() {
        a.id = format!("{:016x}", rand::random::<u64>());
    }
    if a.alias.trim().is_empty() {
        a.alias = nombre_dispositivo();
    }
    if a.carpeta.as_os_str().is_empty() {
        a.carpeta = app.path().download_dir().or_else(|_| app.path().home_dir()).unwrap_or_default().join("GZ Drop");
    }
    // En Android, download_dir es la carpeta privada de la app (Android/data/…), que casi nadie
    // encuentra: mejor la carpeta pública de Descargas si se puede escribir en ella.
    #[cfg(target_os = "android")]
    if a.carpeta.to_string_lossy().contains("/Android/data/") {
        let publica = PathBuf::from("/storage/emulated/0/Download/GZ Drop");
        let prueba = publica.join(".gzdrop-prueba");
        if std::fs::create_dir_all(&publica).is_ok() && std::fs::write(&prueba, b"").is_ok() {
            let _ = std::fs::remove_file(&prueba);
            a.carpeta = publica;
        }
    }
    a
}

#[cfg(desktop)]
fn mostrar_ventana(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        #[cfg(desktop)]
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn ventana_delante(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
        .unwrap_or(false)
}

fn notificar(app: &AppHandle, titulo: &str, cuerpo: &str) {
    #[cfg(target_os = "android")]
    {
        let _ = app;
        if !android::delante() {
            android::aviso(titulo, cuerpo);
        }
    }
    #[cfg(not(target_os = "android"))]
    if !ventana_delante(app) {
        let _ = app.notification().builder().title(titulo).body(cuerpo).show();
    }
}

/// Android: lo que dice la notificación fija y cuánto se mantiene despierta la CPU durante una
/// transferencia (con la pantalla apagada, sin esto se para).
#[cfg(target_os = "android")]
fn en_segundo_plano(a: &Ajustes, titulo: &str, fase: &str, bytes: u64, total: u64) {
    match fase {
        "enviando" | "recibiendo" => android::progreso(titulo, bytes, total),
        "conectando" | "esperando" | "solicitud" => android::despertar(120_000),
        _ => {
            android::despertar(5_000);
            android::reposo(a.ingles(), &a.alias);
        }
    }
}

/// Rutas que existen entre los argumentos (las que pasa «Enviar con GZ Drop»).
fn rutas_de_argumentos(args: &[String]) -> Vec<String> {
    args.iter().skip(1).filter(|a| !a.starts_with("--") && std::path::Path::new(a).exists()).cloned().collect()
}

/// Android: arranca o para el servicio de recepción en segundo plano según los ajustes.
#[cfg(target_os = "android")]
fn servicio_android(a: &Ajustes) {
    android::servicio(a.segundo_plano, a.ingles(), &a.alias);
}

// ---------- Órdenes ----------

#[tauri::command]
fn inicio(app: AppHandle, st: Est) -> Inicio {
    Inicio {
        tipo: st.tipo,
        equipo: nombre_dispositivo(),
        ajustes: st.ajustes(),
        dispositivos: st.dispositivos(),
        escritorio: cfg!(desktop),
        version: app.package_info().version.to_string(),
    }
}

#[tauri::command]
fn rutas_iniciales(st: Est) -> Vec<String> {
    std::mem::take(&mut *st.iniciales.lock().unwrap())
}

/// Cambia el alias. Vacío vuelve al nombre del equipo.
#[tauri::command]
async fn cambiar_alias(st: Est<'_>, alias: String) -> Result<String, String> {
    let mut alias: String = alias.trim().chars().take(40).collect();
    if alias.is_empty() {
        alias = nombre_dispositivo();
    }
    st.ajustes.lock().unwrap().alias = alias.clone();
    st.guardar();
    let nuevo = alias.clone();
    st.desc.actualizar(move |a| a.alias = nuevo).await;
    #[cfg(target_os = "android")]
    servicio_android(&st.ajustes());
    if let Some(ls) = st.localsend() {
        ls.cambiar_alias(&alias);
    }
    Ok(alias)
}

#[derive(Deserialize)]
struct CambioAjustes {
    tema: Option<String>,
    idioma: Option<String>,
    recepcion: Option<ModoRecepcion>,
    pin: Option<String>,
    bandeja: Option<bool>,
    copiar_textos: Option<bool>,
    localsend: Option<bool>,
    segundo_plano: Option<bool>,
}

#[tauri::command]
fn cambiar_ajustes(app: AppHandle, st: Est, cambio: CambioAjustes) -> Ajustes {
    {
        let mut a = st.ajustes.lock().unwrap();
        if let Some(v) = cambio.tema.filter(|v| ["sistema", "claro", "oscuro"].contains(&v.as_str())) {
            a.tema = v;
        }
        if let Some(v) = cambio.idioma.filter(|v| ["auto", "es", "en"].contains(&v.as_str())) {
            a.idioma = v;
        }
        if let Some(v) = cambio.recepcion {
            a.recepcion = v;
        }
        if let Some(v) = cambio.pin {
            a.pin = v.trim().chars().take(32).collect();
        }
        if let Some(v) = cambio.bandeja {
            a.bandeja = v;
        }
        if let Some(v) = cambio.copiar_textos {
            a.copiar_textos = v;
        }
        if let Some(v) = cambio.localsend {
            a.localsend = v;
        }
        if let Some(v) = cambio.segundo_plano {
            a.segundo_plano = v;
        }
    }
    #[cfg(target_os = "android")]
    servicio_android(&st.ajustes());
    st.guardar();
    if let Some(ls) = st.localsend() {
        ls.activar(st.ajustes().localsend);
    }
    #[cfg(desktop)]
    bandeja::traducir(&app, st.ajustes().ingles());
    st.avisar_dispositivos(&app);
    st.ajustes()
}

#[tauri::command]
fn favorito(app: AppHandle, st: Est, id: String, si: bool) -> Result<(), String> {
    let d = st.dispositivos().into_iter().find(|d| d.id == id).ok_or("Ese dispositivo ya no está en la red")?;
    {
        let mut a = st.ajustes.lock().unwrap();
        a.favoritos.retain(|f| !f.huella.eq_ignore_ascii_case(&d.huella));
        if si {
            a.favoritos.push(Favorito { id: d.id, alias: d.alias, huella: d.huella });
        }
    }
    st.guardar();
    st.avisar_dispositivos(&app);
    Ok(())
}

#[tauri::command]
fn quitar_favorito(app: AppHandle, st: Est, huella: String) -> Ajustes {
    st.ajustes.lock().unwrap().favoritos.retain(|f| f.huella != huella);
    st.guardar();
    st.avisar_dispositivos(&app);
    st.ajustes()
}

#[tauri::command]
async fn iniciar_con_sistema(app: AppHandle, si: Option<bool>) -> Result<bool, String> {
    #[cfg(desktop)]
    {
        use tauri_plugin_autostart::ManagerExt;
        let m = app.autolaunch();
        match si {
            Some(true) => m.enable().map_err(|e| e.to_string())?,
            Some(false) => m.disable().map_err(|e| e.to_string())?,
            None => {}
        }
        m.is_enabled().map_err(|e| e.to_string())
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, si);
        Ok(false)
    }
}

#[tauri::command]
async fn elegir_destino(app: AppHandle, st: Est<'_>) -> Result<Option<String>, String> {
    let Some(p) = pedir_carpeta(&app) else {
        return Ok(None);
    };
    st.ajustes.lock().unwrap().carpeta = p.clone();
    st.receptor.cambiar_carpeta(p.clone());
    st.guardar();
    Ok(Some(p.to_string_lossy().into_owned()))
}

#[tauri::command]
fn abrir(app: AppHandle, st: Est, ruta: Option<String>) -> Result<(), String> {
    let p = ruta.map(PathBuf::from).unwrap_or_else(|| st.ajustes().carpeta);
    if !p.exists() {
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    }
    app.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
async fn elegir_archivos(app: AppHandle) -> Vec<String> {
    let elegidos = app.dialog().file().blocking_pick_files().unwrap_or_default();
    // En Android llegan direcciones content://: se copian a la caché para poder enviarlas.
    #[cfg(target_os = "android")]
    {
        let uris = elegidos.into_iter().map(|f| f.to_string()).collect();
        return android::copiar(&app, uris).await;
    }
    #[cfg(not(target_os = "android"))]
    elegidos
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Lo compartido con GZ Drop desde otra app de Android (archivos o un texto).
#[cfg(target_os = "android")]
#[tauri::command]
async fn compartidos(app: AppHandle) -> android::Compartido {
    android::compartidos(&app).await
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
async fn compartidos() -> serde_json::Value {
    serde_json::json!({ "rutas": [], "texto": null })
}

#[tauri::command]
async fn elegir_carpeta(app: AppHandle) -> Option<String> {
    pedir_carpeta(&app).map(|p| p.to_string_lossy().into_owned())
}

#[cfg(desktop)]
fn pedir_carpeta(app: &AppHandle) -> Option<PathBuf> {
    app.dialog().file().blocking_pick_folder()?.into_path().ok()
}

/// En Android no hay selector de carpetas: se recibe siempre en Descargas.
#[cfg(mobile)]
fn pedir_carpeta(_app: &AppHandle) -> Option<PathBuf> {
    None
}

/// Tamaño y número de archivos de cada ruta, para la lista de lo que se va a enviar.
#[tauri::command]
async fn medir(rutas: Vec<String>) -> Vec<Medida> {
    tauri::async_runtime::spawn_blocking(move || {
        rutas
            .into_iter()
            .filter_map(|r| {
                let p = PathBuf::from(&r);
                let lista = disco::recorrer(std::slice::from_ref(&p)).ok()?;
                Some(Medida {
                    nombre: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(r.clone()),
                    carpeta: p.is_dir(),
                    archivos: lista.len(),
                    tamano: lista.iter().map(|a| a.tamano).sum(),
                    ruta: r,
                })
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn enviar(
    app: AppHandle,
    st: Est<'_>,
    dispositivo: String,
    rutas: Vec<String>,
    texto: Option<String>,
    pin: Option<String>,
) -> Result<u64, String> {
    let d = st.dispositivos().into_iter().find(|x| x.id == dispositivo).ok_or("Ese dispositivo ya no está en la red")?;
    if rutas.is_empty() && texto.is_none() {
        return Err("No hay nada que enviar".into());
    }
    let id = st.siguiente.fetch_add(1, Ordering::Relaxed);
    let a = st.ajustes();
    let rutas: Vec<PathBuf> = rutas.into_iter().map(PathBuf::from).collect();

    // Para el historial.
    let (archivos, bytes, nombres) = if texto.is_some() {
        (0, 0, vec![])
    } else {
        let r2 = rutas.clone();
        let lista = tauri::async_runtime::spawn_blocking(move || disco::recorrer(&r2).unwrap_or_default())
            .await
            .unwrap_or_default();
        (lista.len(), lista.iter().map(|x| x.tamano).sum(), lista.iter().take(5).map(|x| x.relativa.clone()).collect())
    };
    let clave = format!("s{id}");
    st.en_curso
        .lock()
        .unwrap()
        .insert(clave.clone(), EnCurso { sentido: "sale", dispositivo: d.alias.clone(), archivos, bytes, nombres });

    let emitir = {
        let app = app.clone();
        #[cfg(target_os = "android")]
        let (aj, titulo) = (a.clone(), if a.ingles() { format!("Sending to {}", d.alias) } else { format!("Enviando a {}", d.alias) });
        move |fase: &'static str, bytes: u64, total: u64, mensaje: Option<String>| {
            #[cfg(target_os = "android")]
            en_segundo_plano(&aj, &titulo, fase, bytes, total);
            let _ = app.emit("envio", EventoEnvio { id, fase, bytes, total, mensaje });
        }
    };
    emitir("conectando", 0, 0, None);
    let estado = st.inner().clone();
    let texto_h = texto.clone();

    let tarea = if d.protocolo == "localsend" {
        let ls = st.localsend().ok_or("LocalSend está desactivado")?;
        let e = emitir.clone();
        tauri::async_runtime::spawn(async move {
            let progreso = move |b: u64, t: u64| e(if t == 0 { "esperando" } else { "enviando" }, b, t, None);
            let r = ls.enviar(&d.id, rutas, texto, pin, &a.alias, progreso).await;
            fin_envio(&estado, &clave, &emitir, r, texto_h);
            estado.envios.lock().unwrap().remove(&id);
        })
    } else {
        let ip: IpAddr = d.ip.parse().map_err(|_| "IP no válida")?;
        let mut op = OpcionesEnvio::nuevas(SocketAddr::new(ip, d.puerto), rutas, a.id, a.alias);
        op.huella = Some(d.huella.clone());
        op.identidad = Some(st.identidad.clone());
        op.texto = texto;
        op.pin = pin;
        let e = emitir.clone();
        op.progreso = Some(Arc::new(move |f| match f {
            FaseEnvio::Esperando => e("esperando", 0, 0, None),
            FaseEnvio::Enviando { bytes, total } => e("enviando", bytes, total, None),
        }));
        tauri::async_runtime::spawn(async move {
            let r = emisor::enviar(op).await.map(|inf| inf.bytes_enviados);
            fin_envio(&estado, &clave, &emitir, r, texto_h);
            estado.envios.lock().unwrap().remove(&id);
        })
    };
    st.envios.lock().unwrap().insert(id, tarea);
    Ok(id)
}

/// Final de un envío: evento para la interfaz y entrada en el historial.
fn fin_envio(
    estado: &Estado,
    clave: &str,
    emitir: &impl Fn(&'static str, u64, u64, Option<String>),
    r: anyhow::Result<u64>,
    texto: Option<String>,
) {
    match r {
        Ok(b) => {
            emitir("hecho", b, b, None);
            estado.apuntar(clave, "hecho", None, texto);
        }
        Err(err) => match err.downcast_ref::<Rechazado>() {
            Some(Rechazado(m)) if m == MOTIVO_PIN => {
                emitir("pin", 0, 0, None);
                estado.en_curso.lock().unwrap().remove(clave);
            }
            Some(_) => {
                emitir("rechazado", 0, 0, None);
                estado.apuntar(clave, "rechazado", None, texto);
            }
            None => {
                emitir("error", 0, 0, Some(format!("{err:#}")));
                estado.apuntar(clave, "error", None, texto);
            }
        },
    }
}

#[tauri::command]
fn cancelar(app: AppHandle, st: Est, id: u64) {
    let t = st.envios.lock().unwrap().remove(&id);
    if let Some(t) = t {
        t.abort();
        st.apuntar(&format!("s{id}"), "cancelado", None, None);
        #[cfg(target_os = "android")]
        en_segundo_plano(&st.ajustes(), "", "cancelado", 0, 0);
        let _ = app.emit("envio", EventoEnvio { id, fase: "cancelado", bytes: 0, total: 0, mensaje: None });
    }
}

#[tauri::command]
fn responder(st: Est, id: String, aceptar: bool) {
    responder_a(&st, &id, aceptar);
}

/// Tamaño para las notificaciones: «3,2 MB» (en inglés, «3.2 MB»).
fn tamano_legible(b: u64, ingles: bool) -> String {
    let (v, u) = match b {
        b if b >= 1 << 30 => (b as f64 / (1u64 << 30) as f64, "GB"),
        b if b >= 1 << 20 => (b as f64 / (1u64 << 20) as f64, "MB"),
        b if b >= 1 << 10 => (b as f64 / 1024.0, "KB"),
        b => return format!("{b} B"),
    };
    let s = format!("{v:.1} {u}");
    if ingles { s } else { s.replace('.', ",") }
}

/// Contesta a una solicitud pendiente. false si ya no lo estaba.
fn responder_a(st: &Estado, id: &str, aceptar: bool) -> bool {
    st.pendientes.lock().unwrap().remove(id);
    #[cfg(target_os = "android")]
    android::quitar_solicitud(id);
    let Some(tx) = st.solicitudes.lock().unwrap().remove(id) else { return false };
    let _ = tx.send(if aceptar { Veredicto::Aceptar } else { Veredicto::Rechazar });
    if !aceptar {
        st.apuntar(&format!("r{id}"), "rechazado", None, None);
    }
    true
}

/// Aceptar o Rechazar desde la notificación (Android): la interfaz se entera con "respondida".
#[cfg(target_os = "android")]
pub(crate) fn responder_desde_aviso(app: &AppHandle, id: &str, aceptar: bool) {
    let st = app.state::<Arc<Estado>>();
    if responder_a(&st, id, aceptar) {
        #[derive(Serialize, Clone)]
        struct Respondida<'a> {
            id: &'a str,
            aceptar: bool,
        }
        let _ = app.emit("respondida", Respondida { id, aceptar });
    }
}

/// Solicitudes sin contestar (llegaron con la app en segundo plano).
#[tauri::command]
fn pendientes(st: Est) -> Vec<SolicitudUi> {
    st.pendientes.lock().unwrap().values().cloned().collect()
}

/// Android: si el sistema dejará la app despierta (sin ahorro de batería). En escritorio, null.
#[tauri::command]
fn sin_ahorro() -> Option<bool> {
    #[cfg(target_os = "android")]
    return Some(android::sin_ahorro());
    #[cfg(not(target_os = "android"))]
    None
}

#[tauri::command]
fn pedir_sin_ahorro() {
    #[cfg(target_os = "android")]
    android::pedir_sin_ahorro();
}

/// Pregunta a una IP concreta, para redes donde el descubrimiento automático no llega.
#[tauri::command]
async fn sondear(st: Est<'_>, ip: String) -> Result<(), String> {
    let ip: IpAddr = ip.trim().parse().map_err(|_| "Esa IP no es válida".to_string())?;
    {
        let mut s = st.sondeados.lock().unwrap();
        if !s.contains(&ip) {
            s.push(ip);
        }
    }
    if let Some(ls) = st.localsend() {
        ls.sondear(ip).await;
    }
    st.desc.sondear(ip).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn copiar(app: AppHandle, texto: String) -> Result<(), String> {
    app.clipboard().write_text(texto).map_err(|e| e.to_string())
}

#[tauri::command]
fn portapapeles(app: AppHandle) -> Result<String, String> {
    app.clipboard().read_text().map_err(|_| "El portapapeles no tiene texto".to_string())
}

#[tauri::command]
fn historial(st: Est) -> Vec<EntradaHistorial> {
    st.historial.lock().unwrap().clone()
}

#[tauri::command]
fn borrar_historial(st: Est) {
    let mut h = st.historial.lock().unwrap();
    h.clear();
    datos::escribir(&st.ruta_historial, &*h);
}

#[tauri::command]
async fn compartir_enlace(app: AppHandle, st: Est<'_>, rutas: Vec<String>) -> Result<EnlaceUi, String> {
    let mut actual = st.enlace.lock().await;
    *actual = None;
    let h = app.clone();
    let e = enlace::compartir(rutas.into_iter().map(PathBuf::from).collect(), move |n| {
        let _ = h.emit("enlace", n);
    })
    .await
    .map_err(|e| format!("{e:#}"))?;
    let ui = EnlaceUi { url: e.url.clone(), qr: e.qr.clone() };
    *actual = Some(e);
    Ok(ui)
}

#[tauri::command]
async fn parar_enlace(st: Est<'_>) -> Result<(), String> {
    *st.enlace.lock().await = None;
    Ok(())
}

/// ¿Hay una versión nueva? Windows y Linux con el plugin de actualización; Android con su APK.
#[tauri::command]
async fn buscar_actualizacion(app: AppHandle) -> Result<Option<String>, String> {
    #[cfg(desktop)]
    {
        use tauri_plugin_updater::UpdaterExt;
        let u = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
        Ok(u.map(|u| u.version))
    }
    #[cfg(target_os = "android")]
    {
        android::buscar_actualizacion(&app).await
    }
    #[cfg(not(any(desktop, target_os = "android")))]
    {
        let _ = app;
        Ok(None)
    }
}

/// Progreso de la descarga de una actualización.
#[derive(Clone, Serialize)]
struct Actualizando {
    bytes: u64,
    total: u64,
}

/// Descarga e instala la versión nueva. En escritorio reinicia la app; en Android abre el
/// instalador del sistema (si falta el permiso de instalar apps, abre ese ajuste y da "permiso").
#[tauri::command]
async fn actualizar(app: AppHandle) -> Result<(), String> {
    let h = app.clone();
    let progreso = move |bytes: u64, total: u64| {
        let _ = h.emit("actualizando", Actualizando { bytes, total });
    };
    #[cfg(desktop)]
    {
        use tauri_plugin_updater::UpdaterExt;
        let u = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
        if let Some(u) = u {
            let mut hecho = 0u64;
            u.download_and_install(
                move |trozo, total| {
                    hecho += trozo as u64;
                    progreso(hecho, total.unwrap_or(0));
                },
                || {},
            )
            .await
            .map_err(|e| e.to_string())?;
            app.restart();
        }
        Ok(())
    }
    #[cfg(target_os = "android")]
    {
        android::actualizar(&app, progreso).await
    }
    #[cfg(not(any(desktop, target_os = "android")))]
    {
        let _ = (app, progreso);
        Ok(())
    }
}

/// Notificación de versión nueva, solo si la ventana no está delante (bandeja o segundo plano).
#[tauri::command]
fn avisar_actualizacion(app: AppHandle, st: Est, version: String) {
    let (titulo, cuerpo) = if st.ajustes().ingles() {
        (format!("GZ Drop {version} is available"), "Open GZ Drop to update.".to_string())
    } else {
        (format!("GZ Drop {version} ya está disponible"), "Abre GZ Drop para actualizar.".to_string())
    };
    notificar(&app, &titulo, &cuerpo);
}

#[tauri::command]
fn salir(app: AppHandle) {
    app.exit(0);
}

// ---------- Recepción ----------

/// Datos de una solicitud entrante, venga de GZ Drop o de LocalSend.
struct Entrante {
    de: String,
    huella: Option<String>,
    ip: IpAddr,
    archivos: Vec<EntradaManifiesto>,
    total: u64,
    pin: Option<String>,
    texto: Option<String>,
    responder: oneshot::Sender<Veredicto>,
}

/// Decide qué hacer con una solicitud (PIN, recepción rápida o preguntar) y avisa a la interfaz.
fn atender_solicitud(app: &AppHandle, estado: &Estado, id: String, s: Entrante) {
    let a = estado.ajustes();
    let ingles = a.ingles();
    #[cfg(target_os = "android")]
    en_segundo_plano(&a, "", "solicitud", 0, 0);
    if !a.pin.is_empty() && s.pin.as_deref() != Some(a.pin.as_str()) {
        let _ = s.responder.send(Veredicto::PinIncorrecto);
        return;
    }
    let favorito = a.es_favorito(s.huella.as_deref());

    // Un texto ya ha llegado entero con la solicitud: se acepta y se enseña.
    if let Some(texto) = s.texto {
        let _ = s.responder.send(Veredicto::Aceptar);
        let copiado = a.copiar_textos && app.clipboard().write_text(texto.clone()).is_ok();
        let clave = format!("r{id}");
        estado
            .en_curso
            .lock()
            .unwrap()
            .insert(clave.clone(), EnCurso { sentido: "entra", dispositivo: s.de.clone(), archivos: 0, bytes: 0, nombres: vec![] });
        estado.apuntar(&clave, "hecho", None, Some(texto.clone()));
        let cuerpo: String = texto.chars().take(120).collect();
        notificar(app, &s.de, &cuerpo);
        let _ = app.emit("texto", TextoUi { de: s.de, texto, copiado });
        return;
    }

    let aceptada = match a.recepcion {
        ModoRecepcion::Todos => true,
        ModoRecepcion::Favoritos => favorito,
        ModoRecepcion::Preguntar => false,
    };
    let ui = SolicitudUi {
        id: id.clone(),
        de: s.de.clone(),
        ip: s.ip.to_string(),
        n: s.archivos.len(),
        total: s.total,
        favorito,
        aceptada,
        archivos: s.archivos.iter().take(50).map(|x| ArchivoUi { ruta: x.ruta.clone(), tamano: x.tamano }).collect(),
    };
    estado.en_curso.lock().unwrap().insert(
        format!("r{id}"),
        EnCurso {
            sentido: "entra",
            dispositivo: s.de.clone(),
            archivos: s.archivos.len(),
            bytes: s.total,
            nombres: s.archivos.iter().take(5).map(|x| x.ruta.clone()).collect(),
        },
    );
    if aceptada {
        let _ = s.responder.send(Veredicto::Aceptar);
    } else {
        estado.solicitudes.lock().unwrap().insert(id.clone(), s.responder);
        estado.pendientes.lock().unwrap().insert(id.clone(), ui.clone());
        let cuerpo = match (ingles, ui.n) {
            (false, 1) => format!("Quiere enviarte un archivo ({})", tamano_legible(ui.total, ingles)),
            (false, n) => format!("Quiere enviarte {n} archivos ({})", tamano_legible(ui.total, ingles)),
            (true, 1) => format!("Wants to send you a file ({})", tamano_legible(ui.total, ingles)),
            (true, n) => format!("Wants to send you {n} files ({})", tamano_legible(ui.total, ingles)),
        };
        // En Android, con botones para contestar sin abrir la app.
        #[cfg(target_os = "android")]
        if !android::delante() {
            android::solicitud(&id, &ui.de, &cuerpo, ingles);
        }
        #[cfg(not(target_os = "android"))]
        notificar(app, &ui.de, &cuerpo);
    }
    let _ = app.emit("solicitud", ui);
}

fn progreso_recepcion(app: &AppHandle, estado: &Estado, id: String, bytes: u64, total: u64) {
    #[cfg(target_os = "android")]
    {
        let a = estado.ajustes();
        let de = estado.en_curso.lock().unwrap().get(&format!("r{id}")).map(|c| c.dispositivo.clone()).unwrap_or_default();
        let titulo = if a.ingles() { format!("Receiving from {de}") } else { format!("Recibiendo de {de}") };
        en_segundo_plano(&a, &titulo, "recibiendo", bytes, total);
    }
    let _ = estado;
    let _ = app.emit("recepcion", EventoRecibo { id, fase: "recibiendo", bytes, total, mensaje: None });
}

fn fin_recepcion(app: &AppHandle, estado: &Estado, id: String, resultado: Result<u64, String>) {
    let pendiente = estado.solicitudes.lock().unwrap().remove(&id).is_some();
    estado.pendientes.lock().unwrap().remove(&id);
    #[cfg(target_os = "android")]
    {
        if pendiente {
            android::quitar_solicitud(&id);
        }
        en_segundo_plano(&estado.ajustes(), "", "fin", 0, 0);
    }
    let clave = format!("r{id}");
    let Some(de) = estado.en_curso.lock().unwrap().get(&clave).map(|c| c.dispositivo.clone()) else {
        // Textos y rechazos ya apuntados.
        return;
    };
    let a = estado.ajustes();
    let ev = |fase, bytes, mensaje| EventoRecibo { id: id.clone(), fase, bytes, total: bytes, mensaje };
    let ev = match resultado {
        Ok(b) => {
            estado.apuntar(&clave, "hecho", Some(a.carpeta.to_string_lossy().into_owned()), None);
            notificar(app, &de, if a.ingles() { "Received" } else { "Recibido" });
            ev("hecho", b, None)
        }
        Err(_) if pendiente => {
            estado.apuntar(&clave, "rechazado", None, None);
            ev("caducado", 0, None)
        }
        Err(e) if e.contains(motor::protocolo::MOTIVO_RECHAZADO) => {
            estado.apuntar(&clave, "rechazado", None, None);
            ev("rechazado", 0, None)
        }
        Err(e) => {
            estado.apuntar(&clave, "error", None, None);
            ev("error", 0, Some(e))
        }
    };
    let _ = app.emit("recepcion", ev);
}

fn atender_recepcion(app: AppHandle, estado: Arc<Estado>, mut eventos: tokio::sync::mpsc::UnboundedReceiver<EventoRecepcion>) {
    tauri::async_runtime::spawn(async move {
        while let Some(ev) = eventos.recv().await {
            match ev {
                EventoRecepcion::Solicitud(s) => {
                    let e = Entrante {
                        de: s.de,
                        huella: s.huella,
                        ip: s.ip,
                        archivos: s.archivos,
                        total: s.total,
                        pin: s.pin,
                        texto: s.texto,
                        responder: s.responder,
                    };
                    atender_solicitud(&app, &estado, s.id.to_string(), e);
                }
                EventoRecepcion::Progreso { id, bytes, total } => progreso_recepcion(&app, &estado, id.to_string(), bytes, total),
                EventoRecepcion::Terminado { id, resultado } => {
                    fin_recepcion(&app, &estado, id.to_string(), resultado.map(|r| r.bytes_recibidos))
                }
            }
        }
    });
}

// ---------- Bandeja del sistema ----------

#[cfg(desktop)]
mod bandeja {
    use tauri::{
        menu::{Menu, MenuItem},
        tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
        AppHandle, Wry,
    };

    fn menu(app: &AppHandle, ingles: bool) -> tauri::Result<Menu<Wry>> {
        let (abrir, salir) = if ingles { ("Open GZ Drop", "Quit") } else { ("Abrir GZ Drop", "Salir") };
        Menu::with_items(
            app,
            &[&MenuItem::with_id(app, "abrir", abrir, true, None::<&str>)?, &MenuItem::with_id(app, "salir", salir, true, None::<&str>)?],
        )
    }

    pub fn crear(app: &AppHandle, ingles: bool) -> tauri::Result<()> {
        TrayIconBuilder::with_id("principal")
            .icon(app.default_window_icon().cloned().expect("sin icono"))
            .tooltip("GZ Drop")
            .menu(&menu(app, ingles)?)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, e| match e.id().as_ref() {
                "abrir" => super::mostrar_ventana(app),
                "salir" => app.exit(0),
                _ => {}
            })
            .on_tray_icon_event(|t, e| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                    super::mostrar_ventana(t.app_handle());
                }
            })
            .build(app)?;
        Ok(())
    }

    pub fn traducir(app: &AppHandle, ingles: bool) {
        if let (Some(t), Ok(m)) = (app.tray_by_id("principal"), menu(app, ingles)) {
            let _ = t.set_menu(Some(m));
        }
    }
}

// ---------- Arranque ----------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default();
    #[cfg(desktop)]
    {
        builder = builder
            .plugin(tauri_plugin_single_instance::init(|app, args, _| {
                mostrar_ventana(app);
                let rutas = rutas_de_argumentos(&args);
                if !rutas.is_empty() {
                    let _ = app.emit("anadir", rutas);
                }
            }))
            .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--minimizada"])))
            .plugin(tauri_plugin_updater::Builder::new().build());
    }
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            tls::instalar_proveedor();
            let handle = app.handle().clone();
            #[cfg(target_os = "android")]
            android::limpiar_cache(&handle);
            let config = app.path().app_config_dir()?;
            let ruta_ajustes = config.join("ajustes.json");
            let ruta_historial = config.join("historial.json");
            let ajustes = ajustes_iniciales(&handle, &ruta_ajustes);
            let identidad = tls::identidad_guardada(&config.join("identidad"))?;
            let tipo = tipo_equipo();

            let carpeta = ajustes.carpeta.clone();
            let (receptor, eventos) = tauri::async_runtime::block_on(async {
                // Si el puerto está ocupado (otra copia en este equipo), uno libre: el anuncio lo dice.
                Receptor::con_identidad(SocketAddr::from(([0, 0, 0, 0], PUERTO)), carpeta.clone(), &identidad)
                    .or_else(|_| Receptor::con_identidad(SocketAddr::from(([0, 0, 0, 0], 0)), carpeta, &identidad))
            })?;
            let anuncio = Anuncio {
                app: "gzdrop".into(),
                version: VERSION,
                id: ajustes.id.clone(),
                alias: ajustes.alias.clone(),
                tipo,
                puerto: receptor.direccion().port(),
                huella: receptor.huella.clone(),
                responder: false,
            };
            let desc = tauri::async_runtime::block_on(async { Descubrimiento::iniciar(anuncio) })?;
            tauri::async_runtime::spawn(receptor.clone().servir());

            let args: Vec<String> = std::env::args().collect();
            let minimizada = args.iter().any(|a| a == "--minimizada");
            let estado = Arc::new(Estado {
                historial: Mutex::new(datos::leer(&ruta_historial).unwrap_or_default()),
                ajustes: Mutex::new(ajustes),
                ruta_ajustes,
                ruta_historial,
                tipo,
                identidad,
                desc: desc.clone(),
                receptor,
                localsend: Mutex::new(None),
                solicitudes: Mutex::new(HashMap::new()),
                pendientes: Mutex::new(HashMap::new()),
                envios: Mutex::new(HashMap::new()),
                en_curso: Mutex::new(HashMap::new()),
                siguiente: AtomicU64::new(1),
                enlace: tokio::sync::Mutex::new(None),
                iniciales: Mutex::new(rutas_de_argumentos(&args)),
                sondeados: Mutex::new(Vec::new()),
            });
            estado.guardar();
            app.manage(estado.clone());
            #[cfg(target_os = "android")]
            {
                android::preparar(&handle);
                servicio_android(&estado.ajustes());
            }

            // LocalSend: su propio descubrimiento y servidor, en paralelo al de GZ Drop.
            {
                let (h, e) = (handle.clone(), estado.clone());
                tauri::async_runtime::spawn(async move {
                    match localsend::LocalSend::iniciar(h, e.clone()).await {
                        Ok(ls) => {
                            ls.activar(e.ajustes().localsend);
                            *e.localsend.lock().unwrap() = Some(ls);
                        }
                        Err(err) => eprintln!("LocalSend no disponible: {err:#}"),
                    }
                });
            }

            let (h, e) = (handle.clone(), estado.clone());
            let mut cambios = desc.suscribir();
            tauri::async_runtime::spawn(async move {
                while cambios.changed().await.is_ok() {
                    cambios.borrow_and_update();
                    e.avisar_dispositivos(&h);
                }
            });
            atender_recepcion(handle.clone(), estado.clone(), eventos);

            let e = estado.clone();
            tauri::async_runtime::spawn(async move {
                for vuelta in 1u64.. {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    let ips = e.sondeados.lock().unwrap().clone();
                    for ip in ips {
                        let _ = e.desc.sondear(ip).await;
                        // LocalSend caduca a los 30 s y su sondeo es una petición HTTPS: cada 15 s.
                        if vuelta % 3 == 0 {
                            if let Some(ls) = e.localsend() {
                                ls.sondear(ip).await;
                            }
                        }
                    }
                }
            });

            #[cfg(desktop)]
            {
                bandeja::crear(&handle, estado.ajustes().ingles())?;
                if minimizada {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                    }
                }
            }
            let _ = minimizada;
            Ok(())
        })
        .on_window_event(|w, e| {
            // Cerrar con la bandeja activada solo esconde la ventana: se sigue recibiendo.
            #[cfg(desktop)]
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                let estado = w.app_handle().state::<Arc<Estado>>();
                if estado.ajustes().bandeja {
                    api.prevent_close();
                    let _ = w.hide();
                }
            }
            let _ = (w, e);
        })
        .invoke_handler(tauri::generate_handler![
            inicio,
            rutas_iniciales,
            compartidos,
            cambiar_alias,
            cambiar_ajustes,
            favorito,
            quitar_favorito,
            iniciar_con_sistema,
            elegir_destino,
            abrir,
            elegir_archivos,
            elegir_carpeta,
            medir,
            enviar,
            cancelar,
            responder,
            pendientes,
            sin_ahorro,
            pedir_sin_ahorro,
            sondear,
            copiar,
            portapapeles,
            historial,
            borrar_historial,
            compartir_enlace,
            parar_enlace,
            buscar_actualizacion,
            actualizar,
            avisar_actualizacion,
            salir
        ])
        .build(tauri::generate_context!())
        .expect("no se pudo arrancar GZ Drop")
        .run(|app, evento| {
            #[cfg(target_os = "android")]
            match &evento {
                // Al quitar la app de recientes se cierra su ventana. Con la recepción en segundo
                // plano el proceso sigue (el servicio lo mantiene) y se sigue recibiendo.
                tauri::RunEvent::ExitRequested { code: None, api, .. } => {
                    if app.state::<Arc<Estado>>().ajustes().segundo_plano {
                        api.prevent_exit();
                    }
                }
                // Y al volver a abrirla, Android da una actividad nueva: se le pone la ventana.
                tauri::RunEvent::ActivityRequested { activity_id, .. } => {
                    if let Some(c) = app.config().app.windows.first() {
                        if let Ok(b) = tauri::WebviewWindowBuilder::from_config(app, c) {
                            if let Err(e) = b.activity_id(*activity_id).build() {
                                eprintln!("no se pudo abrir la ventana: {e}");
                            }
                        }
                    }
                }
                _ => {}
            }
            let _ = (app, evento);
        });
}
