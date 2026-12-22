//! Compartir por enlace: un servidor HTTP mínimo en la red local para que un dispositivo
//! sin GZ Drop descargue los archivos desde el navegador. El enlace lleva un código al
//! azar, así que solo entra quien lo tiene (por el QR o porque se lo pasas).

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use anyhow::{Context, Result};
use motor::disco::{self, ArchivoLocal};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use crate::datos::tamano;

pub const PUERTO: u16 = 53320;

pub struct Enlace {
    pub url: String,
    pub qr: String,
    tarea: JoinHandle<()>,
}

impl Drop for Enlace {
    fn drop(&mut self) {
        self.tarea.abort();
    }
}

/// IP de este equipo en la red local: la de la interfaz por la que saldría a internet,
/// o la primera privada si no hay salida.
pub fn ip_local() -> IpAddr {
    let por_ruta = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip())
        .ok()
        .filter(|ip| !ip.is_unspecified() && !ip.is_loopback());
    por_ruta
        .or_else(|| {
            if_addrs::get_if_addrs().ok()?.into_iter().map(|i| i.ip()).find(|ip| match ip {
                IpAddr::V4(v) => v.is_private() && !v.is_loopback(),
                _ => false,
            })
        })
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

pub async fn compartir(rutas: Vec<PathBuf>, al_descargar: impl Fn(u64) + Send + Sync + 'static) -> Result<Enlace> {
    let archivos = Arc::new(tokio::task::spawn_blocking(move || disco::recorrer(&rutas)).await??);
    anyhow::ensure!(!archivos.is_empty(), "no hay archivos que compartir");
    let escucha = match TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], PUERTO))).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?,
    };
    let puerto = escucha.local_addr()?.port();
    let codigo = format!("{:012x}", rand::random::<u64>() & 0xffff_ffff_ffff);
    let url = format!("http://{}:{puerto}/{codigo}", ip_local());
    let qr = qrcode::QrCode::new(url.as_bytes())
        .context("no se pudo hacer el QR")?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .build();

    let descargas = Arc::new(AtomicU64::new(0));
    let al_descargar = Arc::new(al_descargar);
    let (d, cod) = (descargas, codigo.clone());
    let tarea = tokio::spawn(async move {
        while let Ok((s, _)) = escucha.accept().await {
            let (archivos, cod, d, al) = (archivos.clone(), cod.clone(), d.clone(), al_descargar.clone());
            tokio::spawn(async move {
                if let Ok(true) = atender(s, &archivos, &cod).await {
                    al(d.fetch_add(1, Ordering::Relaxed) + 1);
                }
            });
        }
    });
    Ok(Enlace { url, qr, tarea })
}

/// Devuelve si se descargó un archivo entero.
async fn atender(mut s: TcpStream, archivos: &[ArchivoLocal], codigo: &str) -> Result<bool> {
    let mut cab = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    while !cab.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut buf).await?;
        anyhow::ensure!(n > 0 && cab.len() < 16 << 10, "petición no válida");
        cab.extend_from_slice(&buf[..n]);
    }
    let linea = String::from_utf8_lossy(&cab);
    let mut partes = linea.split_whitespace();
    let (metodo, ruta) = (partes.next().unwrap_or(""), partes.next().unwrap_or(""));
    let cabeza = metodo == "HEAD";
    if metodo != "GET" && !cabeza {
        return responder(&mut s, "405 Method Not Allowed", "text/plain", b"").await.map(|_| false);
    }
    let ruta = ruta.split('?').next().unwrap_or("");
    let resto = ruta.trim_start_matches('/');
    let Some(resto) = resto.strip_prefix(codigo) else {
        return responder(&mut s, "404 Not Found", "text/plain", b"404").await.map(|_| false);
    };

    if resto.is_empty() || resto == "/" {
        let html = pagina(archivos, codigo, ingles(&linea));
        let cuerpo = if cabeza { &b""[..] } else { html.as_bytes() };
        return responder(&mut s, "200 OK", "text/html; charset=utf-8", cuerpo).await.map(|_| false);
    }

    // /<código>/f/<índice>/<nombre>
    let i: Option<usize> = resto.strip_prefix("/f/").and_then(|r| r.split('/').next()).and_then(|n| n.parse().ok());
    let Some(a) = i.and_then(|i| archivos.get(i)) else {
        return responder(&mut s, "404 Not Found", "text/plain", b"").await.map(|_| false);
    };
    let nombre = a.relativa.rsplit('/').next().unwrap_or(&a.relativa);
    let cab = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\
         Content-Disposition: attachment; filename*=UTF-8''{}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        a.tamano,
        pct(nombre)
    );
    s.write_all(cab.as_bytes()).await?;
    if cabeza {
        return Ok(false);
    }
    let mut f = tokio::fs::File::open(&a.ruta).await?;
    let copiados = tokio::io::copy_buf(&mut tokio::io::BufReader::with_capacity(1 << 20, &mut f), &mut s).await?;
    s.shutdown().await?;
    Ok(copiados == a.tamano)
}

async fn responder(s: &mut TcpStream, estado: &str, tipo: &str, cuerpo: &[u8]) -> Result<()> {
    let cab = format!(
        "HTTP/1.1 {estado}\r\nContent-Type: {tipo}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        cuerpo.len()
    );
    s.write_all(cab.as_bytes()).await?;
    s.write_all(cuerpo).await?;
    s.shutdown().await?;
    Ok(())
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// La página va en el idioma del navegador que la abre: español si es el suyo, si no inglés.
fn ingles(peticion: &str) -> bool {
    peticion
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("accept-language")))
        .is_some_and(|(_, v)| !v.trim().to_ascii_lowercase().starts_with("es"))
}

fn pagina(archivos: &[ArchivoLocal], codigo: &str, ingles: bool) -> String {
    let total: u64 = archivos.iter().map(|a| a.tamano).sum();
    let filas: String = archivos
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let nombre = a.relativa.rsplit('/').next().unwrap_or(&a.relativa);
            format!(
                r#"<li><a href="/{codigo}/f/{i}/{}" download><span>{}</span><small>{}</small></a></li>"#,
                pct(nombre),
                html(&a.relativa),
                tamano(a.tamano, ingles)
            )
        })
        .collect();
    format!(
        r#"<!doctype html><html lang="{}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>GZ Drop</title><style>
:root{{color-scheme:light dark;font:16px/1.45 system-ui,sans-serif}}
body{{margin:0;background:light-dark(#eef6ff,#0e1830);color:light-dark(#13211d,#eef6ff)}}
header{{background:#86c8ff;color:#13211d;padding:20px}}h1{{margin:0;font-size:24px}}p{{margin:4px 0 0;color:#24425f}}
ul{{list-style:none;margin:0;padding:16px;display:grid;gap:8px;max-width:760px}}
a{{display:flex;justify-content:space-between;gap:12px;padding:14px 16px;border-radius:14px;text-decoration:none;color:inherit;
background:light-dark(#fff,#17254a)}}a:focus-visible{{outline:3px solid light-dark(#1b3c8f,#86c8ff);outline-offset:2px}}
a span{{overflow-wrap:anywhere;font-weight:600}}small{{color:light-dark(#4a5a6e,#a9bcd8);flex:none}}
</style></head><body><header><h1>GZ Drop</h1><p>{} · {}. {}</p></header><ul>{filas}</ul></body></html>"#,
        if ingles { "en" } else { "es" },
        match (archivos.len(), ingles) {
            (1, false) => "1 archivo".to_string(),
            (n, false) => format!("{n} archivos"),
            (1, true) => "1 file".to_string(),
            (n, true) => format!("{n} files"),
        },
        tamano(total, ingles),
        if ingles { "Tap a file to download it." } else { "Toca un archivo para descargarlo." }
    )
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn idioma_de_la_pagina() {
        assert!(!ingles("GET / HTTP/1.1\r\nAccept-Language: es-ES,es;q=0.9\r\n\r\n"));
        assert!(ingles("GET / HTTP/1.1\r\naccept-language: en-US\r\n\r\n"));
        assert!(!ingles("GET / HTTP/1.1\r\n\r\n"));
    }

    async fn get(url: &str) -> (String, Vec<u8>) {
        let sin = url.trim_start_matches("http://");
        let (host, ruta) = sin.split_once('/').unwrap();
        let mut s = TcpStream::connect(host.replace(&ip_local().to_string(), "127.0.0.1")).await.unwrap();
        s.write_all(format!("GET /{ruta} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut r = Vec::new();
        s.read_to_end(&mut r).await.unwrap();
        let fin = r.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (String::from_utf8_lossy(&r[..fin]).into_owned(), r[fin + 4..].to_vec())
    }

    #[tokio::test]
    async fn sirve_pagina_y_archivos() {
        let dir = std::env::temp_dir().join("gzdrop-enlace-prueba");
        let _ = std::fs::create_dir_all(&dir);
        let archivo = dir.join("hola mundo.txt");
        std::fs::write(&archivo, b"contenido de prueba").unwrap();
        let descargas = Arc::new(AtomicU64::new(0));
        let d = descargas.clone();
        let e = compartir(vec![archivo], move |n| d.store(n, Ordering::Relaxed)).await.unwrap();
        assert!(e.qr.contains("<svg"));

        let (cab, cuerpo) = get(&e.url).await;
        assert!(cab.starts_with("HTTP/1.1 200"), "{cab}");
        assert!(String::from_utf8_lossy(&cuerpo).contains("hola mundo.txt"));

        let (cab, cuerpo) = get(&format!("{}/f/0/hola%20mundo.txt", e.url)).await;
        assert!(cab.contains("filename*=UTF-8''hola%20mundo.txt"), "{cab}");
        assert_eq!(cuerpo, b"contenido de prueba");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(descargas.load(Ordering::Relaxed), 1);

        // Sin el código, nada.
        let base = e.url.rsplit_once('/').unwrap().0;
        let (cab, _) = get(&format!("{base}/otro")).await;
        assert!(cab.starts_with("HTTP/1.1 404"), "{cab}");
    }
}
