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

use anyhow::{ensure, Context, Result};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
};

use crate::{
    disco::{self, con_sufijo, ruta_segura},
    protocolo::*,
    tls,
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
        let indices: Vec<u32> = (0..self.hechos.len() as u32)
            .filter(|&i| self.hechos[i as usize])
            .collect();
        fs::write(&self.estado, serde_json::to_vec(&indices)?)?;
        self.sin_guardar = 0;
        self.estado_en_disco = true;
        Ok(())
    }
}

/// Lo que pasa en el receptor, para la interfaz.
#[derive(Debug)]
pub enum EventoRecepcion {
    /// Alguien quiere enviar. Hay que contestar por `responder` (si no, se rechaza a los 2 minutos).
    Solicitud(Solicitud),
    Progreso {
        id: u64,
        bytes: u64,
        total: u64,
    },
    Terminado {
        id: u64,
        resultado: Result<Resumen, String>,
    },
}

#[derive(Debug)]
pub struct Solicitud {
    pub id: u64,
    pub de: String,
    pub id_dispositivo: String,
    pub ip: IpAddr,
    pub archivos: Vec<EntradaManifiesto>,
    pub total: u64,
    pub responder: oneshot::Sender<bool>,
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
    /// Crea el receptor. Si nadie escucha los eventos, acepta todos los envíos.
    pub fn nuevo(
        escucha: SocketAddr,
        carpeta: PathBuf,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<EventoRecepcion>)> {
        let id = tls::nueva_identidad("gzdrop")?;
        let endpoint = quinn::Endpoint::server(tls::config_servidor(&id)?, escucha)?;
        let (eventos, rx) = mpsc::unbounded_channel();
        let r = Self {
            endpoint,
            carpeta: RwLock::new(carpeta),
            huella: id.huella,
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
        let (ctl_tx, mut ctl_rx) =
            tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await??;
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

fn preparar(carpeta: &Path, e: &EntradaManifiesto) -> Result<(EstadoArchivo, bool, Vec<u32>)> {
    let destino = ruta_segura(carpeta, &e.ruta)?;
    let parcial = con_sufijo(&destino, ".gzpart");
    let estado = con_sufijo(&destino, ".gzpart.estado");
    let n = bloques_de(e.tamano) as usize;
    let mut hechos = vec![false; n];

    // Ya está entero (prototipo: mismo tamaño = mismo archivo).
    let ya_esta = fs::metadata(&destino).is_ok_and(|m| m.is_file() && m.len() == e.tamano);

    if !ya_esta {
        let reanudable = fs::metadata(&parcial).is_ok_and(|m| m.len() == e.tamano);
        let previos: Option<Vec<u32>> = reanudable
            .then(|| {
                fs::read(&estado)
                    .ok()
                    .and_then(|d| serde_json::from_slice(&d).ok())
            })
            .flatten();
        match previos {
            Some(v) => v
                .into_iter()
                .filter(|&i| (i as usize) < n)
                .for_each(|i| hechos[i as usize] = true),
            None if reanudable => {
                let _ = fs::remove_file(&parcial);
                let _ = fs::remove_file(&estado);
            }
            None => {}
        }
    }
    let estado_en_disco = hechos.iter().any(|&h| h);

    let lista: Vec<u32> = (0..n as u32).filter(|&i| hechos[i as usize]).collect();
    let pendientes = if ya_esta { 0 } else { (n - lista.len()) as u32 };
    let est = EstadoArchivo {
        destino,
        parcial,
        estado,
        tamano: e.tamano,
        hechos,
        pendientes,
        sin_guardar: 0,
        archivo: None,
        completo: ya_esta,
        estado_en_disco,
    };
    Ok((est, ya_esta, lista))
}

/// Verifica y escribe un bloque. Se ejecuta en un hilo de bloqueo.
fn escribir_bloque(
    est: &Mutex<EstadoArchivo>,
    carpetas: &Mutex<HashSet<PathBuf>>,
    c: &Cabecera,
    datos: &[u8],
) -> Result<()> {
    ensure!(
        blake3::hash(datos).as_bytes() == &c.hash,
        "bloque {} corrupto",
        c.bloque
    );

    let crear_carpeta = |p: &Path| -> Result<()> {
        if let Some(padre) = p.parent() {
            // Crear cada carpeta una sola vez por envío.
            if !carpetas.lock().unwrap().contains(padre) {
                fs::create_dir_all(padre)?;
                carpetas.lock().unwrap().insert(padre.to_path_buf());
            }
        }
        Ok(())
    };

    let archivo = {
        let mut e = est.lock().unwrap();
        ensure!(
            !e.completo && !e.hechos[c.bloque as usize],
            "bloque {} repetido",
            c.bloque
        );

        // Archivo de un solo bloque (≤ 1 MiB): llega entero y verificado,
        // así que se escribe directamente con su nombre final, sin .gzpart ni renombrado.
        if e.hechos.len() == 1 {
            crear_carpeta(&e.destino)?;
            fs::write(&e.destino, datos)?;
            e.hechos[0] = true;
            e.pendientes = 0;
            e.completo = true;
            return Ok(());
        }

        if e.archivo.is_none() {
            crear_carpeta(&e.parcial)?;
            let f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&e.parcial)?;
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

impl Receptor {
    async fn atender(
        &self,
        id: u64,
        conn: quinn::Connection,
        mut ctl_tx: quinn::SendStream,
        _ctl_rx: quinn::RecvStream,
        m: Manifiesto,
    ) -> Result<Resumen> {
        ensure!(
            m.version == VERSION,
            "versión de protocolo no compatible: {}",
            m.version
        );
        ensure!(
            (1..=64).contains(&m.carriles),
            "número de carriles no válido"
        );
        ensure!(
            (1..=m.carriles).contains(&m.conexiones),
            "número de conexiones no válido"
        );
        let total: u64 = m.archivos.iter().map(|a| a.tamano).sum();

        // Pedir permiso. Sin nadie escuchando (CLI, pruebas) se acepta.
        let (responder, respuesta) = oneshot::channel();
        let solicitud = Solicitud {
            id,
            de: m.dispositivo.clone(),
            id_dispositivo: m.id_dispositivo.clone(),
            ip: conn.remote_address().ip(),
            archivos: m.archivos.clone(),
            total,
            responder,
        };
        let aceptado = if self
            .eventos
            .send(EventoRecepcion::Solicitud(solicitud))
            .is_err()
        {
            true
        } else {
            matches!(
                tokio::time::timeout(ESPERA_RESPUESTA, respuesta).await,
                Ok(Ok(true))
            )
        };
        if !aceptado {
            let r = Respuesta {
                aceptado: false,
                motivo: Some("no aceptado".into()),
                completos: vec![],
                hechos: vec![],
            };
            enviar_json(&mut ctl_tx, &r).await?;
            let _ = ctl_tx.finish();
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            return Err(Rechazado("no aceptado".into()).into());
        }

        let carpeta = self.carpeta();
        let archivos = m.archivos.clone();
        let preparado = tokio::task::spawn_blocking(move || -> Result<_> {
            fs::create_dir_all(&carpeta)?;
            archivos
                .iter()
                .map(|e| preparar(&carpeta, e))
                .collect::<Result<Vec<_>>>()
        })
        .await??;

        let mut estados = Vec::with_capacity(preparado.len());
        let mut completos = Vec::with_capacity(preparado.len());
        let mut hechos = Vec::with_capacity(preparado.len());
        let mut por_recibir = 0u64;
        for (est, completo, lista) in preparado {
            if !completo {
                let ya: HashSet<u32> = lista.iter().copied().collect();
                por_recibir += (0..bloques_de(est.tamano))
                    .filter(|b| !ya.contains(b))
                    .map(|b| largo_bloque(est.tamano, b))
                    .sum::<u64>();
            }
            estados.push(Mutex::new(est));
            completos.push(completo);
            hechos.push(lista);
        }
        let estados = Arc::new(estados);

        // Registrar la sesión antes de responder: las conexiones extra llegan justo después.
        let (union_tx, mut union_rx) = mpsc::unbounded_channel();
        self.uniones.lock().unwrap().insert(m.sesion, union_tx);
        let mut limpieza = Limpieza {
            receptor: self,
            sesion: m.sesion,
            ticker: None,
        };
        enviar_json(
            &mut ctl_tx,
            &Respuesta {
                aceptado: true,
                motivo: None,
                completos,
                hechos,
            },
        )
        .await?;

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
                    if eventos
                        .send(EventoRecepcion::Progreso {
                            id,
                            bytes,
                            total: por_recibir,
                        })
                        .is_err()
                    {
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
                let (conn, estados, recibidos, carpetas) = (
                    conn.clone(),
                    estados.clone(),
                    recibidos.clone(),
                    carpetas.clone(),
                );
                let cupo = cupo.clone();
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
                        let tamano = {
                            let est = estados
                                .get(c.archivo as usize)
                                .context("archivo fuera de rango")?;
                            est.lock().unwrap().tamano
                        };
                        ensure!(c.bloque < bloques_de(tamano), "bloque fuera de rango");
                        ensure!(
                            c.largo as u64 == largo_bloque(tamano, c.bloque),
                            "largo de bloque incorrecto"
                        );

                        let mut datos = vec![0u8; c.largo as usize];
                        r.read_exact(&mut datos).await?;
                        let permiso = cupo.clone().acquire_owned().await?;
                        let (estados, carpetas, recibidos) =
                            (estados.clone(), carpetas.clone(), recibidos.clone());
                        escrituras.spawn_blocking(move || {
                            let _permiso = permiso;
                            escribir_bloque(&estados[c.archivo as usize], &carpetas, &c, &datos)?;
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
        let resumen = Resumen {
            archivos_completos,
            bytes_recibidos: recibidos.load(Ordering::Relaxed),
        };
        enviar_json(&mut ctl_tx, &resumen).await?;
        ctl_tx.finish()?;
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        drop(limpieza);
        Ok(resumen)
    }
}
