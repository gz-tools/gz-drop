# GZ Drop por dentro

Cómo está hecha, cómo se compila y qué se ha probado. Para usarla, mejor el [README](../README.md).

## Qué la hace distinta

- **Carpetas con miles de archivos mucho más rápidas.** Los archivos van seguidos por unos pocos
  "carriles" dentro de una conexión QUIC, sin una petición por archivo.
- **Reanudación.** Cada bloque de 1 MiB lleva su hash BLAKE3; si se corta, el segundo envío solo
  manda lo que falta.
- **Integridad verificada** bloque a bloque al recibir.
- **Archivos pequeños en paquetes.** Hasta 256 archivos de ≤256 KiB viajan en un solo bloque:
  el doble de archivos por segundo que enviándolos sueltos.
- **Nunca sobrescribe.** Si un archivo ya está con el mismo tamaño, se compara su hash: si es igual
  no se envía; si es distinto, llega como `nombre (1).ext`.
- **Sabe con quién habla.** Cada dispositivo tiene un certificado fijo; al enviar se comprueba su
  huella, y el receptor conoce la del emisor (así funcionan los favoritos).
- **Habla LocalSend.** Ve y es visto por los dispositivos con LocalSend, y envía y recibe de ellos.
- **Ligera.** Rust + Tauri: instalador pequeño y bajo consumo en reposo, para vivir en la bandeja.

## Motor (`motor/`)

| Archivo | Qué hace |
| --- | --- |
| `protocolo.rs` | Manifiesto (con PIN y texto), respuesta, confirmación, resumen y cabecera de bloque (44 bytes) |
| `tls.rs` | Identidad fija por dispositivo, huella BLAKE3 fijada al conectar, QUIC con TLS 1.3 (rustls + ring) |
| `emisor.rs` | Recorre archivos, lee y firma bloques, los reparte por carriles y conexiones |
| `receptor.rs` | Verifica y escribe bloques en paralelo, guarda el estado para reanudar y confirma cada archivo completo |
| `disco.rs` | Lectura/escritura posicional (Windows y Unix) y rutas seguras |

Una transferencia:

1. Conexión QUIC (comprobando la huella del receptor) y stream de control: el emisor manda el
   **manifiesto** (rutas y tamaños, y el PIN si lo hay). Un texto va dentro del manifiesto y acaba ahí.
2. El receptor responde qué bloques tiene de envíos cortados y el hash de los archivos que ya
   tiene con el mismo tamaño; el emisor **confirma** cuáles son distintos (esos llegan como "(1)").
3. El emisor abre `conexiones` conexiones y reparte `carriles` streams entre ellas. Cada bloque:
   `[archivo u32][bloque u32][largo u32][blake3 32 B][datos]`. Si `bloque` es `u32::MAX`, es un
   paquete de archivos pequeños enteros seguidos, desde `archivo`.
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

Última medida, con paquetes (`gzdrop bench --configs 8x4`): archivo grande **374 MiB/s**; 5.000
pequeños **1.142 arch./s** en paquetes frente a 593 arch./s sueltos. Reanudación, archivos repetidos
y huella falsa: correctos. La tabla de abajo es la medida inicial, sin paquetes.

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
- **Archivos pequeños:** ~1.000/s sueltos; ~1.150/s en paquetes (robocopy: ~1.900/s).
- **Reanudación:** con un corte al 50 % y un segundo envío, el archivo final es idéntico
  (hash completo comprobado). Se pierde lo que estaba en vuelo al cortarse (hasta ~250 MiB con
  las ventanas actuales), que se vuelve a enviar.

**Cuidado al leer estas cifras:** por 127.0.0.1 no hay latencia de red. En una Wi‑Fi, cada viaje de
ida y vuelta cuesta milisegundos; aquí está la ventaja de no hacer una petición por archivo, y esta
prueba no la refleja. Tampoco se ha medido todavía contra LocalSend.

### Comparar con LocalSend (pendiente, hacen falta dos equipos)

GZ Drop habla el protocolo de LocalSend, así que también se puede medir LocalSend → GZ Drop y
GZ Drop → LocalSend, pero la comparación justa es LocalSend ↔ LocalSend contra GZ Drop ↔ GZ Drop:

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

### Qué hace

- **Dispositivos:** te anuncias con el nombre del equipo (se puede cambiar el alias; vacío vuelve al
  nombre). Icono de ordenador, portátil, móvil o tablet. Aparecen y desaparecen solos; también por IP.
  Estrella para favoritos. Los que usan LocalSend salen con su sello y se les envía igual.
- **Enviar:** arrastra archivos o carpetas, elígelos, escribe un texto o pega el portapapeles, y
  pulsa en el dispositivo. Progreso, velocidad, lo que falta, cancelar y reintentar. Si el otro tiene
  PIN, lo pide.
- **Compartir por enlace:** para quien no tiene la app. Sale una dirección y un QR; se descarga desde
  el navegador de cualquier dispositivo de la red mientras el aviso está abierto.
- **Recibir:** aviso con quién envía y la lista de archivos. En ajustes: preguntar siempre, aceptar
  sin preguntar de favoritos o de todos, y PIN opcional. Se puede cancelar a medias. Los textos se ven en un aviso con botón de
  copiar (o se copian solos). Notificación del sistema si la ventana no está delante.
- **Historial** de lo enviado y recibido (300 últimos), con "Abrir carpeta" y "Copiar".
- **Ajustes:** tema (sistema, claro, oscuro), idioma (español, inglés o el del sistema), bandeja,
  iniciar con el sistema (arranca minimizada), compatibilidad con LocalSend, buscar actualizaciones.
- **Escritorio:** se queda en la bandeja al cerrar; "Enviar con GZ Drop" en el menú contextual y en
  "Enviar a" de Windows; abrir la app con archivos (o soltarlos en su icono) los añade a la lista.
- **Actualizaciones automáticas en todos los sistemas:** busca versión nueva al abrir la app, cada
  6 horas mientras está abierta (también minimizada en la bandeja; si la ventana no está delante,
  avisa con una notificación) y con "Buscar actualizaciones" en los ajustes. Un botón la instala:
  en Windows y Linux se descarga, se instala y la app se reinicia (firmadas con la misma clave que
  GZ Downloader); en Android se descarga el APK de la release y se abre el instalador del sistema
  (la primera vez pide permitir que GZ Drop instale apps). Todas leen el mismo `latest.json`.
- **Envíos que aguantan:** si uno se corta (o se cierra la app), queda en la lista con los archivos que
  faltan por su nombre y «Reanudar», también al volver a abrirla y sin elegir nada otra vez. Para
  saber qué ha llegado, quien recibe tiene que tener también esta versión.
- **Android:** enviar archivos elegidos con el selector o compartidos desde cualquier app
  ("Compartir → GZ Drop", también textos); lo recibido va a `Descargas/GZ Drop`.

### Probado (20-12-2026, en este equipo)

- App → receptor de la línea de comandos: 4 archivos, 300 MiB en 1,2 s, con la huella comprobada.
  La carpeta llegó a la app como argumento (el camino de "Enviar con").
- Línea de comandos → app: sin PIN y con PIN equivocado se rechaza; con el bueno, el texto aparece
  en el aviso. Con "aceptar todo", 300 MiB sin preguntar a 301 MiB/s.
- API de LocalSend v2 contra la app (curl): `register`, PIN malo → 401, `prepare-upload`, `upload`,
  repetir subida → 403, texto → 204. Lo recibido y el historial, correctos.
- Descubrimiento de LocalSend: un dispositivo LocalSend simulado que se anuncia por multidifusión
  recibe el `register` de la app por HTTPS.
- Compartir por enlace: prueba automática (`cargo test -p gz-drop enlace`).
- Recepción desde la app (ronda anterior): aviso, aceptar, progreso y 300 MiB completos.

**Falta probar con dos dispositivos reales:** una red de verdad (Wi‑Fi y cable), Android con otro
equipo, y LocalSend real a ambos lados (en este PC no se puede abrir LocalSend a la vez que la app,
porque los dos usan el puerto 53317).

## Compilar y publicar

```powershell
npm install
npx tauri dev                       # desarrollo
npx tauri build                     # instalador NSIS (Windows) o .deb/.rpm/.AppImage (Linux)
npm run publicar -- "Qué cambia"    # compila firmado y sube a GitHub Releases (como GZ Downloader)
```

- **Arch Linux** (y Manjaro, EndeavourOS…): `empaquetado/arch/PKGBUILD` convierte el `.deb` de la
  release en un paquete de pacman. Descárgalo en una carpeta vacía y ejecuta `makepkg -si`. También
  vale la `.AppImage`. Al publicar una versión nueva hay que cambiar `pkgver` y `sha256sums`.
- **Linux:** `scripts/linux.sh` lista las dependencias de Ubuntu/Debian, Fedora y Arch y compila los
  tres paquetes. Mejor en Ubuntu 22.04 (glibc antigua) para que funcionen en todas; sirve WSL.
- **Android:** necesita Android Studio (SDK y NDK 27) y `rustup target add aarch64-linux-android
  armv7-linux-androideabi x86_64-linux-android`. `npm run android:apk` (o
  `npx tauri android build --debug --apk --target aarch64` para probar). Para publicar hace falta un
  almacén de claves de firma propio (no incluido).
- **Firma de actualizaciones:** `~/.tauri/urraca.key`, fuera del repositorio. Sin ella `tauri build`
  funciona igual pero no genera los `.sig`.

### Android

- El selector y "Compartir" dan direcciones `content://`: se leen por JNI (ContentResolver) y se
  copian a la caché de la app, que se vacía al abrirla (menos lo de envíos sin terminar). Se pueden elegir archivos, no carpetas.
- Android 17 exige el permiso de **red local** (dispositivos cercanos) para hablar con otros
  equipos: se pide al abrir la app. Sin él no se ve ni se envía a nadie.
- Las IP buscadas a mano se vuelven a sondear cada 5 s para que no desaparezcan de la lista en
  redes sin multidifusión.
- **Recibir con la app cerrada** (ajuste desactivado por defecto, para no gastar batería): un servicio en primer plano
  (`Avisos.kt`, tipo `connectedDevice`) mantiene vivo el proceso con una notificación fija, también
  con la pantalla apagada o tras quitar la app de recientes; al volver a abrirla se le crea una
  ventana nueva (`RunEvent::ActivityRequested`). Las solicitudes llegan como notificación con
  Aceptar y Rechazar, que contestan directamente al motor; si se toca la notificación, la app
  enseña las que sigan pendientes. Durante una transferencia la CPU se mantiene despierta y la
  notificación fija enseña el progreso. En ajustes se ofrece quitar el ahorro de batería.
- **Enviar con la pantalla apagada:** el mismo servicio se activa solo mientras se preparan archivos o
  hay una transferencia, aunque el ajuste anterior esté desactivado, y se para al terminar.
- Sin bandeja ni inicio con el sistema.
- Probado en el emulador (Android 16, 22-12-2026): 32 archivos (603 MB) con la pantalla apagada y
  reposo profundo forzado; app matada a mitad, reabierta y envío reanudado: llegan idénticos.
- Probado en el emulador (Android 17): elegir un archivo, buscar el PC por IP y enviarlo (llega
  idéntico); y la actualización desde una 0.0.9 de prueba: encuentra la 0.1.0, descarga el APK y
  abre el permiso de instalar apps.

## La golondrina

La mascota de GZ Drop es una golondrina (la de GZ Downloader es una urraca), con el mismo dibujo que
el icono. Es la protagonista de la cabecera, que es su cielo, y habla en primera persona.

Hay un solo pájaro, en una capa sobre toda la ventana (`#volador`): nunca se copia ni se esconde. Es
un esqueleto (cabeza, pico, alas, cola, patas, sobre) movido por muelles, así que cualquier gesto
puede cortar al anterior. `#percha` es solo el hueco donde se posa; si cambia de sitio, vuela hasta él.

- **Reposo:** mira al ratón (en Android, a donde tocas) y cada pocos segundos hace algo: ladea la
  cabeza, se acicala, estira las alas, sacude la cola, salta o canta. Si la tocas, también.
- **Buscando:** otea a los dos lados y salen ondas por el cielo.
- **Arrastrar algo encima:** echa a volar y persigue el puntero con el pico abierto; al soltarlo
  vuelve a la barra con el sobre.
- **Enviar:** el vuelo es la barra de progreso: cruza el cielo con el sobre hasta el otro aparato,
  se lo deja (rayos y confeti), hace un rizo, vuelve y salta: "¡Entregado!".
- **Recibir:** se posa sobre el aviso con el sobre; al aceptar va a por él y lo trae según llega.
- **Diálogos suyos** (solicitud, texto, PIN, enlace): se posa encima. En el resto se queda en casa.
- **Errores:** pierde plumas, da media vuelta y dice que no con la cabeza.
- **Siesta:** tras un minuto atardece, agacha la cabeza y suelta zetas; se despierta al mover el ratón.
- Varias cosas a la vez: acompaña a una y dice "Llevo N cosas". Con "reducir movimiento" no se mueve
  de la barra, y la línea del cielo sigue contando el progreso.

El código está en `src/ave.ts`; `src/main.ts` (sección "La golondrina") solo le cuenta qué pasa. El
bucle de animación se para cuando no se mueve nada, y con la ventana escondida los vuelos se dan por
hechos para no retrasar los avisos.

## Icono

`assets/icono/gz-drop.svg` es el icono (la golondrina sobre azul cielo `#86c8ff`) y `tauri/` tiene
todos los tamaños, generados con `npx tauri icon assets/icono/gz-drop.svg`. Se lee bien desde 16 px,
así que no hay versión pequeña aparte. En Android el primer plano adaptable es el pájaro solo, con
margen para la máscara redonda, sobre fondo `#86c8ff`.
