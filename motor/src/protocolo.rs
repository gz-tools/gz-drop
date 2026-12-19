use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

pub const ALPN: &[u8] = b"gzdrop/0";
pub const VERSION: u32 = 0;
/// Tamaño de bloque: unidad de envío, verificación y reanudación.
pub const TAM_BLOQUE: u64 = 1 << 20;
pub const TAM_CABECERA: usize = 44;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct EntradaManifiesto {
    /// Ruta relativa con '/' como separador.
    pub ruta: String,
    pub tamano: u64,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Manifiesto {
    pub version: u32,
    /// Identifica el envío; las conexiones extra se unen con él.
    pub sesion: u64,
    pub id_dispositivo: String,
    /// Alias de quien envía.
    pub dispositivo: String,
    pub carriles: u32,
    /// Conexiones QUIC en paralelo. Cada conexión se procesa en un núcleo,
    /// así que repartir los carriles entre varias aprovecha más CPU.
    pub conexiones: u32,
    pub archivos: Vec<EntradaManifiesto>,
}

/// Primer mensaje de cada conexión: un envío nuevo o una conexión extra de un envío en curso.
#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum Saludo {
    Manifiesto(Manifiesto),
    Union { sesion: u64 },
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Respuesta {
    pub aceptado: bool,
    pub motivo: Option<String>,
    /// Por archivo: el receptor ya lo tiene entero.
    pub completos: Vec<bool>,
    /// Por archivo: índices de bloques ya recibidos y verificados (reanudación).
    pub hechos: Vec<Vec<u32>>,
}

/// El receptor dijo que no (o no contestó a tiempo).
#[derive(Debug)]
pub struct Rechazado(pub String);

impl std::fmt::Display for Rechazado {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "el receptor rechazó el envío: {}", self.0)
    }
}

impl std::error::Error for Rechazado {}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Resumen {
    pub archivos_completos: u64,
    pub bytes_recibidos: u64,
}

/// Carriles que van por la conexión `j` (el carril `i` va por la conexión `i % conexiones`).
pub fn carriles_en(carriles: u32, conexiones: u32, j: u32) -> u32 {
    (0..carriles).filter(|i| i % conexiones == j).count() as u32
}

pub fn bloques_de(tamano: u64) -> u32 {
    if tamano == 0 {
        1
    } else {
        tamano.div_ceil(TAM_BLOQUE) as u32
    }
}

pub fn largo_bloque(tamano: u64, bloque: u32) -> u64 {
    let inicio = bloque as u64 * TAM_BLOQUE;
    tamano.saturating_sub(inicio).min(TAM_BLOQUE)
}

/// Cabecera de cada bloque en un carril: archivo, bloque, largo y hash BLAKE3.
#[derive(Clone, Copy)]
pub struct Cabecera {
    pub archivo: u32,
    pub bloque: u32,
    pub largo: u32,
    pub hash: [u8; 32],
}

impl Cabecera {
    pub fn a_bytes(&self) -> [u8; TAM_CABECERA] {
        let mut b = [0u8; TAM_CABECERA];
        b[0..4].copy_from_slice(&self.archivo.to_le_bytes());
        b[4..8].copy_from_slice(&self.bloque.to_le_bytes());
        b[8..12].copy_from_slice(&self.largo.to_le_bytes());
        b[12..44].copy_from_slice(&self.hash);
        b
    }

    pub fn de_bytes(b: &[u8; TAM_CABECERA]) -> Self {
        let u = |r: std::ops::Range<usize>| u32::from_le_bytes(b[r].try_into().unwrap());
        Self {
            archivo: u(0..4),
            bloque: u(4..8),
            largo: u(8..12),
            hash: b[12..44].try_into().unwrap(),
        }
    }
}

/// Mensajes de control: longitud u32 LE + JSON.
pub async fn enviar_json<T: Serialize>(s: &mut quinn::SendStream, v: &T) -> Result<()> {
    let datos = serde_json::to_vec(v)?;
    s.write_all(&(datos.len() as u32).to_le_bytes()).await?;
    s.write_all(&datos).await?;
    Ok(())
}

pub async fn recibir_json<T: DeserializeOwned>(r: &mut quinn::RecvStream) -> Result<T> {
    let mut largo = [0u8; 4];
    r.read_exact(&mut largo).await?;
    let n = u32::from_le_bytes(largo) as usize;
    ensure!(
        n <= 64 << 20,
        "mensaje de control demasiado grande ({n} bytes)"
    );
    let mut datos = vec![0u8; n];
    r.read_exact(&mut datos).await?;
    Ok(serde_json::from_slice(&datos)?)
}
