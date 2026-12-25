package dev.prompt2app.ppdesk_mobile

import android.os.Build
import android.provider.Settings
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private external fun initTls(context: android.content.Context)
    private external fun initVault(key: ByteArray)

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        // Initialize Android trust verification before Dart opens the signaling socket.
        System.loadLibrary("rust_lib_ppdesk_mobile")
        initTls(applicationContext)
        MasterKey.load(applicationContext)?.let { initVault(it) }
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "ppdesk/device").setMethodCallHandler { call, result ->
            if (call.method == "deviceName") {
                var name: String? = null
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    try {
                        name = Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)
                    } catch (_: Throwable) {
                    }
                }
                result.success(name?.takeIf { it.isNotBlank() }?.trim() ?: Build.MODEL)
            } else {
                result.notImplemented()
            }
        }
    }
}
