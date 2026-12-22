//! Compatibilidad con LocalSend (protocolo v2), para enviar a quien ya lo tiene y recibir de él.
//!
//! - Descubrimiento: JSON por multicast en 224.0.0.167:53317; quien lo oye se registra
//!   con un POST a `/api/localsend/v2/register`.
//! - Envío: `prepare-upload` (pide permiso y da un token por archivo) y un `upload` por archivo.
//! - Todo va por HTTPS con certificado autofirmado; la huella es el SHA-256 del certificado.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::{body::Frame, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use motor::{
    descubrimiento::TipoDispositivo,
    disco::{self, nombre_libre, ruta_segura, FalloArchivo},
    protocolo::{EntradaManifiesto, Rechazado, MOTIVO_PIN, MOTIVO_RECHAZADO},
    receptor::Veredicto,
    tls,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use tauri::AppHandle;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream, UdpSocket},
    sync::oneshot,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_stream::StreamExt;

use crate::Estado;

const GRUPO: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const PUERTO: u16 = 53317;
const ANUNCIAR_CADA: Duration = Duration::from_secs(8);
const CADUCA: Duration = Duration::from_secs(30);
/// Una recepción que lleva este tiempo sin que llegue nada se da por cortada.
const ABANDONADA: Duration = Duration::from_secs(90);
const API: &str = "/api/localsend/v2";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct Info {
    alias: String,
    #[serde(default = "version_por_defecto")]
    version: String,
    #[serde(default)]
    device_model: Option<String>,
    #[serde(default)]
    device_type: Option<String>,
    fingerprint: String,
    #[serde(default = "puerto_por_defecto")]
    port: u16,
    #[serde(default = "protocolo_por_defecto")]
    protocol: String,
    #[serde(default)]
    download: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    announce: Option<bool>,
}

fn version_por_defecto() -> String {
    "2.0".into()
}
fn puerto_por_defecto() -> u16 {
    PUERTO
}
fn protocolo_por_defecto() -> String {
    "https".into()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct ArchivoLs {
    id: String,
    file_name: String,
    size: u64,
    #[serde(default)]
    file_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Preparar {
    info: Info,
    files: HashMap<String, ArchivoLs>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preparado {
    session_id: String,
    files: HashMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct DispositivoLs {
    pub alias: String,
    pub tipo: TipoDispositivo,
    pub ip: IpAddr,
    pub puerto: u16,
    pub huella: String,
    https: bool,
    visto: Instant,
}

impl DispositivoLs {
    pub fn id(&self) -> String {
        format!("ls-{}", self.huella)
    }
}

fn tipo_de(t: Option<&str>) -> TipoDispositivo {
    match t {
        Some("mobile") => TipoDispositivo::Movil,
        _ => TipoDispositivo::Escritorio,
    }
}

/// Un archivo de una recepción en curso.
struct Recibiendo {
    token: String,
    destino: PathBuf,
    tamano: u64,
    hecho: AtomicBool,
}

struct Sesion {
    id_ui: String,
    archivos: HashMap<String, Recibiendo>,
    bytes: Arc<AtomicU64>,
    total: u64,
    ultimo_aviso: Mutex<Instant>,
    cancelada: AtomicBool,
}

pub struct LocalSend {
    app: AppHandle,
    estado: Arc<Estado>,
    huella: String,
    puerto: u16,
    activo: AtomicBool,
    alias: Mutex<String>,
    dispositivos: Mutex<HashMap<String, DispositivoLs>>,
    sesiones: Mutex<HashMap<String, Arc<Sesion>>>,
    udp: UdpSocket,
    tls_cliente: TlsConnector,
    siguiente: AtomicU64,
}

impl LocalSend {
    pub async fn iniciar(app: AppHandle, estado: Arc<Estado>) -> Result<Arc<Self>> {
        let id = estado.identidad.clone();
        let huella = hex(&Sha256::digest(id.cert.as_ref()));

        // Servidor HTTPS. Si LocalSend ya usa el puerto en este equipo, otro: el anuncio lo dice.
        let escucha = match TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], PUERTO))).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?,
        };
        let puerto = escucha.local_addr()?.port();
        let mut servidor = rustls::ServerConfig::builder_with_provider(tls::proveedor())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![id.cert.clone()], id.clave.clone_key())?;
        servidor.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(servidor));

        let mut cliente = (*tls_aceptar_todo()?).clone();
        cliente.alpn_protocols = vec![b"http/1.1".to_vec()];
        let tls_cliente = TlsConnector::from(Arc::new(cliente));

        let ls = Arc::new(Self {
            alias: Mutex::new(estado.ajustes().alias),
            app,
            estado,
            huella,
            puerto,
            activo: AtomicBool::new(true),
            dispositivos: Mutex::new(HashMap::new()),
            sesiones: Mutex::new(HashMap::new()),
            udp: socket_multicast()?,
            tls_cliente,
            siguiente: AtomicU64::new(1),
        });

        let l = ls.clone();
        tokio::spawn(async move {
            while let Ok((s, origen)) = escucha.accept().await {
                let (l, acceptor) = (l.clone(), acceptor.clone());
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor.accept(s).await {
                        let servicio = hyper::service::service_fn(move |req| {
                            let l = l.clone();
                            async move { Ok::<_, std::convert::Infallible>(l.atender(req, origen.ip()).await) }
                        });
                        let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tls), servicio).await;
                    }
                });
            }
        });

        let l = ls.clone();
        tokio::spawn(async move { l.escuchar_udp().await });
        let l = ls.clone();
        tokio::spawn(async move {
            loop {
                if l.activo.load(Ordering::Relaxed) {
                    let _ = l.anunciar(true).await;
                }
                l.caducar();
                l.quitar_abandonadas();
                tokio::time::sleep(ANUNCIAR_CADA).await;
            }
        });
        Ok(ls)
    }

    pub fn activar(&self, si: bool) {
        self.activo.store(si, Ordering::Relaxed);
        if !si {
            self.dispositivos.lock().unwrap().clear();
        }
    }

    pub fn cambiar_alias(&self, alias: &str) {
        *self.alias.lock().unwrap() = alias.to_string();
    }

    pub fn dispositivos(&self) -> Vec<DispositivoLs> {
        if !self.activo.load(Ordering::Relaxed) {
            return vec![];
        }
        self.dispositivos.lock().unwrap().values().cloned().collect()
    }

    fn info(&self, announce: Option<bool>) -> Info {
        Info {
            alias: self.alias.lock().unwrap().clone(),
            version: "2.1".into(),
            device_model: Some("GZ Drop".into()),
            device_type: Some(if cfg!(target_os = "android") { "mobile" } else { "desktop" }.into()),
            fingerprint: self.huella.clone(),
            port: self.puerto,
            protocol: "https".into(),
            download: false,
            announce,
        }
    }

    fn visto(&self, info: Info, ip: IpAddr) {
        if info.fingerprint == self.huella || !self.activo.load(Ordering::Relaxed) {
            return;
        }
        let d = DispositivoLs {
            alias: info.alias,
            tipo: tipo_de(info.device_type.as_deref()),
            ip,
            puerto: info.port,
            huella: info.fingerprint.clone(),
            https: info.protocol != "http",
            visto: Instant::now(),
        };
        let nuevo = {
            let mut m = self.dispositivos.lock().unwrap();
            let cambio = m.get(&info.fingerprint).is_none_or(|v| v.alias != d.alias || v.ip != d.ip || v.puerto != d.puerto);
            m.insert(info.fingerprint, d);
            cambio
        };
        if nuevo {
            self.estado.avisar_dispositivos(&self.app);
        }
    }

    fn caducar(&self) {
        let quitados = {
            let mut m = self.dispositivos.lock().unwrap();
            let antes = m.len();
            m.retain(|_, d| d.visto.elapsed() < CADUCA);
            antes != m.len()
        };
        if quitados {
            self.estado.avisar_dispositivos(&self.app);
        }
    }

    /// Saca una sesión de la lista: sus subidas en marcha se cortan y las nuevas se rechazan.
    fn quitar_sesion(&self, cual: impl Fn(&str, &Sesion) -> bool) -> Option<Arc<Sesion>> {
        let mut m = self.sesiones.lock().unwrap();
        let clave = m.iter().find(|(k, s)| cual(k, s)).map(|(k, _)| k.clone())?;
        let s = m.remove(&clave)?;
        s.cancelada.store(true, Ordering::Relaxed);
        Some(s)
    }

    /// Deja de recibir (lo pide la interfaz).
    pub fn cancelar(&self, id_ui: &str) {
        self.quitar_sesion(|_, s| s.id_ui == id_ui);
    }

    /// Quien enviaba se fue sin avisar: sin esto la recepción seguiría «en curso» para siempre.
    fn quitar_abandonadas(&self) {
        while let Some(s) = self.quitar_sesion(|_, s| s.ultimo_aviso.lock().unwrap().elapsed() > ABANDONADA) {
            crate::fin_recepcion(&self.app, &self.estado, s.id_ui.clone(), Err("dejó de llegar".into()));
        }
    }

    async fn anunciar(&self, announce: bool) -> Result<()> {
        let datos = serde_json::to_vec(&self.info(Some(announce)))?;
        let destino = SocketAddr::V4(SocketAddrV4::new(GRUPO, PUERTO));
        for ip in interfaces() {
            let s = socket2::SockRef::from(&self.udp);
            if s.set_multicast_if_v4(&ip).is_ok() {
                let _ = self.udp.send_to(&datos, destino).await;
            }
        }
        Ok(())
    }

    async fn escuchar_udp(self: Arc<Self>) {
        let mut buf = vec![0u8; 64 << 10];
        loop {
            let Ok((n, origen)) = self.udp.recv_from(&mut buf).await else { continue };
            let Ok(info) = serde_json::from_slice::<Info>(&buf[..n]) else { continue };
            if info.fingerprint == self.huella || !self.activo.load(Ordering::Relaxed) {
                continue;
            }
            let pide_respuesta = info.announce.unwrap_or(false);
            let (ip, puerto, https) = (origen.ip(), info.port, info.protocol != "http");
            self.visto(info, ip);
            if pide_respuesta {
                // Contestar registrándose por HTTP; si falla, por multicast.
                let l = self.clone();
                tokio::spawn(async move {
                    let cuerpo = serde_json::to_vec(&l.info(None)).unwrap_or_default();
                    let ok = l.peticion(ip, puerto, https, Method::POST, &format!("{API}/register"), Cuerpo::Json(cuerpo)).await;
                    if ok.is_err() {
                        let _ = l.anunciar(false).await;
                    }
                });
            }
        }
    }

    pub async fn sondear(&self, ip: IpAddr) {
        // Un registro directo: si contesta, ya sabemos quién es.
        let cuerpo = serde_json::to_vec(&self.info(None)).unwrap_or_default();
        for https in [true, false] {
            if let Ok((StatusCode::OK, r)) =
                self.peticion(ip, PUERTO, https, Method::POST, &format!("{API}/register"), Cuerpo::Json(cuerpo.clone())).await
            {
                if let Ok(mut info) = serde_json::from_slice::<Info>(&r) {
                    info.port = PUERTO;
                    info.protocol = if https { "https" } else { "http" }.into();
                    self.visto(info, ip);
                }
                return;
            }
        }
    }

    // ---------- Cliente ----------

    async fn peticion(
        &self,
        ip: IpAddr,
        puerto: u16,
        https: bool,
        metodo: Method,
        ruta: &str,
        cuerpo: Cuerpo,
    ) -> Result<(StatusCode, Bytes)> {
        self.clon_cliente().peticion(ip, puerto, https, metodo, ruta, cuerpo).await
    }

    /// Envía archivos o un texto a un dispositivo con LocalSend.
    /// `progreso(bytes, total)`: con total 0 está esperando a que acepte.
    pub async fn enviar(
        &self,
        id: &str,
        rutas: Vec<PathBuf>,
        texto: Option<String>,
        pin: Option<String>,
        alias: &str,
        omitir: HashSet<String>,
        al_completar: impl Fn(Vec<String>) + Send + Sync + 'static,
        progreso: impl Fn(u64, u64) + Send + Sync + 'static,
    ) -> Result<u64> {
        let d = self.dispositivos().into_iter().find(|d| d.id() == id).context("Ese dispositivo ya no está en la red")?;
        // Lo que no se pueda leer no impide mandar lo demás: se dice al final.
        let (mut lista, mut ilegibles) = match &texto {
            Some(_) => (vec![], vec![]),
            None => tokio::task::spawn_blocking(move || disco::recorrer_lo_legible(&rutas)).await?,
        };
        lista.retain(|a| !omitir.contains(&a.relativa));
        ilegibles.retain(|r| !omitir.contains(r));
        if lista.is_empty() && texto.is_none() {
            return match ilegibles.pop() {
                Some(f) => Err(FalloArchivo(f).into()),
                None => Ok(0),
            };
        }
        let mut files = HashMap::new();
        if let Some(t) = &texto {
            files.insert(
                "0".to_string(),
                ArchivoLs {
                    id: "0".into(),
                    file_name: "mensaje.txt".into(),
                    size: t.len() as u64,
                    file_type: "text/plain".into(),
                    preview: Some(t.clone()),
                },
            );
        }
        for (i, a) in lista.iter().enumerate() {
            files.insert(
                i.to_string(),
                ArchivoLs {
                    id: i.to_string(),
                    file_name: a.relativa.clone(),
                    size: a.tamano,
                    file_type: "application/octet-stream".into(),
                    preview: None,
                },
            );
        }
        let mut info = self.info(None);
        info.alias = alias.to_string();
        let cuerpo = serde_json::to_vec(&Preparar { info, files })?;
        let ruta = match &pin {
            Some(p) => format!("{API}/prepare-upload?pin={}", pct(p)),
            None => format!("{API}/prepare-upload"),
        };
        progreso(0, 0);
        let (estado, r) = tokio::time::timeout(
            Duration::from_secs(150),
            self.peticion(d.ip, d.puerto, d.https, Method::POST, &ruta, Cuerpo::Json(cuerpo)),
        )
        .await
        .context("no contestó a tiempo")??;
        match estado.as_u16() {
            200 => {}
            204 => return Ok(0),
            401 => bail!(Rechazado(MOTIVO_PIN.into())),
            403 => bail!(Rechazado(MOTIVO_RECHAZADO.into())),
            409 => bail!("está recibiendo otra cosa; prueba en un momento"),
            c => bail!("LocalSend contestó {c}"),
        }
        let p: Preparado = serde_json::from_slice(&r).context("respuesta de LocalSend no válida")?;
        let total: u64 = p.files.keys().filter_map(|k| k.parse::<usize>().ok()).filter_map(|i| lista.get(i)).map(|a| a.tamano).sum();
        let enviados = Arc::new(AtomicU64::new(0));
        if texto.is_none() {
            al_completar(vec![]);
        }
        let al_completar = Arc::new(al_completar);
        let progreso = Arc::new(progreso);
        let ticker = {
            let (e, p) = (enviados.clone(), progreso.clone());
            tokio::spawn(async move {
                loop {
                    p(e.load(Ordering::Relaxed), total.max(1));
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            })
        };
        struct Parar(tokio::task::JoinHandle<()>);
        impl Drop for Parar {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _parar = Parar(ticker);

        // Hasta 4 archivos a la vez, como LocalSend.
        let cupo = Arc::new(tokio::sync::Semaphore::new(4));
        let mut tareas = tokio::task::JoinSet::new();
        for (fid, token) in p.files {
            let Some(a) = fid.parse::<usize>().ok().and_then(|i| lista.get(i)).cloned() else { continue };
            let ruta = format!("{API}/upload?sessionId={}&fileId={}&token={}", pct(&p.session_id), pct(&fid), pct(&token));
            let (cupo, enviados, al_completar) = (cupo.clone(), enviados.clone(), al_completar.clone());
            let (ip, puerto, https) = (d.ip, d.puerto, d.https);
            let yo = self.clon_cliente();
            tareas.spawn(async move {
                let _p = cupo.acquire_owned().await?;
                let (e, _) = yo.peticion(ip, puerto, https, Method::POST, &ruta, Cuerpo::Archivo(a.ruta.clone(), a.tamano, enviados)).await?;
                anyhow::ensure!(e == StatusCode::OK, "LocalSend no aceptó {} ({e})", a.relativa);
                al_completar(vec![a.relativa]);
                anyhow::Ok(())
            });
        }
        while let Some(r) = tareas.join_next().await {
            if let Err(e) = r? {
                let ruta = format!("{API}/cancel?sessionId={}", pct(&p.session_id));
                let _ = self.peticion(d.ip, d.puerto, d.https, Method::POST, &ruta, Cuerpo::Json(vec![])).await;
                return Err(e);
            }
        }
        progreso(total, total.max(1));
        match ilegibles.pop() {
            Some(f) => Err(FalloArchivo(f).into()),
            None => Ok(total),
        }
    }

    /// Lo justo para hacer peticiones desde otra tarea.
    fn clon_cliente(&self) -> Cliente {
        Cliente { tls: self.tls_cliente.clone() }
    }

    // ---------- Servidor ----------

    async fn atender(self: &Arc<Self>, req: Request<hyper::body::Incoming>, ip: IpAddr) -> Response<Full<Bytes>> {
        let ruta = req.uri().path().to_string();
        let consulta = parametros(req.uri().query().unwrap_or(""));
        let r = match (req.method().clone(), ruta.as_str()) {
            (_, p) if !self.activo.load(Ordering::Relaxed) && p.starts_with(API) => Err(StatusCode::FORBIDDEN),
            (Method::GET, p) if p == format!("{API}/info") => Ok(json(&self.info(None))),
            (Method::POST, p) if p == format!("{API}/register") => match leer_json::<Info>(req).await {
                Some(info) => {
                    self.visto(info, ip);
                    Ok(json(&self.info(None)))
                }
                None => Err(StatusCode::BAD_REQUEST),
            },
            (Method::POST, p) if p == format!("{API}/prepare-upload") => self.preparar(req, ip, consulta).await,
            (Method::POST, p) if p == format!("{API}/upload") => self.subir(req, consulta).await,
            (Method::POST, p) if p == format!("{API}/cancel") => {
                if let Some(s) = consulta.get("sessionId").and_then(|id| self.quitar_sesion(|k, _| k == id)) {
                    crate::fin_recepcion(&self.app, &self.estado, s.id_ui.clone(), Err("cancelado por quien envía".into()));
                }
                Ok(vacio(StatusCode::OK))
            }
            _ => Err(StatusCode::NOT_FOUND),
        };
        r.unwrap_or_else(vacio)
    }

    async fn preparar(
        self: &Arc<Self>,
        req: Request<hyper::body::Incoming>,
        ip: IpAddr,
        consulta: HashMap<String, String>,
    ) -> Result<Response<Full<Bytes>>, StatusCode> {
        let p: Preparar = leer_json(req).await.ok_or(StatusCode::BAD_REQUEST)?;
        if self.sesiones.lock().unwrap().len() >= 4 {
            return Err(StatusCode::CONFLICT);
        }
        // Un texto: un solo archivo text/plain con vista previa.
        let texto = (p.files.len() == 1)
            .then(|| p.files.values().next().unwrap())
            .filter(|a| a.file_type.starts_with("text/") && a.preview.is_some())
            .and_then(|a| a.preview.clone());

        let carpeta = self.estado.ajustes().carpeta;
        let mut archivos = Vec::new();
        let mut recibiendo = HashMap::new();
        if texto.is_none() {
            for a in p.files.values() {
                let destino = ruta_segura(&carpeta, &a.file_name.replace('\\', "/")).map_err(|_| StatusCode::BAD_REQUEST)?;
                archivos.push(EntradaManifiesto { ruta: a.file_name.clone(), tamano: a.size });
                recibiendo.insert(
                    a.id.clone(),
                    Recibiendo { token: format!("{:016x}", rand::random::<u64>()), destino, tamano: a.size, hecho: AtomicBool::new(false) },
                );
            }
        }
        let total = archivos.iter().map(|a| a.tamano).sum();
        let id_ui = format!("ls{}", self.siguiente.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        let entrante = crate::Entrante {
            de: p.info.alias.clone(),
            huella: Some(p.info.fingerprint.clone()),
            ip,
            archivos,
            total,
            pin: consulta.get("pin").cloned(),
            texto: texto.clone(),
            responder: tx,
        };
        self.visto(p.info, ip);
        crate::atender_solicitud(&self.app, &self.estado, id_ui.clone(), entrante);
        let veredicto = tokio::time::timeout(Duration::from_secs(120), rx).await.ok().and_then(|r| r.ok());
        match veredicto {
            Some(Veredicto::Aceptar) => {}
            Some(Veredicto::PinIncorrecto) => return Err(StatusCode::UNAUTHORIZED),
            _ => {
                crate::fin_recepcion(&self.app, &self.estado, id_ui, Err(MOTIVO_RECHAZADO.into()));
                return Err(StatusCode::FORBIDDEN);
            }
        }
        if texto.is_some() || recibiendo.is_empty() {
            return Ok(vacio(StatusCode::NO_CONTENT));
        }
        let sesion_id = format!("{:016x}{:016x}", rand::random::<u64>(), rand::random::<u64>());
        let tokens = recibiendo.iter().map(|(k, v)| (k.clone(), v.token.clone())).collect();
        self.sesiones.lock().unwrap().insert(
            sesion_id.clone(),
            Arc::new(Sesion {
                id_ui,
                archivos: recibiendo,
                bytes: Arc::new(AtomicU64::new(0)),
                total,
                ultimo_aviso: Mutex::new(Instant::now()),
                cancelada: AtomicBool::new(false),
            }),
        );
        Ok(json(&Preparado { session_id: sesion_id, files: tokens }))
    }

    async fn subir(
        self: &Arc<Self>,
        req: Request<hyper::body::Incoming>,
        consulta: HashMap<String, String>,
    ) -> Result<Response<Full<Bytes>>, StatusCode> {
        let (sid, fid, token) = (
            consulta.get("sessionId").ok_or(StatusCode::BAD_REQUEST)?,
            consulta.get("fileId").ok_or(StatusCode::BAD_REQUEST)?,
            consulta.get("token").ok_or(StatusCode::BAD_REQUEST)?,
        );
        let sesion = self.sesiones.lock().unwrap().get(sid).cloned().ok_or(StatusCode::FORBIDDEN)?;
        let a = sesion.archivos.get(fid).ok_or(StatusCode::FORBIDDEN)?;
        if &a.token != token || a.hecho.swap(true, Ordering::Relaxed) {
            return Err(StatusCode::FORBIDDEN);
        }
        // Nunca se sobrescribe: si ya existe, «nombre (1)».
        let destino = if a.destino.exists() { nombre_libre(&a.destino) } else { a.destino.clone() };
        let parcial = disco::con_sufijo(&destino, ".gzpart");
        if let Some(p) = destino.parent() {
            tokio::fs::create_dir_all(p).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        }
        let r: Result<u64> = async {
            let mut f = tokio::io::BufWriter::with_capacity(1 << 20, tokio::fs::File::create(&parcial).await?);
            let mut cuerpo = req.into_body();
            let mut n = 0u64;
            while let Some(frame) = cuerpo.frame().await {
                anyhow::ensure!(!sesion.cancelada.load(Ordering::Relaxed), "recepción cancelada");
                if let Ok(datos) = frame?.into_data() {
                    f.write_all(&datos).await?;
                    n += datos.len() as u64;
                    sesion.bytes.fetch_add(datos.len() as u64, Ordering::Relaxed);
                    self.avisar_progreso(&sesion);
                }
            }
            f.flush().await?;
            drop(f);
            anyhow::ensure!(n == a.tamano, "llegaron {n} de {} bytes", a.tamano);
            tokio::fs::rename(&parcial, &destino).await?;
            Ok(n)
        }
        .await;
        if r.is_err() {
            let _ = tokio::fs::remove_file(&parcial).await;
            a.hecho.store(false, Ordering::Relaxed);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }

        // ¿Era el último?
        let terminado = {
            let mut s = self.sesiones.lock().unwrap();
            let fin = s.get(sid).is_some_and(|x| x.archivos.values().all(|a| a.hecho.load(Ordering::Relaxed)));
            if fin {
                s.remove(sid)
            } else {
                None
            }
        };
        if let Some(s) = terminado {
            crate::fin_recepcion(&self.app, &self.estado, s.id_ui.clone(), Ok(s.total));
        }
        Ok(vacio(StatusCode::OK))
    }

    fn avisar_progreso(&self, s: &Sesion) {
        let mut u = s.ultimo_aviso.lock().unwrap();
        if u.elapsed() >= Duration::from_millis(200) {
            *u = Instant::now();
            crate::progreso_recepcion(&self.app, &self.estado, s.id_ui.clone(), s.bytes.load(Ordering::Relaxed), s.total);
        }
    }
}

enum Cuerpo {
    Json(Vec<u8>),
    Archivo(PathBuf, u64, Arc<AtomicU64>),
}

struct Cliente {
    tls: TlsConnector,
}

impl Cliente {
    async fn peticion(
        &self,
        ip: IpAddr,
        puerto: u16,
        https: bool,
        metodo: Method,
        ruta: &str,
        cuerpo: Cuerpo,
    ) -> Result<(StatusCode, Bytes)> {
        let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((ip, puerto)))
            .await
            .context("no se pudo conectar")?
            .context("no se pudo conectar")?;
        tcp.set_nodelay(true)?;
        let (largo, tipo) = match &cuerpo {
            Cuerpo::Json(v) => (v.len() as u64, "application/json"),
            Cuerpo::Archivo(_, n, _) => (*n, "application/octet-stream"),
        };
        let body: BoxBody<Bytes, std::io::Error> = match cuerpo {
            Cuerpo::Json(v) => Full::new(Bytes::from(v)).map_err(|e| match e {}).boxed(),
            Cuerpo::Archivo(archivo, _, contador) => {
                let f = tokio::fs::File::open(&archivo).await?;
                let flujo = tokio_util::io::ReaderStream::with_capacity(f, 256 << 10).map(move |r| {
                    r.inspect(|b| {
                        contador.fetch_add(b.len() as u64, Ordering::Relaxed);
                    })
                    .map(Frame::data)
                });
                StreamBody::new(flujo).boxed()
            }
        };
        let req = Request::builder()
            .method(metodo)
            .uri(ruta)
            .header(hyper::header::HOST, format!("{ip}:{puerto}"))
            .header(hyper::header::CONTENT_TYPE, tipo)
            .header(hyper::header::CONTENT_LENGTH, largo)
            .body(body)?;
        macro_rules! enviar {
            ($io:expr) => {{
                let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new($io)).await?;
                tokio::spawn(conn);
                let res = tx.send_request(req).await?;
                let estado = res.status();
                let datos = res.into_body().collect().await?.to_bytes();
                Ok((estado, datos))
            }};
        }
        if https {
            let nombre = rustls::pki_types::ServerName::try_from("localsend").unwrap();
            let tls = self.tls.connect(nombre, tcp).await?;
            enviar!(tls)
        } else {
            enviar!(tcp)
        }
    }
}

/// Cliente TLS que acepta cualquier certificado, como hace LocalSend: la identidad la da la
/// huella anunciada, no una autoridad.
fn tls_aceptar_todo() -> Result<Arc<rustls::ClientConfig>> {
    Ok(Arc::new(tls::config_cliente_tcp(None)?))
}

fn socket_multicast() -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    let _ = s.set_reuse_port(true);
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from(([0, 0, 0, 0], PUERTO)).into())?;
    s.set_multicast_loop_v4(true)?;
    s.set_multicast_ttl_v4(1)?;
    for ip in interfaces() {
        let _ = s.join_multicast_v4(&GRUPO, &ip);
    }
    Ok(UdpSocket::from_std(s.into())?)
}

fn interfaces() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .map(|l| {
            l.into_iter()
                .filter_map(|i| match i.ip() {
                    IpAddr::V4(v) if !v.is_loopback() && !v.is_link_local() => Some(v),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn leer_json<T: serde::de::DeserializeOwned>(req: Request<hyper::body::Incoming>) -> Option<T> {
    let cuerpo = http_body_util::Limited::new(req.into_body(), 32 << 20).collect().await.ok()?.to_bytes();
    serde_json::from_slice(&cuerpo).ok()
}

fn json<T: Serialize>(v: &T) -> Response<Full<Bytes>> {
    Response::builder()
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(v).unwrap_or_default())))
        .unwrap()
}

fn vacio(c: StatusCode) -> Response<Full<Bytes>> {
    Response::builder().status(c).body(Full::new(Bytes::new())).unwrap()
}

fn parametros(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (desescapar(k), desescapar(v)))
        .collect()
}

fn desescapar(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
