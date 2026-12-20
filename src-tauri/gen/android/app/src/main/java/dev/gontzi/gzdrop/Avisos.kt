package dev.gontzi.gzdrop

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import java.util.Locale

// Recibir en segundo plano. Rust llama a estas funciones por JNI desde cualquier hilo (con el
// contexto de la aplicación, que sigue vivo aunque se cierre la actividad) y las respuestas a las
// solicitudes vuelven a Rust con responderSolicitud().

/** La implementa Rust (android.rs): acepta o rechaza una solicitud pendiente. */
external fun responderSolicitud(id: String, aceptar: Boolean)

object Avisos {
  private const val CANAL_SERVICIO = "recepcion"
  private const val CANAL_SOLICITUDES = "solicitudes"
  private const val CANAL_AVISOS = "avisos"
  const val ID_SERVICIO = 1
  private const val TAG_SOLICITUD = "solicitud"

  /** La actividad está delante: entonces avisa la propia app y no hacen falta notificaciones. */
  @Volatile @JvmStatic var delante = false
  /** Rust quiere el servicio activo; se arranca en cuanto Android lo permite (con la app delante). */
  @Volatile private var quiere = false
  @Volatile var corriendo = false
  @Volatile var titulo = "GZ Drop"
  @Volatile var texto = ""
  private var siguiente = 100
  private var despierto: PowerManager.WakeLock? = null

  private fun ingles() = Locale.getDefault().language != "es"

  private fun canales(ctx: Context) {
    if (Build.VERSION.SDK_INT < 26) return
    val nm = ctx.getSystemService(NotificationManager::class.java)
    val en = ingles()
    nm.createNotificationChannel(
      NotificationChannel(CANAL_SERVICIO, if (en) "Receiving in the background" else "Recibir en segundo plano", NotificationManager.IMPORTANCE_LOW)
        .apply { setShowBadge(false) },
    )
    nm.createNotificationChannel(
      NotificationChannel(CANAL_SOLICITUDES, if (en) "Incoming files" else "Archivos que te envían", NotificationManager.IMPORTANCE_HIGH),
    )
    nm.createNotificationChannel(
      NotificationChannel(CANAL_AVISOS, if (en) "Notices" else "Avisos", NotificationManager.IMPORTANCE_DEFAULT),
    )
  }

  /** Abre GZ Drop (o la trae delante) al tocar una notificación. */
  private fun abrirApp(ctx: Context): PendingIntent {
    val i = Intent(ctx, MainActivity::class.java).apply {
      action = Intent.ACTION_MAIN
      addCategory(Intent.CATEGORY_LAUNCHER)
      addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    return PendingIntent.getActivity(ctx, 0, i, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
  }

  @Suppress("DEPRECATION")
  private fun constructor(ctx: Context, canal: String): Notification.Builder =
    if (Build.VERSION.SDK_INT >= 26) Notification.Builder(ctx, canal) else Notification.Builder(ctx)

  fun notificacionServicio(ctx: Context): Notification {
    canales(ctx)
    return constructor(ctx, CANAL_SERVICIO)
      .setSmallIcon(R.drawable.ic_notificacion)
      .setContentTitle(titulo)
      .setContentText(texto)
      .setContentIntent(abrirApp(ctx))
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .build()
  }

  /** Activa o para el servicio. Con [activo] también cambia el texto de la notificación fija. */
  @JvmStatic
  fun servicio(ctx: Context, activo: Boolean, titulo: String, texto: String) {
    this.titulo = titulo
    this.texto = texto
    quiere = activo
    if (activo) arrancar(ctx) else ctx.stopService(Intent(ctx, ServicioRecepcion::class.java))
  }

  /** Android solo deja arrancar el servicio con la app delante: se reintenta al volver a ella. */
  fun arrancar(ctx: Context) {
    if (!quiere) return
    if (corriendo) {
      estado(ctx, titulo, texto)
      return
    }
    try {
      val i = Intent(ctx, ServicioRecepcion::class.java)
      if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
    } catch (e: Exception) {
      android.util.Log.w("GZDrop", "no se pudo arrancar el servicio: $e")
    }
  }

  /** Cambia el texto de la notificación fija (progreso de una transferencia, alias…). */
  @JvmStatic
  fun estado(ctx: Context, titulo: String, texto: String) {
    this.titulo = titulo
    this.texto = texto
    if (!corriendo) return
    ctx.getSystemService(NotificationManager::class.java).notify(ID_SERVICIO, notificacionServicio(ctx))
  }

  /** Mantiene la CPU despierta [ms] milisegundos más: se renueva mientras hay transferencias. */
  @JvmStatic
  @SuppressLint("WakelockTimeout")
  fun despertar(ctx: Context, ms: Long) {
    synchronized(this) {
      val w = despierto ?: (ctx.getSystemService(Context.POWER_SERVICE) as PowerManager)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "gzdrop:transferencia")
        .apply { setReferenceCounted(false) }
        .also { despierto = it }
      w.acquire(ms)
    }
  }

  /** Una notificación normal (recibido, texto, actualización). */
  @JvmStatic
  fun aviso(ctx: Context, titulo: String, texto: String) {
    canales(ctx)
    val n = constructor(ctx, CANAL_AVISOS)
      .setSmallIcon(R.drawable.ic_notificacion)
      .setContentTitle(titulo)
      .setContentText(texto)
      .setStyle(Notification.BigTextStyle().bigText(texto))
      .setContentIntent(abrirApp(ctx))
      .setAutoCancel(true)
      .build()
    ctx.getSystemService(NotificationManager::class.java).notify(synchronized(this) { siguiente++ }, n)
  }

  /** Alguien quiere enviarte algo: notificación con Aceptar y Rechazar. */
  @JvmStatic
  fun solicitud(ctx: Context, id: String, titulo: String, texto: String, si: String, no: String) {
    canales(ctx)
    fun accion(aceptar: Boolean): PendingIntent {
      val i = Intent(ctx, Respuesta::class.java).apply {
        putExtra("id", id)
        putExtra("aceptar", aceptar)
        // Cada botón necesita su propio PendingIntent: la acción los distingue.
        action = "dev.gontzi.gzdrop.RESPUESTA.$id.$aceptar"
      }
      return PendingIntent.getBroadcast(ctx, 0, i, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }
    @Suppress("DEPRECATION")
    val n = constructor(ctx, CANAL_SOLICITUDES)
      .setSmallIcon(R.drawable.ic_notificacion)
      .setContentTitle(titulo)
      .setContentText(texto)
      .setContentIntent(abrirApp(ctx))
      .setCategory(Notification.CATEGORY_MESSAGE)
      .setPriority(Notification.PRIORITY_HIGH)
      .setAutoCancel(true)
      .addAction(Notification.Action.Builder(null, no, accion(false)).build())
      .addAction(Notification.Action.Builder(null, si, accion(true)).build())
      .build()
    ctx.getSystemService(NotificationManager::class.java).notify(TAG_SOLICITUD, id.hashCode(), n)
  }

  @JvmStatic
  fun quitarSolicitud(ctx: Context, id: String) {
    ctx.getSystemService(NotificationManager::class.java).cancel(TAG_SOLICITUD, id.hashCode())
  }

  /** true si Android no va a dormir la app para ahorrar batería. */
  @JvmStatic
  fun sinAhorro(ctx: Context): Boolean {
    if (Build.VERSION.SDK_INT < 23) return true
    val pm = ctx.getSystemService(Context.POWER_SERVICE) as PowerManager
    return pm.isIgnoringBatteryOptimizations(ctx.packageName)
  }

  /** Pide a Android que no duerma la app (diálogo del sistema). */
  @JvmStatic
  @SuppressLint("BatteryLife")
  fun pedirSinAhorro(ctx: Context) {
    if (Build.VERSION.SDK_INT < 23) return
    val i = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${ctx.packageName}"))
      .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    ctx.startActivity(i)
  }
}

/** Mantiene vivo el proceso (y con él el receptor de Rust) aunque la app no esté delante. */
class ServicioRecepcion : Service() {
  // Sin este cerrojo Android descarta la multidifusión con la pantalla apagada: nadie te vería.
  private var multicast: WifiManager.MulticastLock? = null

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val n = Avisos.notificacionServicio(this)
    if (Build.VERSION.SDK_INT >= 29) {
      startForeground(Avisos.ID_SERVICIO, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
    } else {
      startForeground(Avisos.ID_SERVICIO, n)
    }
    Avisos.corriendo = true
    if (multicast == null) {
      val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
      multicast = wifi.createMulticastLock("gzdrop-servicio").apply {
        setReferenceCounted(false)
        acquire()
      }
    }
    // Si Android mata el proceso, que no reviva solo el servicio: sin la app no recibiría nada.
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    Avisos.corriendo = false
    multicast?.release()
    multicast = null
    super.onDestroy()
  }
}

/** Botones Aceptar y Rechazar de la notificación de una solicitud. */
class Respuesta : BroadcastReceiver() {
  override fun onReceive(ctx: Context, intent: Intent) {
    val id = intent.getStringExtra("id") ?: return
    val aceptar = intent.getBooleanExtra("aceptar", false)
    Avisos.quitarSolicitud(ctx, id)
    try {
      responderSolicitud(id, aceptar)
    } catch (e: UnsatisfiedLinkError) {
      // El proceso se reinició y Rust no está cargado: esa solicitud ya no existe.
    }
  }
}
