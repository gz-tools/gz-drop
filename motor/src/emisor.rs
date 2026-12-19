use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use tokio::task::JoinSet;

use crate::{
    disco::{self, ArchivoLocal},
    protocolo::*,
    tls,
};

pub struct OpcionesEnvio {
    pub destino: SocketAddr,
    pub rutas: Vec<PathBuf>,
    pub carriles: u32,
    pub conexiones: u32,
    pub dispositivo: String,
    /// Solo para pruebas: corta la conexión tras enviar estos bytes.
    pub cortar_tras: Option<u64>,
}

#[derive(Debug)]
pub struct InformeEnvio {
    pub archivos: usize,
    pub bytes_total: u64,
    pub bytes_enviados: u64,
    pub bloques_saltados: u64,
    pub duracion: Duration,
    pub resumen: Resumen,
}

struct Bloque {
    cabecera: Cabecera,
    datos: Vec<u8>,
}

fn leer_bloque(a: &ArchivoLocal, archivo: u32, bloque: u32) -> Result<Bloque> {
    let largo = largo_bloque(a.tamano, bloque) as usize;
    let mut datos = vec![0u8; largo];
    if largo > 0 {
        let f = File::open(&a.ruta).with_context(|| format!("no se puede abrir {}", a.ruta.display()))?;
        disco::leer_en(&f, &mut datos, bloque as u64 * TAM_BLOQUE)?;
    }
    let hash = *blake3::hash(&datos).as_bytes();
    Ok(Bloque { cabecera: Cabecera { archivo, bloque, largo: largo as u32, hash }, datos })
}

pub async fn enviar(op: OpcionesEnvio) -> Result<InformeEnvio> {
    let carriles = op.carriles.clamp(1, 64);
    let conexiones = op.conexiones.clamp(1, carriles);
    let lista = Arc::new(disco::recorrer(&op.rutas)?);
    let bytes_total = lista.iter().map(|a| a.tamano).sum();

    let local: SocketAddr = if op.destino.is_ipv6() { "[::]:0".parse()? } else { "0.0.0.0:0".parse()? };
    let mut endpoint = quinn::Endpoint::client(local)?;
    endpoint.set_default_client_config(tls::config_cliente()?);

    let inicio = Instant::now();
    let conn = endpoint.connect(op.destino, "gzdrop")?.await.context("no se pudo conectar")?;
    let (mut ctl_tx, mut ctl_rx) = conn.open_bi().await?;

    let manifiesto = Manifiesto {
        version: VERSION,
        dispositivo: op.dispositivo.clone(),
        carriles,
        conexiones,
        archivos: lista.iter().map(|a| EntradaManifiesto { ruta: a.relativa.clone(), tamano: a.tamano }).collect(),
    };
    enviar_json(&mut ctl_tx, &manifiesto).await?;
    let resp: Respuesta = recibir_json(&mut ctl_rx).await?;
    if !resp.aceptado {
        bail!("el receptor rechazó el envío: {}", resp.motivo.unwrap_or_default());
    }

    // Cola de trabajo: solo los bloques que al receptor le faltan.
    let mut cola = VecDeque::new();
    let mut bloques_saltados = 0u64;
    for (i, a) in lista.iter().enumerate() {
        let n = bloques_de(a.tamano);
        if resp.completos[i] {
            bloques_saltados += n as u64;
            continue;
        }
        let hechos: HashSet<u32> = resp.hechos[i].iter().copied().collect();
        for b in 0..n {
            if hechos.contains(&b) {
                bloques_saltados += 1;
            } else {
                cola.push_back((i as u32, b));
            }
        }
    }
    let cola = Arc::new(Mutex::new(cola));

    // Conexiones extra para repartir la carga entre núcleos.
    // PROTOTIPO: el receptor las asocia por orden de llegada; la app usará un token de sesión.
    let mut conns = vec![conn.clone()];
    for _ in 1..conexiones {
        conns.push(endpoint.connect(op.destino, "gzdrop")?.await.context("no se pudo abrir conexión extra")?);
    }
    let conns = Arc::new(conns);

    // Lectores (disco + hash) → canal acotado → carriles (red).
    let (tx, rx) = tokio::sync::mpsc::channel::<Bloque>(carriles as usize * 2);
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    let enviados = Arc::new(AtomicU64::new(0));

    let mut lectores = JoinSet::new();
    for _ in 0..carriles {
        let (cola, lista, tx) = (cola.clone(), lista.clone(), tx.clone());
        lectores.spawn(async move {
            loop {
                let siguiente = cola.lock().unwrap().pop_front();
                let Some((a, b)) = siguiente else { break };
                let lista = lista.clone();
                let bloque = tokio::task::spawn_blocking(move || leer_bloque(&lista[a as usize], a, b)).await??;
                if tx.send(bloque).await.is_err() {
                    break;
                }
            }
            anyhow::Ok(())
        });
    }
    drop(tx);

    let mut tareas = JoinSet::new();
    for i in 0..carriles {
        let (conns, rx, enviados) = (conns.clone(), rx.clone(), enviados.clone());
        let cortar = op.cortar_tras;
        tareas.spawn(async move {
            let mut s = conns[(i % conexiones) as usize].open_uni().await?;
            loop {
                let bloque = rx.lock().await.recv().await;
                let Some(b) = bloque else { break };
                s.write_all(&b.cabecera.a_bytes()).await?;
                s.write_all(&b.datos).await?;
                let n = b.datos.len() as u64;
                let total = enviados.fetch_add(n, Ordering::Relaxed) + n;
                if cortar.is_some_and(|c| total >= c) {
                    conns.iter().for_each(|c| c.close(1u32.into(), b"corte de prueba"));
                    bail!("corte de prueba tras {total} bytes");
                }
            }
            s.finish()?;
            anyhow::Ok(())
        });
    }
    drop(rx);

    let mut error = None;
    while let Some(r) = tareas.join_next().await {
        if let Err(e) = r? {
            error.get_or_insert(e);
        }
    }
    while let Some(r) = lectores.join_next().await {
        if let Err(e) = r? {
            error.get_or_insert(e);
        }
    }
    if let Some(e) = error {
        return Err(e);
    }

    let resumen: Resumen = recibir_json(&mut ctl_rx).await.context("el receptor no confirmó el final")?;
    let duracion = inicio.elapsed();
    conns.iter().for_each(|c| c.close(0u32.into(), b"fin"));
    endpoint.wait_idle().await;

    Ok(InformeEnvio {
        archivos: lista.len(),
        bytes_total,
        bytes_enviados: enviados.load(Ordering::Relaxed),
        bloques_saltados,
        duracion,
        resumen,
    })
}
