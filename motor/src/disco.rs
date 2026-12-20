use std::{
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, Context, Result};

/// Archivo a enviar: ruta absoluta, ruta relativa (con '/') y tamaño.
#[derive(Debug, Clone)]
pub struct ArchivoLocal {
    pub ruta: PathBuf,
    pub relativa: String,
    pub tamano: u64,
}

/// Recorre archivos y carpetas. Una carpeta conserva su nombre y su estructura.
pub fn recorrer(rutas: &[PathBuf]) -> Result<Vec<ArchivoLocal>> {
    let mut lista = Vec::new();
    for r in rutas {
        let meta =
            std::fs::metadata(r).with_context(|| format!("no se puede leer {}", r.display()))?;
        if meta.is_file() {
            let nombre = r
                .file_name()
                .context("ruta sin nombre")?
                .to_string_lossy()
                .into_owned();
            lista.push(ArchivoLocal {
                ruta: r.clone(),
                relativa: nombre,
                tamano: meta.len(),
            });
            continue;
        }
        let base = r.parent().unwrap_or(Path::new(""));
        for e in walkdir::WalkDir::new(r).sort_by_file_name() {
            let e = e?;
            if !e.file_type().is_file() {
                continue;
            }
            let rel = e.path().strip_prefix(base)?;
            let relativa = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            lista.push(ArchivoLocal {
                ruta: e.path().to_path_buf(),
                relativa,
                tamano: e.metadata()?.len(),
            });
        }
    }
    Ok(lista)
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
    let base = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..)
        .map(|n| padre.join(format!("{base} ({n}){ext}")))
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
