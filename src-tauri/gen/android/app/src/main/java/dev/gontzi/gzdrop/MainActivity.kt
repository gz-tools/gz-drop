package dev.gontzi.gzdrop

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.core.content.FileProvider
import java.io.File
import android.net.wifi.WifiManager
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.graphics.Color
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  // Sin este cerrojo Android descarta los paquetes de multidifusión y no se ve a nadie.
  private var multicast: WifiManager.MulticastLock? = null

  // Lo compartido desde otras apps: direcciones content:// o "texto:…". Rust lo recoge con
  // tomarCompartidos() al arrancar y cada vez que la app vuelve a primer plano.
  private val compartidos = mutableListOf<String>()

  override fun onCreate(savedInstanceState: Bundle?) {
    // La cabecera es siempre azul cielo y el pie siempre azul noche, también con el tema oscuro:
    // iconos oscuros arriba y claros abajo.
    enableEdgeToEdge(
      SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT),
      SystemBarStyle.dark(Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)
    val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
    multicast = wifi.createMulticastLock("gzdrop").apply {
      setReferenceCounted(false)
      acquire()
    }
    leerIntent(intent)
    pedirPermisos()
  }

  // Red local (Android 17) y notificaciones (Android 13): se piden al abrir la app.
  private fun pedirPermisos() {
    val faltan = mutableListOf<String>()
    if (Build.VERSION.SDK_INT >= 37) faltan.add("android.permission.ACCESS_LOCAL_NETWORK")
    if (Build.VERSION.SDK_INT >= 33) faltan.add("android.permission.POST_NOTIFICATIONS")
    val pedir = faltan.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
    if (pedir.isNotEmpty()) requestPermissions(pedir.toTypedArray(), 1)
  }

  // Con la app delante, avisa ella misma; fuera, las notificaciones. Al volver se arranca el
  // servicio de recepción si estaba pendiente (Android no deja arrancarlo desde segundo plano).
  override fun onResume() {
    super.onResume()
    Avisos.delante = true
    Avisos.arrancar(this)
  }

  override fun onPause() {
    Avisos.delante = false
    super.onPause()
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    leerIntent(intent)
  }

  @Suppress("DEPRECATION")
  private fun leerIntent(i: Intent?) {
    if (i == null) return
    synchronized(compartidos) {
      when (i.action) {
        Intent.ACTION_SEND -> {
          val uri = i.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)
          if (uri != null) compartidos.add(uri.toString())
          else i.getStringExtra(Intent.EXTRA_TEXT)?.let { compartidos.add("texto:$it") }
        }
        Intent.ACTION_SEND_MULTIPLE ->
          i.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)?.forEach { compartidos.add(it.toString()) }
      }
    }
    // Que no se vuelva a leer al girar la pantalla.
    i.action = null
  }

  // Abre el instalador de Android con el APK de una actualización. Si GZ Drop aún no tiene
  // permiso para instalar apps, abre ese ajuste y devuelve false (se vuelve a pulsar Actualizar).
  fun instalarApk(ruta: String): Boolean {
    if (Build.VERSION.SDK_INT >= 26 && !packageManager.canRequestPackageInstalls()) {
      startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
      return false
    }
    val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", File(ruta))
    val i = Intent(Intent.ACTION_VIEW).apply {
      setDataAndType(uri, "application/vnd.android.package-archive")
      addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    startActivity(i)
    return true
  }

  fun tomarCompartidos(): Array<String> = synchronized(compartidos) {
    val r = compartidos.toTypedArray()
    compartidos.clear()
    r
  }

  override fun onDestroy() {
    multicast?.release()
    super.onDestroy()
  }
}
