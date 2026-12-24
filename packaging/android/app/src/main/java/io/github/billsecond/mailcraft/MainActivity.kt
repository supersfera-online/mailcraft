package io.github.billsecond.mailcraft

import android.os.Bundle
import android.system.Os
import android.text.InputType
import android.view.inputmethod.EditorInfo
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.google.androidgamesdk.GameActivity
import com.google.androidgamesdk.gametextinput.State
import java.util.concurrent.atomic.AtomicReference

class MainActivity : GameActivity() {
    private val latestInsets = AtomicReference(LocalBridgeServer.InsetsSnapshot())
    private var bridge: LocalBridgeServer? = null
    private var imeBridge: LocalBridgeServer? = null
    private var lastAppliedImeKind: String = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        // Provide app-private internal storage path and in-process Keystore/insets bridge
        // before native `android_main` starts. External/shared storage is never used.
        Os.setenv("MAILCRAFT_ANDROID_DATA_DIR", filesDir.absolutePath, true)

        val keystore = KeystoreSecretStore(filesDir)
        val server = LocalBridgeServer(
            keystore = keystore,
            readInsets = { latestInsets.get() },
            onImeKind = { kind -> applyImeInputType(kind) },
        )
        imeBridge = server
        server.start()
        bridge = server
        Os.setenv("MAILCRAFT_ANDROID_BRIDGE", server.socketName, true)
        Os.setenv("MAILCRAFT_ANDROID_BRIDGE_TOKEN", server.token, true)

        super.onCreate(savedInstanceState)

        // Observe system bars, display cutouts, and soft keyboard (IME) height in physical pixels.
        ViewCompat.setOnApplyWindowInsetsListener(window.decorView) { view, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
            )
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
            latestInsets.set(
                LocalBridgeServer.InsetsSnapshot(
                    top = bars.top,
                    bottom = bars.bottom,
                    left = bars.left,
                    right = bars.right,
                    imeBottom = ime.bottom,
                ),
            )
            ViewCompat.onApplyWindowInsets(view, insets)
        }
    }

    private fun applyImeInputType(kind: String) {
        runOnUiThread {
            if (kind == lastAppliedImeKind) return@runOnUiThread
            lastAppliedImeKind = kind
            val inputType = when (kind) {
                "password" ->
                    InputType.TYPE_CLASS_TEXT or
                        InputType.TYPE_TEXT_VARIATION_PASSWORD or
                        InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                "email" ->
                    InputType.TYPE_CLASS_TEXT or
                        InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS
                else ->
                    InputType.TYPE_CLASS_TEXT
            }
            val info = EditorInfo().apply {
                this.inputType = inputType
                this.imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI
            }
            try {
                setImeEditorInfo(info)
            } catch (_: Exception) {
                // Best effort: older/custom GameActivity states may reject updates before focus.
            }
        }
    }

    override fun stateChanged(state: State, dismissed: Boolean) {
        // Capture every GameTextInput snapshot on the UI thread. GameActivity_getTextInputState
        // is not thread-safe, so the Rust watcher drains these texts instead of reading native
        // IME state itself. Field text is never logged.
        imeBridge?.noteImeState(
            state.text ?: "",
            state.selectionStart,
            state.selectionEnd,
            state.composingRegionStart,
            state.composingRegionEnd,
        )
        super.stateChanged(state, dismissed)
    }

    override fun onDestroy() {
        imeBridge = null
        bridge?.stop()
        bridge = null
        super.onDestroy()
    }

    companion object {
        init {
            System.loadLibrary("mailcraft_android")
        }
    }
}
