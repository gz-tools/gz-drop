//! Ajustes e historial, guardados como JSON en la carpeta de configuración de la app.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Favorito {
    pub id: String,
    pub alias: String,
    /// Huella del certificado: lo que de verdad identifica al dispositivo.
    pub huella: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModoRecepcion {
    /// Preguntar siempre.
    #[default]
    Preguntar,
    /// Aceptar sin preguntar lo que venga de un favorito.
    Favoritos,
    /// Aceptar todo sin preguntar.
    Todos,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Ajustes {
    pub id: String,
    pub alias: String,
    pub carpeta: PathBuf,
    /// "sistema", "claro" u "oscuro".
    pub tema: String,
    /// "auto", "es" o "en".
    pub idioma: String,
    pub recepcion: ModoRecepcion,
    /// PIN que se pide a quien envía. Vacío: sin PIN.
    pub pin: String,
    pub favoritos: Vec<Favorito>,
    /// Cerrar la ventana la esconde en la bandeja y se sigue recibiendo.
    pub bandeja: bool,
    /// Copiar al portapapeles los textos que lleguen.
    pub copiar_textos: bool,
    /// Compartir también con quien tiene LocalSend.
    pub localsend: bool,
    /// Android: seguir recibiendo con la app cerrada (servicio con notificación fija).
    pub segundo_plano: bool,
}

impl Default for Ajustes {
    fn default() -> Self {
        Self {
            id: String::new(),
            alias: String::new(),
            carpeta: PathBuf::new(),
            tema: "sistema".into(),
            idioma: "auto".into(),
            recepcion: ModoRecepcion::Preguntar,
            pin: String::new(),
            favoritos: Vec::new(),
            bandeja: true,
            copiar_textos: false,
            localsend: true,
            segundo_plano: false,
        }
    }
}

impl Ajustes {
    pub fn es_favorito(&self, huella: Option<&str>) -> bool {
        huella.is_some_and(|h| self.favoritos.iter().any(|f| f.huella.eq_ignore_ascii_case(h)))
    }

    /// Idioma efectivo para los textos del sistema (notificaciones, bandeja).
    pub fn ingles(&self) -> bool {
        match self.idioma.as_str() {
            "en" => true,
            "es" => false,
            _ => !sys_locale_es(),
        }
    }
}

fn sys_locale_es() -> bool {
    let l = std::env::var("LANG").or_else(|_| std::env::var("LC_ALL")).unwrap_or_default();
    if !l.is_empty() {
        return l.starts_with("es");
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
        // Idioma principal: los 10 bits bajos. 0x0a = español.
        return unsafe { GetUserDefaultUILanguage() } & 0x3ff == 0x0a;
    }
    // Android no pone LANG: el idioma está en las propiedades del sistema.
    #[cfg(target_os = "android")]
    for k in ["persist.sys.locale", "ro.product.locale"] {
        if let Ok(o) = std::process::Command::new("getprop").arg(k).output() {
            let l = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !l.is_empty() {
                return l.starts_with("es");
            }
        }
    }
    #[allow(unreachable_code)]
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EntradaHistorial {
    /// Segundos desde 1970.
    pub fecha: u64,
    /// "sale" o "entra".
    pub sentido: String,
    pub dispositivo: String,
    pub archivos: usize,
    pub bytes: u64,
    /// "hecho", "rechazado", "error", "cancelado".
    pub estado: String,
    /// Primeros nombres, para reconocerlo.
    pub nombres: Vec<String>,
    /// Carpeta donde quedó lo recibido.
    pub carpeta: Option<String>,
    pub texto: Option<String>,
}

pub const MAX_HISTORIAL: usize = 300;

pub fn leer<T: DeserializeOwned>(ruta: &Path) -> Option<T> {
    fs::read(ruta).ok().and_then(|d| serde_json::from_slice(&d).ok())
}

/// Escribe en un temporal y renombra, para no dejar un JSON a medias si se corta.
pub fn escribir<T: Serialize>(ruta: &Path, v: &T) {
    if let Some(p) = ruta.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Ok(d) = serde_json::to_vec_pretty(v) {
        let tmp = ruta.with_extension("tmp");
        if fs::write(&tmp, d).is_ok() {
            let _ = fs::rename(&tmp, ruta);
        }
    }
}

/// «3,2 MB» (en inglés, «3.2 MB»): igual que `tamano` en src/dom.ts.
pub fn tamano(b: u64, ingles: bool) -> String {
    let (v, u) = match b {
        b if b >= 1_000_000_000 => (b as f64 / 1e9, "GB"),
        b if b >= 1_000_000 => (b as f64 / 1e6, "MB"),
        b if b >= 1_000 => (b as f64 / 1e3, "kB"),
        b => return format!("{b} B"),
    };
    let n = format!("{v:.1}");
    let n = n.strip_suffix(".0").unwrap_or(&n);
    format!("{} {u}", if ingles { n.to_string() } else { n.replace('.', ",") })
}

pub fn ahora() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod pruebas {
    use super::{tamano, Ajustes};

    #[test]
    fn tamanos_como_en_la_interfaz() {
        assert_eq!(tamano(900, false), "900 B");
        assert_eq!(tamano(3_240_000, false), "3,2 MB");
        assert_eq!(tamano(3_240_000, true), "3.2 MB");
        assert_eq!(tamano(30_000_000, false), "30 MB");
    }

    #[test]
    fn segundo_plano_desactivado_por_defecto() {
        assert!(!Ajustes::default().segundo_plano);
        // Ajustes de una versión anterior, sin el campo: también desactivado.
        let viejos: Ajustes = serde_json::from_str(r#"{"alias":"Móvil","recepcion":"todos"}"#).unwrap();
        assert!(!viejos.segundo_plano);
    }
}
