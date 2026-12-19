use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use anyhow::{ensure, Context, Result};
use tokio::task::JoinSet;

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
        let indices: Vec<u32> = (0..self.hechos.len() as u32).filter(|&i| self.hechos[i as usize]).collect();
        fs::write(&self.estado, serde_json::to_vec(&indices)?)?;
        self.sin_guardar = 0;
        self.estado_en_disco = true;
        Ok(())
    }
}

pub struct Receptor {
    endpoint: quinn::Endpoint,
    carpeta: PathBuf,
    pub huella: String,
}

impl Receptor {
    pub fn nuevo(escucha: SocketAddr, carpeta: PathBuf) -> Result<Self> {
        let id = tls::nueva_identidad("gzdrop")?;
        let endpoint = quinn::Endpoint::server(tls::config_servidor(&id)?, escucha)?;
        Ok(Self { endpoint, carpeta, huella: id.huella })
    }

    pub fn direccion(&self) -> SocketAddr {
        self.endpoint.local_addr().expect("endpoint sin dirección")
    }

    /// Atiende un envío completo y devuelve su resumen.
    pub async fn recibir_una(&self) -> Result<Resumen> {
        let entrante = self.endpoint.accept().await.context("el receptor se ha cerrado")?;
        let conn = entrante.await?;
        atender(&self.endpoint, conn, &self.carpeta).await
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
            .then(|| fs::read(&estado).ok().and_then(|d| serde_json::from_slice(&d).ok()))
            .flatten();
        match previos {
            Some(v) => v.into_iter().filter(|&i| (i as usize) < n).for_each(|i| hechos[i as usize] = true),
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
    ensure!(blake3::hash(datos).as_bytes() == &c.hash, "bloque {} corrupto", c.bloque);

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
        ensure!(!e.completo && !e.hechos[c.bloque as usize], "bloque {} repetido", c.bloque);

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

async fn atender(endpoint: &quinn::Endpoint, conn: quinn::Connection, carpeta: &Path) -> Result<Resumen> {
    let (mut ctl_tx, mut ctl_rx) = conn.accept_bi().await?;
    let m: Manifiesto = recibir_json(&mut ctl_rx).await?;
    ensure!(m.version == VERSION, "versión de protocolo no compatible: {}", m.version);
    ensure!((1..=64).contains(&m.carriles), "número de carriles no válido");
    ensure!((1..=m.carriles).contains(&m.conexiones), "número de conexiones no válido");

    let mut estados = Vec::with_capacity(m.archivos.len());
    let mut completos = Vec::with_capacity(m.archivos.len());
    let mut hechos = Vec::with_capacity(m.archivos.len());
    for e in &m.archivos {
        let (est, completo, lista) = preparar(carpeta, e)?;
        estados.push(Mutex::new(est));
        completos.push(completo);
        hechos.push(lista);
    }
    let estados = Arc::new(estados);
    enviar_json(&mut ctl_tx, &Respuesta { aceptado: true, motivo: None, completos, hechos }).await?;

    // Conexiones extra (prototipo: por orden de llegada; la app usará un token de sesión).
    let mut conns = vec![conn.clone()];
    for _ in 1..m.conexiones {
        let entrante = endpoint.accept().await.context("el receptor se ha cerrado")?;
        conns.push(entrante.await?);
    }

    let recibidos = Arc::new(AtomicU64::new(0));
    let carpetas = Arc::new(Mutex::new(HashSet::new()));
    // Escrituras en vuelo a la vez (memoria máx. ≈ ESCRITURAS × 1 MiB).
    let cupo = Arc::new(tokio::sync::Semaphore::new(ESCRITURAS_EN_VUELO));
    let mut carriles = JoinSet::new();
    for (j, conn) in conns.iter().enumerate() {
      for _ in 0..carriles_en(m.carriles, m.conexiones, j as u32) {
        let (conn, estados, recibidos, carpetas) = (conn.clone(), estados.clone(), recibidos.clone(), carpetas.clone());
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
                    let est = estados.get(c.archivo as usize).context("archivo fuera de rango")?;
                    est.lock().unwrap().tamano
                };
                ensure!(c.bloque < bloques_de(tamano), "bloque fuera de rango");
                ensure!(c.largo as u64 == largo_bloque(tamano, c.bloque), "largo de bloque incorrecto");

                let mut datos = vec![0u8; c.largo as usize];
                r.read_exact(&mut datos).await?;
                let permiso = cupo.clone().acquire_owned().await?;
                let (estados, carpetas, recibidos) = (estados.clone(), carpetas.clone(), recibidos.clone());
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
    let resumen = Resumen { archivos_completos, bytes_recibidos: recibidos.load(Ordering::Relaxed) };
    enviar_json(&mut ctl_tx, &resumen).await?;
    ctl_tx.finish()?;
    conn.closed().await;
    Ok(resumen)
}
