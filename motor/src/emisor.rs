use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use tokio::task::JoinSet;

use crate::{
    disco::{self, ArchivoLocal, FalloArchivo},
    protocolo::*,
    tls::{self, Identidad},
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
    /// Huella anunciada por el receptor. Si su certificado no coincide, no se envía nada.
    pub huella: Option<String>,
    /// Certificado propio, para que el receptor sepa quién envía (favoritos).
    pub identidad: Option<Identidad>,
    pub pin: Option<String>,
    /// Enviar este texto en vez de archivos (`rutas` se ignora).
    pub texto: Option<String>,
    /// Rutas relativas que el receptor ya confirmó en un intento anterior: no se vuelven a enviar.
    pub omitir: HashSet<String>,
    /// Recibe las rutas relativas según el receptor confirma que las tiene enteras. Se llama al
    /// menos una vez (quizá con ninguna) si el receptor sabe avisar.
    pub al_completar: Option<AlCompletar>,
    /// Agrupar archivos pequeños en paquetes (solo se desactiva para comparar).
    pub paquetes: bool,
}

pub type AlCompletar = Arc<dyn Fn(Vec<String>) + Send + Sync>;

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
            huella: None,
            identidad: None,
            pin: None,
            texto: None,
            omitir: HashSet::new(),
            al_completar: None,
            paquetes: true,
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

/// Una unidad de la cola: un bloque de un archivo, o varios archivos pequeños enteros.
#[derive(Clone, Copy)]
enum Trabajo {
    Bloque(u32, u32),
    Paquete(u32, u32),
}

fn leer_paquete(lista: &[ArchivoLocal], desde: u32, n: u32) -> Result<Bloque> {
    let archivos = &lista[desde as usize..(desde + n) as usize];
    let mut datos = Vec::with_capacity(archivos.iter().map(|a| a.tamano as usize).sum());
    for a in archivos {
        let antes = datos.len();
        File::open(&a.ruta)
            .and_then(|mut f| std::io::Read::read_to_end(&mut f, &mut datos))
            .with_context(|| FalloArchivo(a.relativa.clone()))?;
        if datos.len() - antes != a.tamano as usize {
            return Err(anyhow::anyhow!("cambió mientras se enviaba").context(FalloArchivo(a.relativa.clone())));
        }
    }
    let hash = *blake3::hash(&datos).as_bytes();
    Ok(Bloque {
        cabecera: Cabecera { archivo: desde, bloque: PAQUETE, largo: datos.len() as u32, hash },
        datos,
    })
}

fn leer_bloque(a: &ArchivoLocal, archivo: u32, bloque: u32) -> Result<Bloque> {
    let largo = largo_bloque(a.tamano, bloque) as usize;
    let mut datos = vec![0u8; largo];
    if largo > 0 {
        File::open(&a.ruta)
            .and_then(|f| disco::leer_en(&f, &mut datos, bloque as u64 * TAM_BLOQUE))
            .with_context(|| FalloArchivo(a.relativa.clone()))?;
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
    let control = OnceLock::new();
    enviar_por(op, &control).await.map_err(|e| match control.get().and_then(quinn::Connection::close_reason) {
        Some(quinn::ConnectionError::ApplicationClosed(c)) if c.error_code == CODIGO_CANCELADO.into() => {
            Rechazado(MOTIVO_CANCELADO.into()).into()
        }
        _ => e,
    })
}

/// Deja en `control` la conexión principal, para saber después por qué se cerró.
async fn enviar_por(op: OpcionesEnvio, control: &OnceLock<quinn::Connection>) -> Result<InformeEnvio> {
    let carriles = op.carriles.clamp(1, 64);
    let conexiones = op.conexiones.clamp(1, carriles);
    // Lo que no se pueda leer no impide mandar lo demás: se dice al final.
    let (mut lista, mut ilegibles) = if op.texto.is_some() { Default::default() } else { disco::recorrer_lo_legible(&op.rutas) };
    lista.retain(|a| !op.omitir.contains(&a.relativa));
    ilegibles.retain(|r| !op.omitir.contains(r));
    if lista.is_empty() {
        if let Some(f) = ilegibles.pop() {
            return Err(FalloArchivo(f).into());
        }
        if !op.omitir.is_empty() && op.texto.is_none() {
            // Se cortó justo al final: ya estaba todo entregado.
            return Ok(InformeEnvio {
                archivos: 0,
                bytes_total: 0,
                bytes_enviados: 0,
                bloques_saltados: 0,
                duracion: Duration::ZERO,
                resumen: Resumen { archivos_completos: 0, bytes_recibidos: 0 },
            });
        }
    }
    let lista = Arc::new(lista);
    let bytes_total = lista.iter().map(|a| a.tamano).sum();

    let local: SocketAddr = if op.destino.is_ipv6() {
        "[::]:0".parse()?
    } else {
        "0.0.0.0:0".parse()?
    };
    let mut endpoint = quinn::Endpoint::client(local)?;
    endpoint.set_default_client_config(tls::config_cliente(op.huella.clone(), op.identidad.as_ref())?);

    let inicio = Instant::now();
    let conn = endpoint
        .connect(op.destino, "gzdrop")?
        .await
        .context("no se pudo conectar")?;
    let _ = control.set(conn.clone());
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
        pin: op.pin.clone(),
        texto: op.texto.clone(),
        avisos: op.al_completar.is_some(),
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

    // Un texto termina aquí.
    if op.texto.is_some() {
        let resumen: Resumen = recibir_json(&mut ctl_rx).await.context("el receptor no confirmó el texto")?;
        conn.close(0u32.into(), b"fin");
        endpoint.wait_idle().await;
        return Ok(InformeEnvio {
            archivos: 0,
            bytes_total: 0,
            bytes_enviados: 0,
            bloques_saltados: 0,
            duracion: inicio.elapsed(),
            resumen,
        });
    }
    anyhow::ensure!(
        resp.completos.len() == lista.len() && resp.hechos.len() == lista.len(),
        "respuesta del receptor no válida"
    );

    // Archivos que ya están allí con el mismo tamaño: comparar el hash.
    let mut completos = resp.completos.clone();
    let mut distintos = Vec::new();
    if !resp.existentes.is_empty() {
        let (lista2, existentes) = (lista.clone(), resp.existentes.clone());
        distintos = tokio::task::spawn_blocking(move || -> Result<Vec<u32>> {
            let mut d = Vec::new();
            for (i, hash) in existentes {
                let a = lista2.get(i as usize).context("respuesta del receptor no válida")?;
                if disco::hash_archivo(&a.ruta).with_context(|| FalloArchivo(a.relativa.clone()))? != hash {
                    d.push(i);
                }
            }
            Ok(d)
        })
        .await??;
        for &i in &distintos {
            completos[i as usize] = false;
        }
    }
    enviar_json(&mut ctl_tx, &Confirmacion { distintos: distintos.clone() }).await?;
    let distintos: HashSet<u32> = distintos.into_iter().collect();

    // Lo que el receptor va confirmando. Se escucha en su propia tarea hasta que cierra.
    let mut avisos = JoinSet::new();
    if let (Some(f), true) = (op.al_completar.clone(), resp.avisos) {
        f(lista.iter().zip(&completos).filter(|(_, c)| **c).map(|(a, _)| a.relativa.clone()).collect());
        let (conn, lista) = (conn.clone(), lista.clone());
        avisos.spawn(async move {
            let Ok(mut r) = conn.accept_uni().await else { return };
            while let Ok(v) = recibir_json::<Vec<u32>>(&mut r).await {
                f(v.into_iter().filter_map(|i| lista.get(i as usize)).map(|a| a.relativa.clone()).collect());
            }
        });
    }

    // Cola de trabajo: solo los bloques que al receptor le faltan.
    let mut cola = VecDeque::new();
    let mut bloques_saltados = 0u64;
    let mut por_enviar = 0u64;
    // Paquete en curso: (primer archivo, cuántos, bytes).
    let mut paquete: Option<(u32, u32, u64)> = None;
    let cerrar = |p: &mut Option<(u32, u32, u64)>, cola: &mut VecDeque<Trabajo>| {
        if let Some((d, n, _)) = p.take() {
            cola.push_back(if n == 1 { Trabajo::Bloque(d, 0) } else { Trabajo::Paquete(d, n) });
        }
    };
    for (i, a) in lista.iter().enumerate() {
        let n = bloques_de(a.tamano);
        if completos[i] {
            bloques_saltados += n as u64;
            cerrar(&mut paquete, &mut cola);
            continue;
        }
        // Pequeño: va en un paquete con los siguientes (un archivo de un bloque no tiene medias tintas).
        if op.paquetes && a.tamano > 0 && a.tamano <= TAM_PEQUENO {
            let cabe = paquete.is_some_and(|(_, k, b)| b + a.tamano <= TAM_BLOQUE && (k as usize) < MAX_EN_PAQUETE);
            if !cabe {
                cerrar(&mut paquete, &mut cola);
            }
            let p = paquete.get_or_insert((i as u32, 0, 0));
            p.1 += 1;
            p.2 += a.tamano;
            por_enviar += a.tamano;
            continue;
        }
        cerrar(&mut paquete, &mut cola);
        let hechos: HashSet<u32> = if distintos.contains(&(i as u32)) {
            HashSet::new()
        } else {
            resp.hechos[i].iter().copied().collect()
        };
        for b in 0..n {
            if hechos.contains(&b) {
                bloques_saltados += 1;
            } else {
                cola.push_back(Trabajo::Bloque(i as u32, b));
                por_enviar += largo_bloque(a.tamano, b);
            }
        }
    }
    cerrar(&mut paquete, &mut cola);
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
            // Un archivo que falla no para a los demás.
            let mut fallo = None;
            loop {
                let siguiente = cola.lock().unwrap().pop_front();
                let Some(t) = siguiente else { break };
                let lista = lista.clone();
                let bloque = tokio::task::spawn_blocking(move || match t {
                    Trabajo::Bloque(a, b) => leer_bloque(&lista[a as usize], a, b),
                    Trabajo::Paquete(d, n) => leer_paquete(&lista, d, n),
                })
                .await?;
                match bloque {
                    Ok(b) => {
                        if tx.send(b).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        fallo.get_or_insert(e);
                    }
                }
            }
            fallo.map_or(anyhow::Ok(()), Err)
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
    let mut red_bien = true;
    while let Some(r) = tareas.join_next().await {
        red_bien &= matches!(r, Ok(Ok(())));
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
        // Si solo ha fallado leer algún archivo, los demás van de camino: se espera a que el
        // receptor los confirme antes de cerrar, para que falten solo los que de verdad fallaron.
        if red_bien {
            let _ = tokio::time::timeout(Duration::from_secs(60), async {
                let _ = recibir_json::<Resumen>(&mut ctl_rx).await;
                while avisos.join_next().await.is_some() {}
            })
            .await;
        }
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
    if let Some(f) = ilegibles.pop() {
        return Err(FalloArchivo(f).into());
    }

    Ok(InformeEnvio {
        archivos: lista.len(),
        bytes_total,
        bytes_enviados: enviados.load(Ordering::Relaxed),
        bloques_saltados,
        duracion,
        resumen,
    })
}
