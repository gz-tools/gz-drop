use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

pub const ALPN: &[u8] = b"gzdrop/1";
pub const VERSION: u32 = 1;
/// TamaÃ±o de bloque: unidad de envÃ­o, verificaciÃ³n y reanudaciÃ³n.
pub const TAM_BLOQUE: u64 = 1 << 20;
pub const TAM_CABECERA: usize = 44;
/// `bloque` de una cabecera de paquete: varios archivos pequeños enteros, uno tras otro.
pub const PAQUETE: u32 = u32::MAX;
/// Archivos de hasta este tamaño viajan en paquetes.
pub const TAM_PEQUENO: u64 = 256 << 10;
/// Archivos como máximo en un paquete.
pub const MAX_EN_PAQUETE: usize = 256;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct EntradaManifiesto {
    /// Ruta relativa con '/' como separador.
    pub ruta: String,
    pub tamano: u64,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Manifiesto {
    pub version: u32,
    /// Identifica el envÃ­o; las conexiones extra se unen con Ã©l.
    pub sesion: u64,
    pub id_dispositivo: String,
    /// Alias de quien envÃ­a.
    pub dispositivo: String,
    pub carriles: u32,
    /// Conexiones QUIC en paralelo. Cada conexiÃ³n se procesa en un nÃºcleo,
    /// asÃ­ que repartir los carriles entre varias aprovecha mÃ¡s CPU.
    pub conexiones: u32,
    pub archivos: Vec<EntradaManifiesto>,
    /// PIN que pide el receptor, si lo tiene puesto.
    #[serde(default)]
    pub pin: Option<String>,
    /// Envío de un texto en vez de archivos.
    #[serde(default)]
    pub texto: Option<String>,
    /// Pide al receptor que vaya diciendo qué archivos tiene ya enteros.
    #[serde(default)]
    pub avisos: bool,
}

/// Primer mensaje de cada conexiÃ³n: un envÃ­o nuevo o una conexiÃ³n extra de un envÃ­o en curso.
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
    /// Por archivo: Ã­ndices de bloques ya recibidos y verificados (reanudaciÃ³n).
    pub hechos: Vec<Vec<u32>>,
    /// Archivos que ya existen con el mismo nombre y tamaño: índice y hash BLAKE3 del que hay.
    /// Quien envía compara con el suyo y contesta con una `Confirmacion`.
    #[serde(default)]
    pub existentes: Vec<(u32, String)>,
    /// El receptor irá mandando, por un stream aparte, los índices de los archivos ya enteros
    /// (`Vec<u32>` cada vez). Los receptores antiguos no lo hacen.
    #[serde(default)]
    pub avisos: bool,
}

/// Tras la `Respuesta`: de los `existentes`, cuáles son distintos. El receptor los guarda
/// con otro nombre («foto (1).jpg») y quien envía los manda enteros.
#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Confirmacion {
    pub distintos: Vec<u32>,
}

/// Motivos de rechazo que entiende quien envía.
pub const MOTIVO_RECHAZADO: &str = "rechazado";
pub const MOTIVO_PIN: &str = "pin";
/// Quien recibe ha cancelado con el envío ya empezado.
pub const MOTIVO_CANCELADO: &str = "cancelado";
/// Código con el que se cierran las conexiones en ese caso.
pub const CODIGO_CANCELADO: u32 = 3;
/// Código con el que se cierra un envío que quedó colgado cuando el mismo dispositivo lo repite.
pub const CODIGO_RELEVADO: u32 = 4;

/// El receptor dijo que no (o no contestÃ³ a tiempo).
#[derive(Debug)]
pub struct Rechazado(pub String);

impl std::fmt::Display for Rechazado {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "el receptor rechazÃ³ el envÃ­o: {}", self.0)
    }
}

impl std::error::Error for Rechazado {}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Resumen {
    pub archivos_completos: u64,
    pub bytes_recibidos: u64,
}

/// Carriles que van por la conexiÃ³n `j` (el carril `i` va por la conexiÃ³n `i % conexiones`).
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
