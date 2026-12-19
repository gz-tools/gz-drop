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
    pub id_dispositivo: String,
    /// Alias de quien envía, que verá el receptor.
    pub dispositivo: String,
    /// Avisos de progreso (unas 7 veces por segundo mientras se envía).
    pub progreso: Option<Arc<dyn Fn(FaseEnvio) + Send + Sync>>,
    /// Solo para pruebas: corta la conexión tras enviar estos bytes.
    pub cortar_tras: Option<u64>,
}

impl OpcionesEnvio {
    pub fn nuevas(
        destino: SocketAddr,
        rutas: Vec<PathBuf>,
        id_dispositivo: String,
        dispositivo: String,
    ) -> Self {
        Self {
            destino,
            rutas,
            carriles: 8,
            conexiones: 4,
            id_dispositivo,
            dispositivo,
            progreso: None,
            cortar_tras: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum FaseEnvio {
    /// Conectado; esperando a que el receptor acepte.
    Esperando,
    Enviando {
        bytes: u64,
        total: u64,
    },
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
        let f = File::open(&a.ruta)
            .with_context(|| format!("no se puede abrir {}", a.ruta.display()))?;
        disco::leer_en(&f, &mut datos, bloque as u64 * TAM_BLOQUE)?;
    }
    let hash = *blake3::hash(&datos).as_bytes();
    Ok(Bloque {
        cabecera: Cabecera {
            archivo,
            bloque,
            largo: largo as u32,
            hash,
        },
        datos,
    })
}

pub async fn enviar(op: OpcionesEnvio) -> Result<InformeEnvio> {
    let carriles = op.carriles.clamp(1, 64);
    let conexiones = op.conexiones.clamp(1, carriles);
    let lista = Arc::new(disco::recorrer(&op.rutas)?);
    let bytes_total = lista.iter().map(|a| a.tamano).sum();

    let local: SocketAddr = if op.destino.is_ipv6() {
        "[::]:0".parse()?
    } else {
        "0.0.0.0:0".parse()?
    };
    let mut endpoint = quinn::Endpoint::client(local)?;
    endpoint.set_default_client_config(tls::config_cliente()?);

    let inicio = Instant::now();
    let conn = endpoint
        .connect(op.destino, "gzdrop")?
        .await
        .context("no se pudo conectar")?;
    let (mut ctl_tx, mut ctl_rx) = conn.open_bi().await?;

    let sesion: u64 = rand::random();
    let manifiesto = Manifiesto {
        version: VERSION,
        sesion,
        id_dispositivo: op.id_dispositivo.clone(),
        dispositivo: op.dispositivo.clone(),
        carriles,
        conexiones,
        archivos: lista
            .iter()
            .map(|a| EntradaManifiesto {
                ruta: a.relativa.clone(),
                tamano: a.tamano,
            })
            .collect(),
    };
    enviar_json(&mut ctl_tx, &Saludo::Manifiesto(manifiesto)).await?;
    let avisar = |f: FaseEnvio| {
        if let Some(p) = &op.progreso {
            p(f)
        }
    };
    avisar(FaseEnvio::Esperando);
    let resp: Respuesta = recibir_json(&mut ctl_rx)
        .await
        .context("el receptor cortó la conexión")?;
    if !resp.aceptado {
        return Err(Rechazado(resp.motivo.unwrap_or_default()).into());
    }

    // Cola de trabajo: solo los bloques que al receptor le faltan.
    let mut cola = VecDeque::new();
    let mut bloques_saltados = 0u64;
    let mut por_enviar = 0u64;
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
                por_enviar += largo_bloque(a.tamano, b);
            }
        }
    }
    let cola = Arc::new(Mutex::new(cola));

    // Conexiones extra para repartir la carga entre núcleos; se unen al envío con su sesión.
    let mut conns = vec![conn.clone()];
    for _ in 1..conexiones {
        let extra = endpoint
            .connect(op.destino, "gzdrop")?
            .await
            .context("no se pudo abrir conexión extra")?;
        let (mut tx, _rx) = extra.open_bi().await?;
        enviar_json(&mut tx, &Saludo::Union { sesion }).await?;
        tx.finish()?;
        conns.push(extra);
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
                let bloque =
                    tokio::task::spawn_blocking(move || leer_bloque(&lista[a as usize], a, b))
                        .await??;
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
                    conns
                        .iter()
                        .for_each(|c| c.close(1u32.into(), b"corte de prueba"));
                    bail!("corte de prueba tras {total} bytes");
                }
            }
            s.finish()?;
            anyhow::Ok(())
        });
    }
    drop(rx);

    let ticker = op.progreso.clone().map(|p| {
        let enviados = enviados.clone();
        tokio::spawn(async move {
            loop {
                p(FaseEnvio::Enviando {
                    bytes: enviados.load(Ordering::Relaxed),
                    total: por_enviar,
                });
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
    });
    // Que el ticker se detenga pase lo que pase (también si se cancela este envío).
    struct Parar(Option<tokio::task::JoinHandle<()>>);
    impl Drop for Parar {
        fn drop(&mut self) {
            if let Some(h) = &self.0 {
                h.abort();
            }
        }
    }
    let _parar = Parar(ticker);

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

    let resumen: Resumen = recibir_json(&mut ctl_rx)
        .await
        .context("el receptor no confirmó el final")?;
    let duracion = inicio.elapsed();
    avisar(FaseEnvio::Enviando {
        bytes: por_enviar,
        total: por_enviar,
    });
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
