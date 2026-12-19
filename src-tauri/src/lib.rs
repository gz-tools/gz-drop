//! App de escritorio y Android de GZ Drop sobre el motor (`motor/`).
//!
//! El motor hace la red; aquí se guardan los ajustes, se traducen sus eventos
//! para la interfaz y se exponen las órdenes que usa `src/main.ts`.

use std::{
    collections::HashMap,
    fs,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use motor::{
    descubrimiento::{nombre_equipo, Anuncio, Descubrimiento, DispositivoCercano, TipoDispositivo},
    disco,
    emisor::{self, FaseEnvio, OpcionesEnvio},
    protocolo::{Rechazado, VERSION},
    receptor::{EventoRecepcion, Receptor},
    tls,
};
use serde::{Deserialize, Serialize};
use tauri::{async_runtime::JoinHandle, AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::oneshot;

const PUERTO: u16 = 53318;

#[derive(Serialize, Deserialize, Clone)]
struct Ajustes {
    id: String,
    alias: String,
    carpeta: PathBuf,
}

struct Estado {
    ajustes: Mutex<Ajustes>,
    ruta_ajustes: PathBuf,
    tipo: TipoDispositivo,
    desc: Arc<Descubrimiento>,
    receptor: Arc<Receptor>,
    solicitudes: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    envios: Mutex<HashMap<u64, JoinHandle<()>>>,
    siguiente: AtomicU64,
}

impl Estado {
    fn guardar(&self) {
        let a = self.ajustes.lock().unwrap().clone();
        if let Some(p) = self.ruta_ajustes.parent() {
            let _ = fs::create_dir_all(p);
        }
        if let Ok(d) = serde_json::to_vec_pretty(&a) {
            let _ = fs::write(&self.ruta_ajustes, d);
        }
    }
}

type Est<'a> = State<'a, Arc<Estado>>;

// ---------- Lo que ve la interfaz ----------

#[derive(Serialize)]
struct Yo {
    id: String,
    alias: String,
    tipo: TipoDispositivo,
    equipo: String,
}

#[derive(Serialize)]
struct Inicio {
    yo: Yo,
    carpeta: String,
    dispositivos: Vec<DispositivoCercano>,
    puerto: u16,
}

#[derive(Serialize, Clone)]
struct EventoEnvio {
    id: u64,
    destino: String,
    fase: &'static str,
    bytes: u64,
    total: u64,
    mensaje: Option<String>,
}

#[derive(Serialize, Clone)]
struct EventoRecibo {
    id: u64,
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
    id: u64,
    de: String,
    ip: String,
    n: usize,
    total: u64,
    /// Los primeros, para enseñarlos en el aviso.
    archivos: Vec<ArchivoUi>,
}

#[derive(Serialize)]
struct Medida {
    ruta: String,
    nombre: String,
    carpeta: bool,
    archivos: usize,
    tamano: u64,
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
    // 128 = sin batería, 255 = desconocido.
    let ok = unsafe { GetSystemPowerStatus(&mut s) } != 0;
    ok && s.BatteryFlag != 128 && s.BatteryFlag != 255
}

#[cfg(target_os = "linux")]
fn tiene_bateria() -> bool {
    fs::read_dir("/sys/class/power_supply")
        .map(|d| d.filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().starts_with("BAT")))
        .unwrap_or(false)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn tiene_bateria() -> bool {
    false
}

fn ajustes_iniciales(app: &AppHandle, ruta: &PathBuf) -> Ajustes {
    let guardados: Option<Ajustes> = fs::read(ruta).ok().and_then(|d| serde_json::from_slice(&d).ok());
    let mut a = guardados.unwrap_or_else(|| Ajustes {
        id: format!("{:016x}", rand::random::<u64>()),
        alias: nombre_equipo(),
        carpeta: app
            .path()
            .download_dir()
            .or_else(|_| app.path().home_dir())
            .unwrap_or_default()
            .join("GZ Drop"),
    });
    if a.alias.trim().is_empty() {
        a.alias = nombre_equipo();
    }
    a
}

// ---------- Órdenes ----------

#[tauri::command]
fn inicio(st: Est) -> Inicio {
    let a = st.ajustes.lock().unwrap().clone();
    Inicio {
        yo: Yo { id: a.id, alias: a.alias, tipo: st.tipo, equipo: nombre_equipo() },
        carpeta: a.carpeta.to_string_lossy().into_owned(),
        dispositivos: st.desc.dispositivos(),
        puerto: st.receptor.direccion().port(),
    }
}

/// Cambia el alias. Vacío vuelve al nombre del equipo.
#[tauri::command]
async fn cambiar_alias(st: Est<'_>, alias: String) -> Result<String, String> {
    let mut alias: String = alias.trim().chars().take(40).collect();
    if alias.is_empty() {
        alias = nombre_equipo();
    }
    st.ajustes.lock().unwrap().alias = alias.clone();
    st.guardar();
    let nuevo = alias.clone();
    st.desc.actualizar(move |a| a.alias = nuevo).await;
    Ok(alias)
}

#[tauri::command]
async fn elegir_destino(app: AppHandle, st: Est<'_>) -> Result<Option<String>, String> {
    let Some(p) = app.dialog().file().set_title("Dónde guardar lo que recibas").blocking_pick_folder() else {
        return Ok(None);
    };
    let p = p.into_path().map_err(|e| e.to_string())?;
    st.ajustes.lock().unwrap().carpeta = p.clone();
    st.receptor.cambiar_carpeta(p.clone());
    st.guardar();
    Ok(Some(p.to_string_lossy().into_owned()))
}

#[tauri::command]
fn abrir_destino(app: AppHandle, st: Est) -> Result<(), String> {
    let p = st.ajustes.lock().unwrap().carpeta.clone();
    fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    app.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
async fn elegir_archivos(app: AppHandle) -> Vec<String> {
    app.dialog()
        .file()
        .set_title("Qué enviar")
        .blocking_pick_files()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

#[tauri::command]
async fn elegir_carpeta(app: AppHandle) -> Option<String> {
    let p = app.dialog().file().set_title("Carpeta que enviar").blocking_pick_folder()?;
    p.into_path().ok().map(|p| p.to_string_lossy().into_owned())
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
fn enviar(app: AppHandle, st: Est, dispositivo: String, rutas: Vec<String>) -> Result<u64, String> {
    let d = st
        .desc
        .dispositivos()
        .into_iter()
        .find(|x| x.id == dispositivo)
        .ok_or("Ese dispositivo ya no está en la red")?;
    if rutas.is_empty() {
        return Err("No hay nada que enviar".into());
    }
    let id = st.siguiente.fetch_add(1, Ordering::Relaxed);
    let a = st.ajustes.lock().unwrap().clone();
    let destino_alias = d.alias.clone();

    let emitir = {
        let (app, destino) = (app.clone(), destino_alias.clone());
        move |fase: &'static str, bytes: u64, total: u64, mensaje: Option<String>| {
            let _ = app.emit("envio", EventoEnvio { id, destino: destino.clone(), fase, bytes, total, mensaje });
        }
    };

    let mut op = OpcionesEnvio::nuevas(d.direccion(), rutas.into_iter().map(PathBuf::from).collect(), a.id, a.alias);
    let e = emitir.clone();
    op.progreso = Some(Arc::new(move |f| match f {
        FaseEnvio::Esperando => e("esperando", 0, 0, None),
        FaseEnvio::Enviando { bytes, total } => e("enviando", bytes, total, None),
    }));

    emitir("conectando", 0, 0, None);
    let estado = st.inner().clone();
    let mut envios = st.envios.lock().unwrap();
    let tarea = tauri::async_runtime::spawn(async move {
        match emisor::enviar(op).await {
            Ok(inf) => emitir("hecho", inf.bytes_enviados, inf.bytes_enviados, None),
            Err(err) if err.is::<Rechazado>() => emitir("rechazado", 0, 0, None),
            Err(err) => emitir("error", 0, 0, Some(format!("{err:#}"))),
        }
        estado.envios.lock().unwrap().remove(&id);
    });
    envios.insert(id, tarea);
    Ok(id)
}

#[tauri::command]
fn cancelar(app: AppHandle, st: Est, id: u64) {
    if let Some(t) = st.envios.lock().unwrap().remove(&id) {
        t.abort();
        let _ = app.emit("envio", EventoEnvio { id, destino: String::new(), fase: "cancelado", bytes: 0, total: 0, mensaje: None });
    }
}

#[tauri::command]
fn responder(st: Est, id: u64, aceptar: bool) {
    if let Some(tx) = st.solicitudes.lock().unwrap().remove(&id) {
        let _ = tx.send(aceptar);
    }
}

/// Pregunta a una IP concreta, para redes donde el descubrimiento automático no llega.
#[tauri::command]
async fn sondear(st: Est<'_>, ip: String) -> Result<(), String> {
    let ip: IpAddr = ip.trim().parse().map_err(|_| "Esa IP no es válida".to_string())?;
    st.desc.sondear(ip).await.map_err(|e| e.to_string())
}

// ---------- Arranque ----------

fn atender_recepcion(app: AppHandle, estado: Arc<Estado>, mut eventos: tokio::sync::mpsc::UnboundedReceiver<EventoRecepcion>) {
    tauri::async_runtime::spawn(async move {
        let recibo = |id, fase, bytes, total, mensaje| EventoRecibo { id, fase, bytes, total, mensaje };
        while let Some(ev) = eventos.recv().await {
            match ev {
                EventoRecepcion::Solicitud(s) => {
                    let ui = SolicitudUi {
                        id: s.id,
                        de: s.de.clone(),
                        ip: s.ip.to_string(),
                        n: s.archivos.len(),
                        total: s.total,
                        archivos: s.archivos.iter().take(50).map(|a| ArchivoUi { ruta: a.ruta.clone(), tamano: a.tamano }).collect(),
                    };
                    estado.solicitudes.lock().unwrap().insert(s.id, s.responder);
                    let enfocada = app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false);
                    if !enfocada {
                        let cuerpo = if ui.n == 1 { "Quiere enviarte un archivo".to_string() } else { format!("Quiere enviarte {} archivos", ui.n) };
                        let _ = app.notification().builder().title(&ui.de).body(cuerpo).show();
                    }
                    let _ = app.emit("solicitud", ui);
                }
                EventoRecepcion::Progreso { id, bytes, total } => {
                    let _ = app.emit("recepcion", recibo(id, "recibiendo", bytes, total, None));
                }
                EventoRecepcion::Terminado { id, resultado } => {
                    let pendiente = estado.solicitudes.lock().unwrap().remove(&id).is_some();
                    let ev = match resultado {
                        Ok(r) => recibo(id, "hecho", r.bytes_recibidos, r.bytes_recibidos, None),
                        Err(_) if pendiente => recibo(id, "caducado", 0, 0, None),
                        Err(e) if e.contains("no aceptado") => recibo(id, "rechazado", 0, 0, None),
                        Err(e) => recibo(id, "error", 0, 0, Some(e)),
                    };
                    let _ = app.emit("recepcion", ev);
                }
            }
        }
    });
}

pub fn run() {
    let mut builder = tauri::Builder::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));
    }
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            tls::instalar_proveedor();
            let handle = app.handle().clone();
            let ruta_ajustes = app.path().app_config_dir()?.join("ajustes.json");
            let ajustes = ajustes_iniciales(&handle, &ruta_ajustes);
            let tipo = tipo_equipo();

            let carpeta = ajustes.carpeta.clone();
            let (receptor, eventos) = tauri::async_runtime::block_on(async {
                // Si el puerto está ocupado (otra copia en este equipo), uno libre: el anuncio lo dice.
                Receptor::nuevo(SocketAddr::from(([0, 0, 0, 0], PUERTO)), carpeta.clone())
                    .or_else(|_| Receptor::nuevo(SocketAddr::from(([0, 0, 0, 0], 0)), carpeta))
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

            let estado = Arc::new(Estado {
                ajustes: Mutex::new(ajustes),
                ruta_ajustes,
                tipo,
                desc: desc.clone(),
                receptor,
                solicitudes: Mutex::new(HashMap::new()),
                envios: Mutex::new(HashMap::new()),
                siguiente: AtomicU64::new(1),
            });
            estado.guardar();
            app.manage(estado.clone());

            let h = handle.clone();
            let mut cambios = desc.suscribir();
            tauri::async_runtime::spawn(async move {
                while cambios.changed().await.is_ok() {
                    let lista = cambios.borrow_and_update().clone();
                    let _ = h.emit("dispositivos", lista);
                }
            });
            atender_recepcion(handle, estado, eventos);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            inicio,
            cambiar_alias,
            elegir_destino,
            abrir_destino,
            elegir_archivos,
            elegir_carpeta,
            medir,
            enviar,
            cancelar,
            responder,
            sondear
        ])
        .run(tauri::generate_context!())
        .expect("no se pudo arrancar GZ Drop");
}
