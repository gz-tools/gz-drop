use std::{
    collections::HashSet,
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, Result};

/// Archivo a enviar: ruta absoluta, ruta relativa (con '/') y tamaño.
#[derive(Debug, Clone)]
pub struct ArchivoLocal {
    pub ruta: PathBuf,
    pub relativa: String,
    pub tamano: u64,
}

/// Archivo que no se ha podido leer al enviar: va como contexto del error, para poder decir cuál.
#[derive(Debug)]
pub struct FalloArchivo(pub String);

impl std::fmt::Display for FalloArchivo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no se puede leer {}", self.0)
    }
}

impl std::error::Error for FalloArchivo {}

/// «foto.jpg» → «foto (n).jpg».
fn numerado(nombre: &str, n: u32) -> String {
    let p = Path::new(nombre);
    let base = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    format!("{base} ({n}){ext}")
}

/// Recorre archivos y carpetas. Una carpeta conserva su nombre y su estructura.
/// Dos elegidos con el mismo nombre no pueden acabar en el mismo sitio: el segundo se numera
/// (sin mirar mayúsculas, que en Windows son el mismo archivo).
pub fn recorrer(rutas: &[PathBuf]) -> Result<Vec<ArchivoLocal>> {
    let (lista, fallos) = recorrer_lo_legible(rutas);
    match fallos.into_iter().next() {
        Some(f) => Err(FalloArchivo(f).into()),
        None => Ok(lista),
    }
}

/// Como `recorrer`, pero sigue con los demás si alguno no se puede leer y dice cuáles.
/// Los nombres son los mismos falte lo que falte: de ellos depende saber qué se envió ya.
pub fn recorrer_lo_legible(rutas: &[PathBuf]) -> (Vec<ArchivoLocal>, Vec<String>) {
    let mut lista = Vec::new();
    let mut fallos = Vec::new();
    let mut usados = HashSet::new();
    for r in rutas {
        let original = r.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let nombre = std::iter::once(original.clone())
            .chain((1..).map(|n| numerado(&original, n)))
            .find(|n| usados.insert(n.to_lowercase()))
            .expect("siempre hay un nombre libre");
        let Ok(meta) = std::fs::metadata(r) else {
            fallos.push(nombre);
            continue;
        };
        if meta.is_file() {
            lista.push(ArchivoLocal {
                ruta: r.clone(),
                relativa: nombre,
                tamano: meta.len(),
            });
            continue;
        }
        for e in walkdir::WalkDir::new(r).sort_by_file_name() {
            let relativa = |p: &Path| {
                (!nombre.is_empty())
                    .then(|| nombre.clone().into())
                    .into_iter()
                    .chain(p.strip_prefix(r).unwrap_or(p).components().map(|c| c.as_os_str().to_string_lossy()))
                    .collect::<Vec<_>>()
                    .join("/")
            };
            let e = match e {
                Ok(e) if !e.file_type().is_file() => continue,
                Ok(e) => e,
                Err(e) => {
                    fallos.push(relativa(e.path().unwrap_or(r)));
                    continue;
                }
            };
            match e.metadata() {
                Ok(m) => lista.push(ArchivoLocal { ruta: e.path().to_path_buf(), relativa: relativa(e.path()), tamano: m.len() }),
                Err(_) => fallos.push(relativa(e.path())),
            }
        }
    }
    (lista, fallos)
}

/// Une una ruta recibida a la carpeta destino sin dejar que se salga de ella.
pub fn ruta_segura(base: &Path, relativa: &str) -> Result<PathBuf> {
    let mut p = base.to_path_buf();
    for parte in relativa.split('/') {
        let valida = !parte.is_empty()
            && parte != "."
            && parte != ".."
            && !parte.contains(['\\', ':', '\0'])
            && matches!(
                Path::new(parte).components().next(),
                Some(Component::Normal(_))
            );
        if !valida {
            bail!("ruta no permitida: {relativa:?}");
        }
        p.push(parte);
    }
    Ok(p)
}

pub fn con_sufijo(p: &Path, sufijo: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(sufijo);
    PathBuf::from(s)
}

/// «foto.jpg» → «foto (1).jpg», «foto (2).jpg»… el primero que no exista.
/// Un `.gzpart` de ese nombre no cuenta como ocupado: si coincide, se retoma.
pub fn nombre_libre(p: &Path) -> PathBuf {
    let padre = p.parent().unwrap_or(Path::new(""));
    let nombre = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (1..)
        .map(|n| padre.join(numerado(&nombre, n)))
        .find(|c| !c.exists())
        .expect("siempre hay un nombre libre")
}

/// Hash BLAKE3 de un archivo entero, en hexadecimal.
pub fn hash_archivo(p: &Path) -> io::Result<String> {
    let mut h = blake3::Hasher::new();
    h.update_reader(File::open(p)?)?;
    Ok(h.finalize().to_hex().to_string())
}

pub fn leer_en(f: &File, buf: &mut [u8], pos: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        f.read_exact_at(buf, pos)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut hecho = 0;
        while hecho < buf.len() {
            let n = f.seek_read(&mut buf[hecho..], pos + hecho as u64)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            hecho += n;
        }
        Ok(())
    }
}

pub fn escribir_en(f: &File, buf: &[u8], pos: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        f.write_all_at(buf, pos)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut hecho = 0;
        while hecho < buf.len() {
            let n = f.seek_write(&buf[hecho..], pos + hecho as u64)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            hecho += n;
        }
        Ok(())
    }
}
