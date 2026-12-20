//! Archivos en Android. El selector y "Compartir" desde otras apps dan direcciones `content://`,
//! que no son rutas: se piden al ContentResolver por JNI (nombre y descriptor de archivo) y se
//! copian a la caché de la app, desde donde el motor los envía como cualquier otro archivo.

use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};

use jni::objects::{JObject, JObjectArray, JString, JValue};
use jni::JNIEnv;
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;

/// Lo que llegó con "Compartir" desde otra app.
#[derive(Default, serde::Serialize)]
pub struct Compartido {
    pub rutas: Vec<String>,
    pub texto: Option<String>,
}

struct Abierto {
    nombre: String,
    fd: i32,
}

/// Ejecuta `f` en el hilo de Android con el entorno JNI y la actividad, y espera su resultado.
async fn con_actividad<T, F>(app: &AppHandle, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&mut JNIEnv, &JObject) -> T + Send + 'static,
{
    let w = app.get_webview_window("main").ok_or("sin ventana")?;
    let (tx, rx) = oneshot::channel();
    w.with_webview(move |pw| {
        pw.jni_handle().exec(move |env, actividad, _| {
            let _ = tx.send(f(env, actividad));
        })
    })
    .map_err(|e| e.to_string())?;
    rx.await.map_err(|_| "Android no respondió".to_string())
}

/// Si una llamada de Java lanza una excepción, hay que limpiarla antes de seguir usando JNI.
fn limpiar<T>(env: &mut JNIEnv, r: jni::errors::Result<T>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_describe();
                let _ = env.exception_clear();
            }
            eprintln!("JNI: {e}");
            None
        }
    }
}

fn abrir(env: &mut JNIEnv, actividad: &JObject, uri: &str) -> jni::errors::Result<Abierto> {
    let s = env.new_string(uri)?;
    let uri = env
        .call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&s)])?
        .l()?;
    let resolver = env
        .call_method(actividad, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?
        .l()?;

    // Nombre visible del archivo (OpenableColumns.DISPLAY_NAME).
    let mut nombre = String::new();
    let columna = env.new_string("_display_name")?;
    let columnas = env.new_object_array(1, "java/lang/String", &columna)?;
    let nulo = JObject::null();
    let cursor = env
        .call_method(
            &resolver,
            "query",
            "(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;",
            &[JValue::Object(&uri), JValue::Object(&columnas), JValue::Object(&nulo), JValue::Object(&nulo), JValue::Object(&nulo)],
        )?
        .l()?;
    if !cursor.is_null() {
        if env.call_method(&cursor, "moveToFirst", "()Z", &[])?.z()? {
            let n = env.call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[JValue::Int(0)])?.l()?;
            if !n.is_null() {
                nombre = env.get_string(&JString::from(n))?.into();
            }
        }
        env.call_method(&cursor, "close", "()V", &[])?;
    }

    let modo = env.new_string("r")?;
    let pfd = env
        .call_method(
            &resolver,
            "openFileDescriptor",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
            &[JValue::Object(&uri), JValue::Object(&modo)],
        )?
        .l()?;
    // detachFd: el descriptor pasa a ser nuestro y lo cierra el File de Rust.
    let fd = env.call_method(&pfd, "detachFd", "()I", &[])?.i()?;
    Ok(Abierto { nombre, fd })
}

fn carpeta_envio(app: &AppHandle) -> PathBuf {
    app.path().app_cache_dir().unwrap_or_else(|_| std::env::temp_dir()).join("enviar")
}

/// Al arrancar se borran las copias de la vez anterior.
pub fn limpiar_cache(app: &AppHandle) {
    let _ = std::fs::remove_dir_all(carpeta_envio(app));
}

/// Nombre seguro para un archivo: sin separadores ni nombres vacíos.
fn nombre_seguro(n: &str, i: usize) -> String {
    let n: String = n.chars().map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c }).collect();
    let n = n.trim().trim_start_matches('.').to_string();
    if n.is_empty() { format!("archivo-{}", i + 1) } else { n }
}

fn copiar_uno(a: Abierto, destino: &Path) -> io::Result<()> {
    // SAFETY: el descriptor viene de detachFd y nadie más lo usa.
    let mut origen = unsafe { File::from_raw_fd(a.fd) };
    std::fs::create_dir_all(destino.parent().unwrap())?;
    let mut f = File::create(destino)?;
    io::copy(&mut origen, &mut f)?;
    Ok(())
}

/// Copia a la caché los archivos de estas direcciones `content://` y devuelve sus rutas.
pub async fn copiar(app: &AppHandle, uris: Vec<String>) -> Vec<String> {
    if uris.is_empty() {
        return Vec::new();
    }
    let abiertos = con_actividad(app, move |env, actividad| {
        uris.iter()
            .filter_map(|u| {
                let r = abrir(env, actividad, u);
                limpiar(env, r)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    // Cada archivo en su propia carpeta, para que dos con el mismo nombre no choquen.
    let base = carpeta_envio(app).join(format!("{:x}", rand::random::<u64>()));
    tauri::async_runtime::spawn_blocking(move || {
        abiertos
            .into_iter()
            .enumerate()
            .filter_map(|(i, a)| {
                let destino = base.join(i.to_string()).join(nombre_seguro(&a.nombre, i));
                match copiar_uno(a, &destino) {
                    Ok(()) => Some(destino.to_string_lossy().into_owned()),
                    Err(e) => {
                        eprintln!("no se pudo copiar {}: {e}", destino.display());
                        None
                    }
                }
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Lo que se haya compartido con GZ Drop desde otra app desde la última vez que se preguntó.
pub async fn compartidos(app: &AppHandle) -> Compartido {
    let crudos = con_actividad(app, |env, actividad| {
        let r = (|| -> jni::errors::Result<Vec<String>> {
            let arr = env.call_method(actividad, "tomarCompartidos", "()[Ljava/lang/String;", &[])?.l()?;
            let arr = JObjectArray::from(arr);
            let n = env.get_array_length(&arr)?;
            let mut v = Vec::with_capacity(n as usize);
            for i in 0..n {
                let s = env.get_object_array_element(&arr, i)?;
                v.push(env.get_string(&JString::from(s))?.into());
            }
            Ok(v)
        })();
        limpiar(env, r).unwrap_or_default()
    })
    .await
    .unwrap_or_default();

    let mut uris = Vec::new();
    let mut texto = None;
    for c in crudos {
        match c.strip_prefix("texto:") {
            Some(t) => texto = Some(t.to_string()),
            None => uris.push(c),
        }
    }
    Compartido { rutas: copiar(app, uris).await, texto }
}

// ---------- Actualizaciones ----------
//
// En Android no hay plugin de actualización: se lee el mismo latest.json de GitHub Releases que
// usan Windows y Linux (su campo "android" es el nombre del APK), se descarga el APK y se abre el
// instalador del sistema. Android solo acepta la actualización si está firmada con la misma clave.

const REPO: &str = "gz-tools/gz-drop";

fn version(v: &str) -> (u64, u64, u64) {
    let mut p = v.trim().trim_start_matches('v').split(['.', '-']).map(|x| x.parse().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

/// GET por HTTPS siguiendo redirecciones (GitHub manda las descargas a otro servidor).
async fn get(url: &str) -> anyhow::Result<hyper::Response<hyper::body::Incoming>> {
    use anyhow::Context;
    let mut url: hyper::Uri = url.parse()?;
    for _ in 0..6 {
        let host = url.host().context("dirección sin servidor")?.to_string();
        let puerto = url.port_u16().unwrap_or(443);
        let tcp = tokio::net::TcpStream::connect((host.as_str(), puerto)).await?;
        let mut raices = rustls::RootCertStore::empty();
        raices.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut config = rustls::ClientConfig::builder_with_provider(motor::tls::proveedor())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(raices)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let nombre = rustls::pki_types::ServerName::try_from(host.clone())?;
        let tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config)).connect(nombre, tcp).await?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls)).await?;
        tokio::spawn(conn);
        let ruta = url.path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let peticion = hyper::Request::get(ruta)
            .header("host", &host)
            .header("user-agent", "GZ-Drop")
            .body(http_body_util::Empty::<bytes::Bytes>::new())?;
        let r = tx.send_request(peticion).await?;
        if r.status().is_redirection() {
            let destino = r.headers().get("location").context("redirección sin destino")?.to_str()?;
            url = destino.parse()?;
            continue;
        }
        anyhow::ensure!(r.status().is_success(), "GitHub respondió {}", r.status());
        return Ok(r);
    }
    anyhow::bail!("demasiadas redirecciones")
}

/// Versión nueva y nombre de su APK, si hay una más reciente que la instalada.
async fn nueva(app: &AppHandle) -> anyhow::Result<Option<(String, String)>> {
    use http_body_util::BodyExt;
    let r = get(&format!("https://github.com/{REPO}/releases/latest/download/latest.json")).await?;
    let cuerpo = r.into_body().collect().await?.to_bytes();
    let m: serde_json::Value = serde_json::from_slice(&cuerpo)?;
    let (Some(v), Some(apk)) = (m["version"].as_str(), m["android"].as_str()) else {
        return Ok(None);
    };
    let actual = app.package_info().version.to_string();
    Ok((version(v) > version(&actual)).then(|| (v.to_string(), apk.to_string())))
}

pub async fn buscar_actualizacion(app: &AppHandle) -> Result<Option<String>, String> {
    nueva(app).await.map(|n| n.map(|(v, _)| v)).map_err(|e| e.to_string())
}

/// Descarga el APK nuevo y abre el instalador de Android. `progreso(bytes, total)`.
pub async fn actualizar(app: &AppHandle, progreso: impl Fn(u64, u64)) -> Result<(), String> {
    use http_body_util::BodyExt;
    use tokio::io::AsyncWriteExt;
    let error = |e: anyhow::Error| e.to_string();
    let Some((v, apk)) = nueva(app).await.map_err(error)? else {
        return Ok(());
    };
    let r = get(&format!("https://github.com/{REPO}/releases/download/v{v}/{apk}")).await.map_err(error)?;
    let total = r
        .headers()
        .get("content-length")
        .and_then(|l| l.to_str().ok())
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    let carpeta = app.path().app_cache_dir().unwrap_or_else(|_| std::env::temp_dir()).join("actualizacion");
    let _ = std::fs::remove_dir_all(&carpeta);
    std::fs::create_dir_all(&carpeta).map_err(|e| e.to_string())?;
    let destino = carpeta.join(format!("GZ-Drop_{v}.apk"));
    let mut f = tokio::fs::File::create(&destino).await.map_err(|e| e.to_string())?;
    let mut cuerpo = r.into_body();
    let mut hecho = 0u64;
    while let Some(trozo) = cuerpo.frame().await {
        let trozo = trozo.map_err(|e| e.to_string())?;
        if let Ok(datos) = trozo.into_data() {
            f.write_all(&datos).await.map_err(|e| e.to_string())?;
            hecho += datos.len() as u64;
            progreso(hecho, total);
        }
    }
    f.flush().await.map_err(|e| e.to_string())?;
    drop(f);
    if total > 0 && hecho != total {
        return Err("la descarga se cortó".into());
    }

    let ruta = destino.to_string_lossy().into_owned();
    let abierto = con_actividad(app, move |env, actividad| {
        let r = (|| -> jni::errors::Result<bool> {
            let s = env.new_string(&ruta)?;
            env.call_method(actividad, "instalarApk", "(Ljava/lang/String;)Z", &[JValue::Object(&s)])?.z()
        })();
        limpiar(env, r).unwrap_or(false)
    })
    .await?;
    if abierto {
        Ok(())
    } else {
        Err("permiso".into())
    }
}
