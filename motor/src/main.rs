use std::{
    fs,
    io::Write,
    net::{SocketAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use motor::{
    descubrimiento::{nombre_equipo, Anuncio, Descubrimiento, TipoDispositivo},
    emisor::{self, FaseEnvio, OpcionesEnvio},
    protocolo::{self, Resumen},
    receptor::{EventoRecepcion, Receptor},
    tls,
};
use rand::{rngs::SmallRng, Rng, RngCore, SeedableRng};
use tokio::sync::mpsc::UnboundedReceiver;

#[derive(Parser)]
#[command(name = "gzdrop", about = "Prototipo del motor de GZ Drop")]
struct Cli {
    #[command(subcommand)]
    orden: Orden,
}

#[derive(Subcommand)]
enum Orden {
    /// Espera envíos y los guarda en una carpeta.
    Recibir {
        #[arg(long, default_value = "recibido")]
        carpeta: PathBuf,
        #[arg(long, default_value_t = 53318)]
        puerto: u16,
    },
    /// Muestra los dispositivos con GZ Drop en la red local.
    Dispositivos {
        #[arg(long, default_value_t = 5)]
        segundos: u64,
    },
    /// Envía archivos o carpetas a otro equipo (IP:puerto).
    Enviar {
        destino: String,
        #[arg(required = true)]
        rutas: Vec<PathBuf>,
        #[arg(long, default_value_t = 8)]
        carriles: u32,
        #[arg(long, default_value_t = 4)]
        conexiones: u32,
    },
    /// Crea datos de prueba: un archivo grande y muchos pequeños.
    Generar {
        carpeta: PathBuf,
        #[arg(long, default_value_t = 5000)]
        pequenos: u32,
        #[arg(long, default_value_t = 1024)]
        grande_mib: u64,
    },
    /// Mide el motor en este equipo (127.0.0.1): grande, pequeños y reanudación.
    Bench {
        #[arg(long)]
        carpeta: Option<PathBuf>,
        /// Combinaciones carriles×conexiones a medir.
        #[arg(long, value_delimiter = ',', default_value = "1x1,8x1,8x2,8x4,8x8")]
        configs: Vec<String>,
        #[arg(long, default_value_t = 5000)]
        pequenos: u32,
        #[arg(long, default_value_t = 1024)]
        grande_mib: u64,
    },
}

fn id_cli() -> String {
    format!("cli-{}", nombre_equipo())
}

#[tokio::main]
async fn main() -> Result<()> {
    tls::instalar_proveedor();
    match Cli::parse().orden {
        Orden::Recibir { carpeta, puerto } => recibir(carpeta, puerto).await,
        Orden::Dispositivos { segundos } => {
            let mut yo = anuncio(0, String::new());
            yo.id = format!("cli-buscar-{:x}", rand::random::<u32>());
            let d = Descubrimiento::iniciar(yo)?;
            println!("Buscando dispositivos durante {segundos} s…");
            tokio::time::sleep(Duration::from_secs(segundos)).await;
            let lista = d.dispositivos();
            if lista.is_empty() {
                println!("No se ha encontrado ninguno.");
            }
            for x in lista {
                println!("{:<24} {:?}\t{}", x.alias, x.tipo, x.direccion());
            }
            Ok(())
        }
        Orden::Enviar {
            destino,
            rutas,
            carriles,
            conexiones,
        } => {
            let destino = destino
                .to_socket_addrs()?
                .next()
                .context("destino no válido")?;
            let mut op = OpcionesEnvio::nuevas(destino, rutas, id_cli(), nombre_equipo());
            op.carriles = carriles;
            op.conexiones = conexiones;
            op.progreso = Some(Arc::new(|f| {
                if let FaseEnvio::Esperando = f {
                    println!("Esperando a que el otro equipo acepte…");
                }
            }));
            let inf = emisor::enviar(op).await?;
            println!(
                "{} archivos, {} en {:.2} s → {}/s ({} bloques ya estaban)",
                inf.archivos,
                mib(inf.bytes_enviados),
                inf.duracion.as_secs_f64(),
                mib(velocidad(inf.bytes_enviados, inf.duracion)),
                inf.bloques_saltados
            );
            Ok(())
        }
        Orden::Generar {
            carpeta,
            pequenos,
            grande_mib,
        } => generar(&carpeta, pequenos, grande_mib),
        Orden::Bench {
            carpeta,
            configs,
            pequenos,
            grande_mib,
        } => {
            let carpeta = carpeta.unwrap_or_else(|| std::env::temp_dir().join("gzdrop-bench"));
            let configs = configs
                .iter()
                .map(|s| {
                    let (c, k) = s
                        .split_once('x')
                        .context("formato: CARRILESxCONEXIONES, p. ej. 8x4")?;
                    Ok((c.trim().parse()?, k.trim().parse()?))
                })
                .collect::<Result<Vec<(u32, u32)>>>()?;
            bench(&carpeta, &configs, pequenos, grande_mib).await
        }
    }
}

fn anuncio(puerto: u16, huella: String) -> Anuncio {
    Anuncio {
        app: "gzdrop".into(),
        version: protocolo::VERSION,
        id: id_cli(),
        alias: format!("{} (CLI)", nombre_equipo()),
        tipo: TipoDispositivo::Escritorio,
        puerto,
        huella,
        responder: false,
    }
}

async fn recibir(carpeta: PathBuf, puerto: u16) -> Result<()> {
    fs::create_dir_all(&carpeta)?;
    let (r, mut eventos) =
        Receptor::nuevo(SocketAddr::from(([0, 0, 0, 0], puerto)), carpeta.clone())?;
    tokio::spawn(r.clone().servir());
    let _anuncio = Descubrimiento::iniciar(anuncio(r.direccion().port(), r.huella.clone()))?;
    println!(
        "Recibiendo en {} → {} (acepta todo)",
        r.direccion(),
        carpeta.display()
    );
    println!("Huella del certificado: {}", &r.huella[..16]);
    let mut inicios = std::collections::HashMap::new();
    while let Some(ev) = eventos.recv().await {
        match ev {
            EventoRecepcion::Solicitud(s) => {
                println!(
                    "{} ({}) envía {} archivos, {}",
                    s.de,
                    s.ip,
                    s.archivos.len(),
                    mib(s.total)
                );
                inicios.insert(s.id, Instant::now());
                let _ = s.responder.send(true);
            }
            EventoRecepcion::Terminado { id, resultado } => {
                let t = inicios
                    .remove(&id)
                    .map(|i| i.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                match resultado {
                    Ok(res) => println!(
                        "  Recibidos {} archivos, {} en {t:.2} s",
                        res.archivos_completos,
                        mib(res.bytes_recibidos)
                    ),
                    Err(e) => println!("  Envío fallido: {e}"),
                }
            }
            EventoRecepcion::Progreso { .. } => {}
        }
    }
    Ok(())
}

fn generar(carpeta: &Path, pequenos: u32, grande_mib: u64) -> Result<()> {
    let mut rng = SmallRng::seed_from_u64(0x6a5d);
    fs::create_dir_all(carpeta)?;

    let grande = carpeta.join("grande.bin");
    if fs::metadata(&grande).map(|m| m.len()).unwrap_or(0) != grande_mib << 20 {
        print!("Generando grande.bin ({grande_mib} MiB)… ");
        std::io::stdout().flush()?;
        let mut f = std::io::BufWriter::with_capacity(4 << 20, fs::File::create(&grande)?);
        let mut buf = vec![0u8; 1 << 20];
        for _ in 0..grande_mib {
            rng.fill_bytes(&mut buf);
            f.write_all(&buf)?;
        }
        f.flush()?;
        println!("hecho");
    }

    let dir = carpeta.join("pequenos");
    let existentes = walkdir::WalkDir::new(&dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .count();
    if existentes != pequenos as usize {
        let _ = fs::remove_dir_all(&dir);
        print!("Generando {pequenos} archivos pequeños (1–64 KiB)… ");
        std::io::stdout().flush()?;
        let mut buf = vec![0u8; 64 << 10];
        for i in 0..pequenos {
            let sub = dir.join(format!("carpeta_{:02}", i % 50));
            fs::create_dir_all(&sub)?;
            let n = rng.gen_range(1024..=64 << 10);
            rng.fill_bytes(&mut buf[..n]);
            fs::write(sub.join(format!("archivo_{i:05}.bin")), &buf[..n])?;
        }
        println!("hecho");
    }
    Ok(())
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1 << 20) as f64)
}

fn velocidad(bytes: u64, d: Duration) -> u64 {
    (bytes as f64 / d.as_secs_f64().max(1e-9)) as u64
}

fn contar(dir: &Path) -> (usize, u64) {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .fold((0, 0), |(n, b), e| {
            (n + 1, b + e.metadata().map(|m| m.len()).unwrap_or(0))
        })
}

fn hash_archivo(p: &Path) -> Result<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    h.update_reader(fs::File::open(p)?)?;
    Ok(h.finalize())
}

/// Receptor local para pruebas: acepta todo y devuelve el resultado de cada envío.
struct ReceptorPrueba {
    receptor: Arc<Receptor>,
    eventos: UnboundedReceiver<EventoRecepcion>,
}

impl ReceptorPrueba {
    fn nuevo(destino: &Path) -> Result<Self> {
        let (receptor, eventos) = Receptor::nuevo("127.0.0.1:0".parse()?, destino.to_path_buf())?;
        tokio::spawn(receptor.clone().servir());
        Ok(Self { receptor, eventos })
    }

    async fn fin(&mut self) -> Result<Resumen> {
        while let Some(ev) = self.eventos.recv().await {
            match ev {
                EventoRecepcion::Solicitud(s) => {
                    let _ = s.responder.send(true);
                }
                EventoRecepcion::Terminado { resultado, .. } => {
                    return resultado.map_err(anyhow::Error::msg)
                }
                EventoRecepcion::Progreso { .. } => {}
            }
        }
        bail!("el receptor se ha cerrado")
    }
}

impl Drop for ReceptorPrueba {
    fn drop(&mut self) {
        self.receptor.cerrar();
    }
}

async fn envio_local(
    rp: &mut ReceptorPrueba,
    ruta: &Path,
    (carriles, conexiones): (u32, u32),
    cortar_tras: Option<u64>,
) -> (Result<emisor::InformeEnvio>, Result<Resumen>) {
    let destino = SocketAddr::from(([127, 0, 0, 1], rp.receptor.direccion().port()));
    let mut op =
        OpcionesEnvio::nuevas(destino, vec![ruta.to_path_buf()], id_cli(), nombre_equipo());
    op.carriles = carriles;
    op.conexiones = conexiones;
    op.cortar_tras = cortar_tras;
    tokio::join!(emisor::enviar(op), rp.fin())
}

async fn bench(
    carpeta: &Path,
    configs: &[(u32, u32)],
    pequenos: u32,
    grande_mib: u64,
) -> Result<()> {
    let datos = carpeta.join("datos");
    let destino = carpeta.join("recibido");
    generar(&datos, pequenos, grande_mib)?;

    println!("\nEscenario          carr×con   tiempo     velocidad      archivos/s");
    println!("────────────────────────────────────────────────────────────────────");
    for (nombre, ruta) in [
        ("1 archivo grande", datos.join("grande.bin")),
        ("muchos pequeños", datos.join("pequenos")),
    ] {
        let (n_origen, bytes_origen) = if ruta.is_file() {
            (1, fs::metadata(&ruta)?.len())
        } else {
            contar(&ruta)
        };
        for &c in configs {
            let _ = fs::remove_dir_all(&destino);
            fs::create_dir_all(&destino)?;
            let mut rp = ReceptorPrueba::nuevo(&destino)?;
            let (e, r) = envio_local(&mut rp, &ruta, c, None).await;
            let inf = e?;
            r?;
            let (n, b) = contar(&destino);
            ensure!(
                n == n_origen && b == bytes_origen,
                "verificación fallida: {n} archivos / {b} bytes recibidos"
            );
            let s = inf.duracion.as_secs_f64();
            println!(
                "{:<18} {:>8} {:>8.2} s {:>10}/s {:>12.0}",
                nombre,
                format!("{}×{}", c.0, c.1),
                s,
                mib(velocidad(inf.bytes_enviados, inf.duracion)),
                n as f64 / s
            );
        }
    }

    // Reanudación: cortar a mitad y volver a enviar.
    let c = (8, 4);
    let grande = datos.join("grande.bin");
    let tam = fs::metadata(&grande)?.len();
    let _ = fs::remove_dir_all(&destino);
    fs::create_dir_all(&destino)?;
    let mut rp = ReceptorPrueba::nuevo(&destino)?;
    let (e, r) = envio_local(&mut rp, &grande, c, Some(tam / 2)).await;
    ensure!(
        e.is_err() && r.is_err(),
        "el corte de prueba no interrumpió el envío"
    );
    let (e, r) = envio_local(&mut rp, &grande, c, None).await;
    let inf = e?;
    r?;
    let ok = hash_archivo(&grande)? == hash_archivo(&destino.join("grande.bin"))?;
    println!("\nReanudación: corte al 50 %, segundo envío mandó {} de {} ({} bloques reaprovechados) en {:.2} s. Archivo final idéntico: {}",
        mib(inf.bytes_enviados), mib(tam), inf.bloques_saltados, inf.duracion.as_secs_f64(), if ok { "sí" } else { "NO" });
    ensure!(ok, "el archivo reanudado no coincide con el original");

    let _ = fs::remove_dir_all(&destino);
    println!(
        "\nDatos de prueba en {} (bórralos cuando quieras).",
        datos.display()
    );
    Ok(())
}
