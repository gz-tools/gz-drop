use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
};

use crate::{
    disco::{self, con_sufijo, nombre_libre, ruta_segura},
    protocolo::*,
    tls::{self, Identidad},
};

/// Cada cuántos bloques nuevos se guarda el estado de reanudación de un archivo.
const GUARDAR_CADA: u32 = 32;
/// Bloques que se pueden estar escribiendo en disco a la vez.
const ESCRITURAS_EN_VUELO: usize = 32;

struct EstadoArchivo {
    destino: PathBuf,
    parcial: PathBuf,
    estado: PathBuf,
    tamano: u64,
    hechos: Vec<bool>,
    pendientes: u32,
    sin_guardar: u32,
    archivo: Option<Arc<File>>,
    completo: bool,
    /// Hay un `.gzpart.estado` en disco que borrar al terminar.
    estado_en_disco: bool,
}

impl EstadoArchivo {
    fn guardar(&mut self) -> Result<()> {
        if self.completo || self.sin_guardar == 0 {
            return Ok(());
        }
        let indices: Vec<u32> = (0..self.hechos.len() as u32).filter(|&i| self.hechos[i as usize]).collect();
        fs::write(&self.estado, serde_json::to_vec(&indices)?)?;
        self.sin_guardar = 0;
        self.estado_en_disco = true;
        Ok(())
    }

    fn lista_hechos(&self) -> Vec<u32> {
        (0..self.hechos.len() as u32).filter(|&i| self.hechos[i as usize]).collect()
    }

    fn por_recibir(&self) -> u64 {
        if self.completo {
            return 0;
        }
        (0..self.hechos.len() as u32)
            .filter(|&b| !self.hechos[b as usize])
            .map(|b| largo_bloque(self.tamano, b))
            .sum()
    }
}

/// Lo que pasa en el receptor, para la interfaz.
#[derive(Debug)]
pub enum EventoRecepcion {
    /// Alguien quiere enviar. Hay que contestar por `responder` (si no, se rechaza a los 2 minutos).
    Solicitud(Solicitud),
    Progreso { id: u64, bytes: u64, total: u64 },
    Terminado { id: u64, resultado: Result<Resumen, String> },
}

/// Qué contestar a una solicitud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Veredicto {
    Aceptar,
    Rechazar,
    /// Falta el PIN o no es el bueno: quien envía puede volver a probar.
    PinIncorrecto,
}

#[derive(Debug)]
pub struct Solicitud {
    pub id: u64,
    pub de: String,
    pub id_dispositivo: String,
    /// Huella del certificado de quien envía, si presentó uno. Es lo que identifica a un favorito.
    pub huella: Option<String>,
    pub ip: IpAddr,
    pub archivos: Vec<EntradaManifiesto>,
    pub total: u64,
    pub pin: Option<String>,
    pub texto: Option<String>,
    pub responder: oneshot::Sender<Veredicto>,
}

const ESPERA_RESPUESTA: Duration = Duration::from_secs(120);

pub struct Receptor {
    endpoint: quinn::Endpoint,
    carpeta: RwLock<PathBuf>,
    pub huella: String,
    eventos: mpsc::UnboundedSender<EventoRecepcion>,
    uniones: Mutex<HashMap<u64, mpsc::UnboundedSender<quinn::Connection>>>,
    siguiente: AtomicU64,
}

impl Receptor {
    /// Crea el receptor con una identidad nueva. Si nadie escucha los eventos, acepta todos los envíos.
    pub fn nuevo(escucha: SocketAddr, carpeta: PathBuf) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<EventoRecepcion>)> {
        Self::con_identidad(escucha, carpeta, &tls::nueva_identidad("gzdrop")?)
    }

    pub fn con_identidad(
        escucha: SocketAddr,
        carpeta: PathBuf,
        id: &Identidad,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<EventoRecepcion>)> {
        let endpoint = quinn::Endpoint::server(tls::config_servidor(id)?, escucha)?;
        let (eventos, rx) = mpsc::unbounded_channel();
        let r = Self {
            endpoint,
            carpeta: RwLock::new(carpeta),
            huella: id.huella.clone(),
            eventos,
            uniones: Mutex::new(HashMap::new()),
            siguiente: AtomicU64::new(1),
        };
        Ok((Arc::new(r), rx))
    }

    pub fn direccion(&self) -> SocketAddr {
        self.endpoint.local_addr().expect("endpoint sin dirección")
    }

    pub fn carpeta(&self) -> PathBuf {
        self.carpeta.read().unwrap().clone()
    }

    /// Los envíos que empiecen a partir de ahora se guardan aquí.
    pub fn cambiar_carpeta(&self, carpeta: PathBuf) {
        *self.carpeta.write().unwrap() = carpeta;
    }

    /// Atiende conexiones hasta que se cierre el endpoint. Cada envío va en su propia tarea.
    pub async fn servir(self: Arc<Self>) {
        while let Some(entrante) = self.endpoint.accept().await {
            let r = self.clone();
            tokio::spawn(async move {
                if let Ok(conn) = entrante.await {
                    let _ = r.entrante(conn).await;
                }
            });
        }
    }

    pub fn cerrar(&self) {
        self.endpoint.close(0u32.into(), b"cerrado");
    }

    async fn entrante(self: &Arc<Self>, conn: quinn::Connection) -> Result<()> {
        let (ctl_tx, mut ctl_rx) = tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await??;
        let saludo: Saludo = recibir_json(&mut ctl_rx).await?;
        match saludo {
            Saludo::Union { sesion } => {
                let destino = self.uniones.lock().unwrap().get(&sesion).cloned();
                match destino {
                    Some(tx) => {
                        let _ = tx.send(conn);
                    }
                    None => conn.close(2u32.into(), b"sesion desconocida"),
                }
            }
            Saludo::Manifiesto(m) => {
                let id = self.siguiente.fetch_add(1, Ordering::Relaxed);
                let resultado = self.atender(id, conn, ctl_tx, ctl_rx, m).await;
                let _ = self.eventos.send(EventoRecepcion::Terminado {
                    id,
                    resultado: resultado.map_err(|e| format!("{e:#}")),
                });
            }
        }
        Ok(())
    }
}

/// Estado de un archivo que se va a guardar en `destino`, retomando un `.gzpart` si lo hay.
fn estado_en(destino: PathBuf, tamano: u64) -> EstadoArchivo {
    let parcial = con_sufijo(&destino, ".gzpart");
    let estado = con_sufijo(&destino, ".gzpart.estado");
    let n = bloques_de(tamano) as usize;
    let mut hechos = vec![false; n];

    let reanudable = n > 1 && fs::metadata(&parcial).is_ok_and(|m| m.len() == tamano);
    let previos: Option<Vec<u32>> =
        reanudable.then(|| fs::read(&estado).ok().and_then(|d| serde_json::from_slice(&d).ok())).flatten();
    match previos {
        Some(v) => v.into_iter().filter(|&i| (i as usize) < n).for_each(|i| hechos[i as usize] = true),
        None if reanudable => {
            let _ = fs::remove_file(&parcial);
            let _ = fs::remove_file(&estado);
        }
        None => {}
    }
    let ya = hechos.iter().filter(|&&h| h).count();
    EstadoArchivo {
        destino,
        parcial,
        estado,
        tamano,
        estado_en_disco: ya > 0,
        pendientes: (n - ya) as u32,
        hechos,
        sin_guardar: 0,
        archivo: None,
        completo: false,
    }
}

/// Decide dónde va cada archivo. Si ya hay uno con ese nombre:
/// - del mismo tamaño: se devuelve su hash, para que quien envía compare;
/// - de otro tamaño: el nuevo se guarda con otro nombre. Nunca se sobrescribe nada.
fn preparar(carpeta: &Path, e: &EntradaManifiesto) -> Result<(EstadoArchivo, Option<String>)> {
    let destino = ruta_segura(carpeta, &e.ruta)?;
    match fs::metadata(&destino) {
        Ok(m) if m.is_file() && m.len() == e.tamano => {
            let hash = disco::hash_archivo(&destino)?;
            let mut est = estado_en(destino, e.tamano);
            est.completo = true;
            est.pendientes = 0;
            Ok((est, Some(hash)))
        }
        Ok(_) => Ok((estado_en(nombre_libre(&destino), e.tamano), None)),
        Err(_) => Ok((estado_en(destino, e.tamano), None)),
    }
}

/// Crea cada carpeta una sola vez por envío.
fn crear_carpeta(carpetas: &Mutex<HashSet<PathBuf>>, p: &Path) -> Result<()> {
    if let Some(padre) = p.parent() {
        if !carpetas.lock().unwrap().contains(padre) {
            fs::create_dir_all(padre)?;
            carpetas.lock().unwrap().insert(padre.to_path_buf());
        }
    }
    Ok(())
}

/// Archivo de un solo bloque: llega entero y verificado, así que se escribe
/// directamente con su nombre final, sin .gzpart ni renombrado.
fn escribir_entero(est: &Mutex<EstadoArchivo>, carpetas: &Mutex<HashSet<PathBuf>>, datos: &[u8]) -> Result<()> {
    let destino = {
        let e = est.lock().unwrap();
        ensure!(e.hechos.len() == 1 && !e.completo, "archivo repetido o que no cabe en un bloque");
        e.destino.clone()
    };
    crear_carpeta(carpetas, &destino)?;
    fs::write(&destino, datos)?;
    let mut e = est.lock().unwrap();
    e.hechos[0] = true;
    e.pendientes = 0;
    e.completo = true;
    Ok(())
}

/// Verifica y escribe un bloque. Se ejecuta en un hilo de bloqueo.
fn escribir_bloque(
    est: &Mutex<EstadoArchivo>,
    carpetas: &Mutex<HashSet<PathBuf>>,
    c: &Cabecera,
    datos: &[u8],
) -> Result<()> {
    ensure!(blake3::hash(datos).as_bytes() == &c.hash, "bloque {} corrupto", c.bloque);

    let archivo = {
        let mut e = est.lock().unwrap();
        ensure!(!e.completo && !e.hechos[c.bloque as usize], "bloque {} repetido", c.bloque);
        if e.hechos.len() == 1 {
            drop(e);
            return escribir_entero(est, carpetas, datos);
        }
        if e.archivo.is_none() {
            crear_carpeta(carpetas, &e.parcial)?;
            let f = OpenOptions::new().write(true).create(true).truncate(false).open(&e.parcial)?;
            f.set_len(e.tamano)?;
            e.archivo = Some(Arc::new(f));
        }
        e.archivo.clone().unwrap()
    };
    if !datos.is_empty() {
        disco::escribir_en(&archivo, datos, c.bloque as u64 * TAM_BLOQUE)?;
    }
    drop(archivo);

    let mut e = est.lock().unwrap();
    e.hechos[c.bloque as usize] = true;
    e.pendientes -= 1;
    e.sin_guardar += 1;
    if e.pendientes == 0 {
        e.archivo = None; // cerrar antes de renombrar (Windows)
        fs::rename(&e.parcial, &e.destino)?;
        if e.estado_en_disco {
            let _ = fs::remove_file(&e.estado);
        }
        e.completo = true;
    } else if e.sin_guardar >= GUARDAR_CADA {
        e.guardar()?;
    }
    Ok(())
}

/// Archivos de un paquete: desde `c.archivo`, enteros y seguidos, hasta sumar `c.largo`.
fn archivos_del_paquete(estados: &[Mutex<EstadoArchivo>], c: &Cabecera) -> Result<Vec<(usize, u64)>> {
    let mut lista = Vec::new();
    let mut suma = 0u64;
    let mut i = c.archivo as usize;
    while suma < c.largo as u64 || lista.is_empty() {
        ensure!(lista.len() < MAX_EN_PAQUETE, "paquete con demasiados archivos");
        let tam = estados.get(i).context("paquete fuera de rango")?.lock().unwrap().tamano;
        // Los vacíos van sueltos, como bloque normal: así el final del paquete no es ambiguo.
        ensure!(tam > 0 && tam <= TAM_PEQUENO, "archivo no válido dentro de un paquete");
        lista.push((i, tam));
        suma += tam;
        i += 1;
    }
    ensure!(suma == c.largo as u64, "largo de paquete incorrecto");
    Ok(lista)
}

fn escribir_paquete(
    estados: &[Mutex<EstadoArchivo>],
    carpetas: &Mutex<HashSet<PathBuf>>,
    lista: &[(usize, u64)],
    c: &Cabecera,
    datos: &[u8],
) -> Result<()> {
    ensure!(blake3::hash(datos).as_bytes() == &c.hash, "paquete corrupto");
    let mut desde = 0usize;
    for &(i, tam) in lista {
        let hasta = desde + tam as usize;
        escribir_entero(&estados[i], carpetas, &datos[desde..hasta])?;
        desde = hasta;
    }
    Ok(())
}

/// Quita la sesión del registro de uniones y detiene el aviso de progreso al salir.
struct Limpieza<'a> {
    receptor: &'a Receptor,
    sesion: u64,
    ticker: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Limpieza<'_> {
    fn drop(&mut self) {
        self.receptor.uniones.lock().unwrap().remove(&self.sesion);
        if let Some(t) = &self.ticker {
            t.abort();
        }
    }
}

async fn rechazar(conn: &quinn::Connection, ctl_tx: &mut quinn::SendStream, motivo: &str) -> Result<Resumen> {
    let r = Respuesta {
        aceptado: false,
        motivo: Some(motivo.into()),
        completos: vec![],
        hechos: vec![],
        existentes: vec![],
    };
    enviar_json(ctl_tx, &r).await?;
    let _ = ctl_tx.finish();
    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
    bail!(Rechazado(motivo.into()))
}

impl Receptor {
    async fn atender(
        &self,
        id: u64,
        conn: quinn::Connection,
        mut ctl_tx: quinn::SendStream,
        mut ctl_rx: quinn::RecvStream,
        m: Manifiesto,
    ) -> Result<Resumen> {
        ensure!(m.version == VERSION, "versión de protocolo no compatible: {}", m.version);
        ensure!((1..=64).contains(&m.carriles), "número de carriles no válido");
        ensure!((1..=m.carriles).contains(&m.conexiones), "número de conexiones no válido");
        ensure!(m.texto.as_ref().is_none_or(|t| t.len() <= 1 << 20), "texto demasiado largo");
        let total: u64 = m.archivos.iter().map(|a| a.tamano).sum();

        // Pedir permiso. Sin nadie escuchando (CLI, pruebas) se acepta.
        let (responder, respuesta) = oneshot::channel();
        let solicitud = Solicitud {
            id,
            de: m.dispositivo.clone(),
            id_dispositivo: m.id_dispositivo.clone(),
            huella: tls::huella_remota(&conn),
            ip: conn.remote_address().ip(),
            archivos: m.archivos.clone(),
            total,
            pin: m.pin.clone(),
            texto: m.texto.clone(),
            responder,
        };
        let veredicto = if self.eventos.send(EventoRecepcion::Solicitud(solicitud)).is_err() {
            Veredicto::Aceptar
        } else {
            match tokio::time::timeout(ESPERA_RESPUESTA, respuesta).await {
                Ok(Ok(v)) => v,
                _ => Veredicto::Rechazar,
            }
        };
        match veredicto {
            Veredicto::Aceptar => {}
            Veredicto::Rechazar => return rechazar(&conn, &mut ctl_tx, MOTIVO_RECHAZADO).await,
            Veredicto::PinIncorrecto => return rechazar(&conn, &mut ctl_tx, MOTIVO_PIN).await,
        }

        // Un texto no lleva más: se acepta y se cierra.
        if m.texto.is_some() {
            let vacia = Respuesta { aceptado: true, motivo: None, completos: vec![], hechos: vec![], existentes: vec![] };
            enviar_json(&mut ctl_tx, &vacia).await?;
            let resumen = Resumen { archivos_completos: 0, bytes_recibidos: 0 };
            enviar_json(&mut ctl_tx, &resumen).await?;
            ctl_tx.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            return Ok(resumen);
        }

        let carpeta = self.carpeta();
        let archivos = m.archivos.clone();
        let preparado = tokio::task::spawn_blocking(move || -> Result<_> {
            fs::create_dir_all(&carpeta)?;
            archivos.iter().map(|e| preparar(&carpeta, e)).collect::<Result<Vec<_>>>()
        })
        .await??;

        let mut estados = Vec::with_capacity(preparado.len());
        let mut existentes = Vec::new();
        for (i, (est, hash)) in preparado.into_iter().enumerate() {
            if let Some(h) = hash {
                existentes.push((i as u32, h));
            }
            estados.push(Mutex::new(est));
        }
        let completos = estados.iter().map(|e| e.lock().unwrap().completo).collect();
        let hechos = estados.iter().map(|e| e.lock().unwrap().lista_hechos()).collect();

        // Registrar la sesión antes de responder: las conexiones extra llegan justo después.
        let (union_tx, mut union_rx) = mpsc::unbounded_channel();
        self.uniones.lock().unwrap().insert(m.sesion, union_tx);
        let mut limpieza = Limpieza { receptor: self, sesion: m.sesion, ticker: None };
        enviar_json(&mut ctl_tx, &Respuesta { aceptado: true, motivo: None, completos, hechos, existentes }).await?;

        // Los que eran distintos se guardan con otro nombre, enteros.
        let conf: Confirmacion = recibir_json(&mut ctl_rx).await.context("faltó la confirmación")?;
        for i in conf.distintos {
            let est = estados.get(i as usize).context("confirmación fuera de rango")?;
            let mut e = est.lock().unwrap();
            ensure!(e.completo, "confirmación de un archivo que no existía");
            let nuevo = nombre_libre(&e.destino);
            *e = estado_en(nuevo, e.tamano);
        }
        let por_recibir: u64 = estados.iter().map(|e| e.lock().unwrap().por_recibir()).sum();
        let estados = Arc::new(estados);

        let mut conns = vec![conn.clone()];
        for _ in 1..m.conexiones {
            let extra = tokio::time::timeout(Duration::from_secs(15), union_rx.recv())
                .await
                .context("no llegaron todas las conexiones del envío")?
                .context("sesión cerrada")?;
            conns.push(extra);
        }

        let recibidos = Arc::new(AtomicU64::new(0));
        {
            let (eventos, recibidos) = (self.eventos.clone(), recibidos.clone());
            limpieza.ticker = Some(tokio::spawn(async move {
                loop {
                    let bytes = recibidos.load(Ordering::Relaxed);
                    if eventos.send(EventoRecepcion::Progreso { id, bytes, total: por_recibir }).is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }));
        }
        let carpetas = Arc::new(Mutex::new(HashSet::new()));
        // Escrituras en vuelo a la vez (memoria máx. ≈ ESCRITURAS × 1 MiB).
        let cupo = Arc::new(tokio::sync::Semaphore::new(ESCRITURAS_EN_VUELO));
        let mut carriles = JoinSet::new();
        for (j, conn) in conns.iter().enumerate() {
            for _ in 0..carriles_en(m.carriles, m.conexiones, j as u32) {
                let (conn, estados, recibidos, carpetas, cupo) =
                    (conn.clone(), estados.clone(), recibidos.clone(), carpetas.clone(), cupo.clone());
                carriles.spawn(async move {
                    let mut r = conn.accept_uni().await?;
                    // El carril sigue leyendo de la red mientras el disco escribe.
                    let mut escrituras = JoinSet::new();
                    loop {
                        while let Some(res) = escrituras.try_join_next() {
                            res??;
                        }
                        let mut cab = [0u8; TAM_CABECERA];
                        match r.read_exact(&mut cab).await {
                            Ok(()) => {}
                            Err(quinn::ReadExactError::FinishedEarly(0)) => break,
                            Err(e) => return Err(e.into()),
                        }
                        let c = Cabecera::de_bytes(&cab);
                        let paquete = if c.bloque == PAQUETE {
                            ensure!(c.largo as u64 <= TAM_BLOQUE, "paquete demasiado grande");
                            Some(archivos_del_paquete(&estados, &c)?)
                        } else {
                            let est = estados.get(c.archivo as usize).context("archivo fuera de rango")?;
                            let tamano = est.lock().unwrap().tamano;
                            ensure!(c.bloque < bloques_de(tamano), "bloque fuera de rango");
                            ensure!(c.largo as u64 == largo_bloque(tamano, c.bloque), "largo de bloque incorrecto");
                            None
                        };

                        let mut datos = vec![0u8; c.largo as usize];
                        r.read_exact(&mut datos).await?;
                        let permiso = cupo.clone().acquire_owned().await?;
                        let (estados, carpetas, recibidos) = (estados.clone(), carpetas.clone(), recibidos.clone());
                        escrituras.spawn_blocking(move || {
                            let _permiso = permiso;
                            match &paquete {
                                Some(lista) => escribir_paquete(&estados, &carpetas, lista, &c, &datos)?,
                                None => escribir_bloque(&estados[c.archivo as usize], &carpetas, &c, &datos)?,
                            }
                            recibidos.fetch_add(c.largo as u64, Ordering::Relaxed);
                            anyhow::Ok(())
                        });
                    }
                    while let Some(res) = escrituras.join_next().await {
                        res??;
                    }
                    anyhow::Ok(())
                });
            }
        }

        let mut error = None;
        while let Some(r) = carriles.join_next().await {
            if let Err(e) = r? {
                error.get_or_insert(e);
            }
        }

        if let Some(e) = error {
            // Guardar lo recibido para poder reanudar.
            for est in estados.iter() {
                let mut e = est.lock().unwrap();
                e.archivo = None;
                let _ = e.guardar();
            }
            return Err(e.context("envío interrumpido; lo recibido queda guardado para reanudar"));
        }

        let mut archivos_completos = 0;
        for est in estados.iter() {
            let e = est.lock().unwrap();
            ensure!(e.completo, "falta parte de {}", e.destino.display());
            archivos_completos += 1;
        }
        let resumen = Resumen { archivos_completos, bytes_recibidos: recibidos.load(Ordering::Relaxed) };
        enviar_json(&mut ctl_tx, &resumen).await?;
        ctl_tx.finish()?;
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        drop(limpieza);
        Ok(resumen)
    }
}
