# GZ Drop

Envía archivos entre tus dispositivos de la misma red, sin cables, sin cuentas y sin servidor.
Hermana de [GZ Downloader](https://github.com/gontzi/gz-downloader).

**Plataformas:** Windows 10 y 11, Linux (Ubuntu, Debian, Mint, Fedora, openSUSE, Arch y el resto,
con `.deb`, `.rpm` y `.AppImage` como GZ Downloader) y Android. Sin versión para Apple.

> Estado: **prototipo del motor**. Aún no hay interfaz. Este repositorio contiene el motor de
> transferencia en Rust, una CLI para probarlo y un banco de pruebas.

## Qué la hace distinta

- **Carpetas con miles de archivos mucho más rápidas.** Los archivos van seguidos por unos pocos
  "carriles" dentro de una conexión QUIC, sin una petición por archivo.
- **Reanudación.** Cada bloque de 1 MiB lleva su hash BLAKE3; si se corta, el segundo envío solo
  manda lo que falta.
- **Integridad verificada** bloque a bloque al recibir.
- **Ligera.** Rust + Tauri: instalador pequeño y bajo consumo en reposo, para vivir en la bandeja.

## Motor (`motor/`)

| Archivo | Qué hace |
| --- | --- |
| `protocolo.rs` | Manifiesto, respuesta, resumen y cabecera de bloque (44 bytes) |
| `tls.rs` | Certificado autofirmado por dispositivo, QUIC con TLS 1.3 (rustls + ring) |
| `emisor.rs` | Recorre archivos, lee y firma bloques, los reparte por carriles y conexiones |
| `receptor.rs` | Verifica y escribe bloques en paralelo, guarda el estado para reanudar |
| `disco.rs` | Lectura/escritura posicional (Windows y Unix) y rutas seguras |

Una transferencia:

1. Conexión QUIC y stream de control: el emisor manda el **manifiesto** (rutas y tamaños).
2. El receptor responde qué archivos ya tiene enteros y qué bloques tiene de envíos cortados.
3. El emisor abre `conexiones` conexiones y reparte `carriles` streams entre ellas. Cada bloque:
   `[archivo u32][bloque u32][largo u32][blake3 32 B][datos]`.
4. El receptor escribe en `nombre.gzpart` (archivos de varios bloques) o directamente con el
   nombre final (archivos de un bloque) y renombra al completar.
5. Resumen final por el stream de control.

### Probarlo

```powershell
cargo build --release

# En el equipo que recibe:
.\target\release\gzdrop.exe recibir --carpeta C:\Recibido

# En el equipo que envía (archivos y carpetas, tantos como quieras):
.\target\release\gzdrop.exe enviar 192.168.1.50:53318 C:\Fotos\Viaje C:\video.mp4

# Banco de pruebas en este equipo (127.0.0.1):
.\target\release\gzdrop.exe bench
```

En Windows, la primera vez que se recibe desde otro equipo aparece el aviso del firewall: hay que
permitir el acceso en redes privadas.

## Resultados (20-12-2026, Windows 11, mismo equipo por 127.0.0.1)

Datos: 1 archivo de 1 GiB y 5.000 archivos de 1–64 KiB en 50 carpetas.
Referencia del disco con robocopy: 300 MiB/s el archivo grande, ~1.900 archivos/s los pequeños
(8 hilos, Defender activo).

| Escenario | 1 carril × 1 conexión | 8 × 1 | **8 × 4** | 8 × 8 |
| --- | --- | --- | --- | --- |
| 1 archivo de 1 GiB | 150 MiB/s | 150 MiB/s | **312 MiB/s** | 226 MiB/s |
| 5.000 pequeños | 908 arch./s | 1.023 arch./s | **1.003 arch./s** | 951 arch./s |

- **Archivo grande:** una conexión QUIC procesa sus paquetes en un solo núcleo, por eso más carriles
  no bastan. Repartirlos en 4 conexiones duplica la velocidad y llega al límite del disco.
  Por defecto: 8 carriles × 4 conexiones.
- **Archivos pequeños:** ~1.000/s, la mitad que robocopy. Queda margen (ver pendientes).
- **Reanudación:** con un corte al 50 % y un segundo envío, el archivo final es idéntico
  (hash completo comprobado). Se pierde lo que estaba en vuelo al cortarse (hasta ~250 MiB con
  las ventanas actuales), que se vuelve a enviar.

**Cuidado al leer estas cifras:** por 127.0.0.1 no hay latencia de red. En una Wi‑Fi, cada viaje de
ida y vuelta cuesta milisegundos; aquí está la ventaja de no hacer una petición por archivo, y esta
prueba no la refleja. Tampoco se ha medido todavía contra LocalSend.

### Comparar con LocalSend (pendiente, hacen falta dos equipos)

1. Mismos datos en ambos equipos: `gzdrop generar C:\gzdrop-datos`.
2. LocalSend en ambos. Enviar `grande.bin` y luego la carpeta `pequenos`, cronometrando desde
   "Enviar" hasta que el receptor termina.
3. `gzdrop recibir` en uno y `gzdrop enviar IP:53318 …` en el otro, con los mismos datos.
4. Repetir por cable y por Wi‑Fi, 3 veces cada uno, y anotar la mediana.

## App (`src-tauri/` + `src/`)

Tauri 2 con la misma estructura que GZ Downloader: interfaz en TypeScript sin framework (Vite,
fuente Gabarito) y el motor enlazado como biblioteca.

```powershell
npm install
npx tauri dev                       # desarrollo
npx tauri build                     # instalador NSIS en Windows; .deb/.rpm/.AppImage en Linux
```

Ya hace:
- Te anuncias con el nombre del equipo; se puede cambiar el alias, y si lo dejas vacío vuelve al
  nombre del equipo. Se guarda en `ajustes.json`, en la carpeta de configuración de la app.
- Detecta si eres ordenador, portátil (por la batería) o móvil, y enseña el icono que corresponde.
- "Cerca de ti": los dispositivos aparecen y desaparecen solos; también se puede buscar uno por su IP.
- Para enviar: arrastra archivos o carpetas, o elígelos; luego pulsa en el dispositivo. Se ve el
  progreso, la velocidad y lo que falta, y se puede cancelar.
- Al recibir: aviso con quién envía y la lista de archivos para aceptar o rechazar. Si la ventana
  no está delante, sale una notificación del sistema. Lo recibido va a `Descargas\GZ Drop`, una
  carpeta que se puede cambiar.

Probado el 20-12-2026 contra el receptor de la línea de comandos: la app lo encuentra, y la recepción
funciona (aviso, aceptar, progreso y 4 archivos, 300 MiB en total, que llegan completos). Falta
probar el envío desde la app.

## Pendiente

**Motor**
- Fijar la huella del certificado del dispositivo descubierto (ahora el canal va cifrado pero acepta
  cualquier certificado) y token de sesión para asociar las conexiones extra.
- Archivos pequeños: agrupar varios en un solo bloque y abrir/escribir con menos llamadas al sistema.
- Ajustar ventanas QUIC según la red para perder menos al cortarse.
- Comprobar el hash completo de archivos que "ya están" (ahora basta con que coincida el tamaño).
- Descubrimiento: multicast + mDNS + escaneo de subred + QR con la IP como plan B.
- Compatibilidad con el protocolo de LocalSend v2 para hablar con móviles que ya lo tienen.

**App (Tauri 2)**
- Escritorio: Windows (instalador NSIS), Linux (`.deb`, `.rpm`, `.AppImage`), bandeja del sistema,
  "Enviar con GZ Drop" en el menú contextual, actualización automática como GZ Downloader.
- Android: app con Tauri 2, permisos de almacenamiento y recepción con la app en segundo plano
  (servicio en primer plano con notificación).
- Funciones de LocalSend que faltan: favoritos, texto y portapapeles, compartir por enlace al
  navegador, recepción rápida (aceptar sin preguntar), PIN opcional, historial, iniciar con el
  sistema, selector de tema (ahora sigue al del sistema), inglés.

## Icono

`assets/icono/`: `gz-drop.svg` (principal), `gz-drop-pequeno.svg` (16–40 px) y `tauri/` con todos
los tamaños generados (`icon.ico` incluye ambas versiones, de 16 a 256 px).
