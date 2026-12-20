//! Descubrimiento de dispositivos en la red local.
//!
//! Cada dispositivo anuncia quién es (id, alias, tipo, puerto de recepción y huella)
//! por multicast y por broadcast cada pocos segundos. Al arrancar pide respuesta,
//! y quien lo oye le contesta directamente, así que aparece en la lista al momento.
//! Si la red bloquea el multicast, `sondear(ip)` pregunta a una IP concreta.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{net::UdpSocket, sync::watch};

pub const GRUPO: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 168);
pub const PUERTO_DESCUBRIMIENTO: u16 = 53319;
const CADA: Duration = Duration::from_secs(4);
const CADUCA: Duration = Duration::from_secs(14);

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TipoDispositivo {
    Escritorio,
    Portatil,
    Movil,
    Tablet,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Anuncio {
    pub app: String,
    pub version: u32,
    pub id: String,
    pub alias: String,
    pub tipo: TipoDispositivo,
    pub puerto: u16,
    pub huella: String,
    /// Pide a quien lo oiga que conteste directamente.
    pub responder: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DispositivoCercano {
    pub id: String,
    pub alias: String,
    pub tipo: TipoDispositivo,
    pub ip: IpAddr,
    pub puerto: u16,
    pub huella: String,
}

impl DispositivoCercano {
    pub fn direccion(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.puerto)
    }
}

/// Una tarjeta de red (Wi‑Fi, cable, VirtualBox, VPN…) con su propio socket de envío.
/// Así el anuncio sale por todas, no solo por la que Windows elija.
struct Interfaz {
    socket: Arc<UdpSocket>,
    broadcast: Ipv4Addr,
    escucha: tokio::task::JoinHandle<()>,
}

pub struct Descubrimiento {
    /// Puerto común 53319: recibe anuncios por multicast y broadcast.
    comun: Arc<UdpSocket>,
    interfaces: Mutex<HashMap<Ipv4Addr, Interfaz>>,
    yo: RwLock<Anuncio>,
    vistos: Mutex<HashMap<String, (DispositivoCercano, Instant)>>,
    cambios: watch::Sender<Vec<DispositivoCercano>>,
}

fn socket_comun() -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PUERTO_DESCUBRIMIENTO).into())?;
    let _ = s.join_multicast_v4(&GRUPO, &Ipv4Addr::UNSPECIFIED);
    Ok(UdpSocket::from_std(s.into())?)
}

/// Socket ligado a una interfaz, en un puerto libre: las respuestas directas llegan
/// aquí sin competir con otros programas por el puerto común.
fn socket_interfaz(ip: Ipv4Addr) -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.set_multicast_if_v4(&ip)?;
    s.set_multicast_loop_v4(true)?;
    s.set_multicast_ttl_v4(1)?;
    s.bind(&SocketAddrV4::new(ip, 0).into())?;
    Ok(UdpSocket::from_std(s.into())?)
}

/// IPv4 de las interfaces activas (sin loopback), con su dirección de broadcast.
fn interfaces_v4() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let Ok(lista) = if_addrs::get_if_addrs() else {
        return vec![];
    };
    lista
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_link_local() => {
                Some((v4.ip, v4.broadcast.unwrap_or(Ipv4Addr::BROADCAST)))
            }
            _ => None,
        })
        .collect()
}

async fn escuchar(debil: std::sync::Weak<Descubrimiento>, socket: Arc<UdpSocket>) {
    let mut buf = vec![0u8; 2048];
    loop {
        let r = tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf)).await;
        let Some(d) = debil.upgrade() else { break };
        if let Ok(Ok((n, origen))) = r {
            d.procesar(&buf[..n], origen, &socket).await;
        }
    }
}

impl Descubrimiento {
    /// Empieza a anunciarse y a escuchar. Las tareas viven mientras viva el `Arc`.
    pub fn iniciar(yo: Anuncio) -> Result<Arc<Self>> {
        let (cambios, _) = watch::channel(Vec::new());
        let d = Arc::new(Self {
            comun: Arc::new(socket_comun()?),
            interfaces: Mutex::new(HashMap::new()),
            yo: RwLock::new(yo),
            vistos: Mutex::new(HashMap::new()),
            cambios,
        });
        d.refrescar_interfaces();
        tokio::spawn(escuchar(Arc::downgrade(&d), d.comun.clone()));

        let debil = Arc::downgrade(&d);
        tokio::spawn(async move {
            let mut primera = true;
            loop {
                let Some(d) = debil.upgrade() else { break };
                if !primera {
                    d.refrescar_interfaces();
                }
                let _ = d.anunciar(primera).await;
                d.caducar();
                primera = false;
                drop(d);
                tokio::time::sleep(CADA).await;
            }
        });
        Ok(d)
    }

    /// Altas y bajas de interfaces (cambiar de Wi‑Fi, conectar el cable, una VPN…).
    fn refrescar_interfaces(self: &Arc<Self>) {
        let actuales = interfaces_v4();
        let mut mapa = self.interfaces.lock().unwrap();
        mapa.retain(|ip, i| {
            let sigue = actuales.iter().any(|(a, _)| a == ip);
            if !sigue {
                i.escucha.abort();
            }
            sigue
        });
        for (ip, broadcast) in actuales {
            if mapa.contains_key(&ip) {
                continue;
            }
            let Ok(socket) = socket_interfaz(ip) else {
                continue;
            };
            let socket = Arc::new(socket);
            let _ = self.comun.join_multicast_v4(GRUPO, ip);
            let escucha = tokio::spawn(escuchar(Arc::downgrade(self), socket.clone()));
            depurar(|| format!("interfaz {ip} (broadcast {broadcast})"));
            mapa.insert(
                ip,
                Interfaz {
                    socket,
                    broadcast,
                    escucha,
                },
            );
        }
    }

    fn sockets(&self) -> Vec<(Arc<UdpSocket>, Ipv4Addr)> {
        let v: Vec<_> = self
            .interfaces
            .lock()
            .unwrap()
            .values()
            .map(|i| (i.socket.clone(), i.broadcast))
            .collect();
        if v.is_empty() {
            vec![(self.comun.clone(), Ipv4Addr::BROADCAST)]
        } else {
            v
        }
    }

    pub fn suscribir(&self) -> watch::Receiver<Vec<DispositivoCercano>> {
        self.cambios.subscribe()
    }

    pub fn dispositivos(&self) -> Vec<DispositivoCercano> {
        self.cambios.borrow().clone()
    }

    pub fn yo(&self) -> Anuncio {
        self.yo.read().unwrap().clone()
    }

    /// Cambia lo que se anuncia (alias, puerto…) y lo anuncia ya.
    pub async fn actualizar(&self, f: impl FnOnce(&mut Anuncio)) {
        f(&mut self.yo.write().unwrap());
        let _ = self.anunciar(false).await;
    }

    /// Pregunta directamente a una IP (para redes que bloquean multicast y broadcast).
    pub async fn sondear(&self, ip: IpAddr) -> Result<()> {
        let datos = self.mensaje(true)?;
        let destino = SocketAddr::new(ip, PUERTO_DESCUBRIMIENTO);
        let mut alguno = false;
        let mut error = None;
        for (s, _) in self.sockets() {
            match s.send_to(&datos, destino).await {
                Ok(_) => alguno = true,
                Err(e) => error = Some(e),
            }
        }
        // Último recurso: el socket común, sin interfaz fija (el sistema elige la ruta).
        if !alguno {
            match self.comun.send_to(&datos, destino).await {
                Ok(_) => alguno = true,
                Err(e) => error = Some(e),
            }
        }
        if !alguno {
            anyhow::bail!("no se pudo enviar a {ip}: {}", error.map(|e| e.to_string()).unwrap_or_default());
        }
        Ok(())
    }

    fn mensaje(&self, responder: bool) -> Result<Vec<u8>> {
        let mut a = self.yo.read().unwrap().clone();
        a.responder = responder;
        Ok(serde_json::to_vec(&a)?)
    }

    async fn anunciar(&self, responder: bool) -> Result<()> {
        let datos = self.mensaje(responder)?;
        for (s, broadcast) in self.sockets() {
            let r1 = s
                .send_to(&datos, SocketAddrV4::new(GRUPO, PUERTO_DESCUBRIMIENTO))
                .await;
            let r2 = s
                .send_to(&datos, SocketAddrV4::new(broadcast, PUERTO_DESCUBRIMIENTO))
                .await;
            depurar(|| {
                format!(
                    "anuncio por {:?} (responder={responder}): multicast {}, broadcast {broadcast} {}",
                    s.local_addr().ok(),
                    r1.is_ok(),
                    r2.is_ok()
                )
            });
        }
        Ok(())
    }

    async fn procesar(&self, datos: &[u8], origen: SocketAddr, por: &UdpSocket) {
        depurar(|| format!("recibido de {origen}: {}", String::from_utf8_lossy(datos)));
        let Ok(a) = serde_json::from_slice::<Anuncio>(datos) else {
            return;
        };
        if a.app != "gzdrop" || a.id == self.yo.read().unwrap().id {
            return;
        }
        if a.responder {
            // Al puerto exacto de quien pregunta: su socket de interfaz.
            if let Ok(r) = self.mensaje(false) {
                let _ = por.send_to(&r, origen).await;
            }
        }
        let d = DispositivoCercano {
            id: a.id.clone(),
            alias: a.alias,
            tipo: a.tipo,
            ip: origen.ip(),
            puerto: a.puerto,
            huella: a.huella,
        };
        let cambio = {
            let mut v = self.vistos.lock().unwrap();
            let antes = v.insert(a.id, (d.clone(), Instant::now()));
            antes.map(|(x, _)| x) != Some(d)
        };
        if cambio {
            self.publicar();
        }
    }

    fn caducar(&self) {
        let quitado = {
            let mut v = self.vistos.lock().unwrap();
            let antes = v.len();
            v.retain(|_, (_, t)| t.elapsed() < CADUCA);
            v.len() != antes
        };
        if quitado {
            self.publicar();
        }
    }

    fn publicar(&self) {
        let mut lista: Vec<_> = self
            .vistos
            .lock()
            .unwrap()
            .values()
            .map(|(d, _)| d.clone())
            .collect();
        lista.sort_by(|a, b| a.alias.to_lowercase().cmp(&b.alias.to_lowercase()));
        self.cambios.send_replace(lista);
    }
}

/// Trazas con la variable de entorno `GZDROP_DEPURAR`.
fn depurar(f: impl FnOnce() -> String) {
    if std::env::var_os("GZDROP_DEPURAR").is_some() {
        eprintln!("[descubrimiento] {}", f());
    }
}

/// Nombre del equipo para el alias por defecto.
pub fn nombre_equipo() -> String {
    let n = gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_string();
    if n.is_empty() {
        "Mi equipo".into()
    } else {
        n
    }
}
