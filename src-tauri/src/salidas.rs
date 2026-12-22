//! Envíos de archivos sin terminar, guardados en disco: si se cortan o Android cierra la app, se
//! pueden reanudar sin volver a elegir nada, y se sabe qué archivos faltan.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::datos;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EstadoSalida {
    Enviando,
    /// Se cortó o falló: se ofrece reanudarlo, también al volver a abrir la app.
    Cortada,
    /// Cancelada o rechazada: solo se puede reintentar mientras la app siga abierta.
    Descartada,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Salida {
    pub id: u64,
    /// Id, alias, IP y huella del dispositivo de destino.
    pub dispositivo: String,
    pub alias: String,
    pub ip: String,
    pub huella: String,
    pub rutas: Vec<String>,
    /// Ruta relativa y tamaño de cada archivo.
    pub archivos: Vec<(String, u64)>,
    /// Rutas relativas que el receptor ha confirmado.
    pub hechos: HashSet<String>,
    /// El receptor confirma archivo a archivo (las versiones antiguas no).
    pub confirma: bool,
    /// Archivo que no se pudo leer.
    pub fallo: Option<String>,
    pub estado: EstadoSalida,
}

#[derive(Serialize)]
pub struct DestinoUi {
    id: String,
    alias: String,
    ip: String,
}

#[derive(Serialize)]
pub struct SalidaUi {
    id: u64,
    dispositivo: DestinoUi,
    rutas: Vec<String>,
    n: usize,
    bytes: u64,
    activa: bool,
    confirma: bool,
    /// Cuántos faltan y los primeros nombres, con el que falló delante.
    faltan: usize,
    nombres: Vec<String>,
    fallo: Option<String>,
}

const MAX_NOMBRES: usize = 200;

impl Salida {
    fn ui(&self) -> SalidaUi {
        let mut faltan: Vec<&String> = self.archivos.iter().map(|(r, _)| r).filter(|r| !self.hechos.contains(*r)).collect();
        // Uno ilegible ya al empezar no está en la lista de archivos.
        if let Some(f) = &self.fallo {
            faltan.retain(|r| *r != f);
            faltan.insert(0, f);
        }
        SalidaUi {
            id: self.id,
            dispositivo: DestinoUi { id: self.dispositivo.clone(), alias: self.alias.clone(), ip: self.ip.clone() },
            rutas: self.rutas.clone(),
            n: self.archivos.len(),
            bytes: self.archivos.iter().map(|(_, t)| t).sum(),
            activa: self.estado == EstadoSalida::Enviando,
            confirma: self.confirma,
            faltan: faltan.len(),
            nombres: faltan.into_iter().take(MAX_NOMBRES).cloned().collect(),
            fallo: self.fallo.clone(),
        }
    }
}

struct Dentro {
    lista: Vec<Salida>,
    /// Hasta cuándo no se vuelve a escribir por un archivo más.
    pausa: Instant,
}

pub struct Salidas {
    ruta: PathBuf,
    dentro: Mutex<Dentro>,
}

impl Salidas {
    /// Lo que quedó a medias la última vez que se cerró la app.
    pub fn cargar(ruta: PathBuf) -> Self {
        let mut lista: Vec<Salida> = datos::leer(&ruta).unwrap_or_default();
        lista.retain(|s| s.estado != EstadoSalida::Descartada);
        lista.iter_mut().for_each(|s| s.estado = EstadoSalida::Cortada);
        Self { ruta, dentro: Mutex::new(Dentro { lista, pausa: Instant::now() }) }
    }

    pub fn siguiente_id(&self) -> u64 {
        self.dentro.lock().unwrap().lista.iter().map(|s| s.id + 1).max().unwrap_or(1)
    }

    fn cambiar<T>(&self, f: impl FnOnce(&mut Vec<Salida>) -> T) -> T {
        let mut d = self.dentro.lock().unwrap();
        let r = f(&mut d.lista);
        datos::escribir(&self.ruta, &d.lista);
        r
    }

    /// Empieza un envío. Si continúa otro (`anterior`) al mismo dispositivo, hereda lo entregado.
    pub fn empezar(&self, mut s: Salida, anterior: Option<u64>) -> HashSet<String> {
        self.cambiar(|l| {
            if let Some(i) = l.iter().position(|x| Some(x.id) == anterior) {
                let a = l.remove(i);
                if a.huella.eq_ignore_ascii_case(&s.huella) && a.rutas == s.rutas {
                    s.hechos = a.hechos;
                    s.confirma = a.confirma;
                    // Los originales de lo ya entregado pueden no estar: valen los datos de entonces.
                    if a.archivos.len() >= s.archivos.len() {
                        s.archivos = a.archivos;
                    }
                }
            }
            let hechos = s.hechos.clone();
            l.push(s);
            hechos
        })
    }

    /// El receptor confirma archivos. Se escribe de vez en cuando: con miles de archivos no puede
    /// frenar el envío, y perder los últimos solo cuesta comprobarlos otra vez al reanudar.
    pub fn confirmar(&self, id: u64, nuevos: Vec<String>) {
        let mut d = self.dentro.lock().unwrap();
        let Some(s) = d.lista.iter_mut().find(|s| s.id == id) else { return };
        s.confirma = true;
        s.hechos.extend(nuevos);
        let ahora = Instant::now();
        if ahora >= d.pausa {
            datos::escribir(&self.ruta, &d.lista);
            d.pausa = Instant::now() + Duration::from_secs(1).max(ahora.elapsed() * 20);
        }
    }

    pub fn parar(&self, id: u64, estado: EstadoSalida, fallo: Option<String>) {
        self.cambiar(|l| {
            if let Some(s) = l.iter_mut().find(|s| s.id == id) {
                s.estado = estado;
                s.fallo = fallo;
            }
        })
    }

    pub fn quitar(&self, id: u64) {
        self.cambiar(|l| l.retain(|s| s.id != id))
    }

    pub fn una(&self, id: u64) -> Option<SalidaUi> {
        self.dentro.lock().unwrap().lista.iter().find(|s| s.id == id).map(Salida::ui)
    }

    pub fn todas(&self) -> Vec<SalidaUi> {
        self.dentro.lock().unwrap().lista.iter().filter(|s| s.estado != EstadoSalida::Descartada).map(Salida::ui).collect()
    }

    /// Rutas que aún hacen falta (en Android son copias en la caché de la app).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn rutas(&self) -> Vec<String> {
        self.dentro.lock().unwrap().lista.iter().flat_map(|s| s.rutas.clone()).collect()
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn salida(id: u64) -> Salida {
        Salida {
            id,
            dispositivo: "pc".into(),
            alias: "PC".into(),
            ip: "10.0.0.2".into(),
            huella: "aa".into(),
            rutas: vec!["/x/a.jpg".into(), "/x/b.jpg".into(), "/x/c.jpg".into()],
            archivos: ["a.jpg", "b.jpg", "c.jpg"].map(|n| (n.to_string(), 10)).into(),
            hechos: HashSet::new(),
            confirma: false,
            fallo: None,
            estado: EstadoSalida::Enviando,
        }
    }

    #[test]
    fn sobrevive_al_cierre_y_se_reanuda() {
        let ruta = std::env::temp_dir().join(format!("gzdrop-salidas-{:x}.json", rand::random::<u64>()));
        {
            let s = Salidas::cargar(ruta.clone());
            assert!(s.empezar(salida(1), None).is_empty());
            s.confirmar(1, vec!["a.jpg".into()]);
            s.empezar(salida(2), None);
            s.parar(2, EstadoSalida::Descartada, None);
            // Aquí muere el proceso, con el 1 a medias.
        }
        let s = Salidas::cargar(ruta.clone());
        assert_eq!(s.siguiente_id(), 2, "el cancelado no vuelve");
        let u = s.una(1).unwrap();
        assert!(!u.activa && u.confirma);
        assert_eq!((u.faltan, u.nombres), (2, vec!["b.jpg".to_string(), "c.jpg".into()]));

        // Se reanuda con el original de «a» ya borrado.
        let mut otra = salida(3);
        otra.archivos.remove(0);
        assert_eq!(s.empezar(otra, Some(1)), HashSet::from(["a.jpg".to_string()]));
        assert!(s.una(1).is_none());
        s.parar(3, EstadoSalida::Cortada, Some("c.jpg".into()));
        let u = s.una(3).unwrap();
        assert_eq!((u.n, u.nombres), (3, vec!["c.jpg".to_string(), "b.jpg".into()]));

        // A otro dispositivo no se le da nada por entregado.
        let mut a_otro = salida(4);
        a_otro.huella = "bb".into();
        assert!(s.empezar(a_otro, Some(3)).is_empty());
        s.quitar(4);
        assert!(s.todas().is_empty());
        let _ = std::fs::remove_file(ruta);
    }
}
