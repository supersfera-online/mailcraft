package io.github.billsecond.mailcraft

import android.app.NativeActivity
import android.content.pm.PackageManager
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.window.OnBackInvokedDispatcher

class MainActivity : NativeActivity() {
    companion object {
        @Volatile private var current: MainActivity? = null
        @Volatile private var vulkan = false
        @JvmStatic fun useVulkan() = vulkan

        // Called on android_main. Never block on Android's UI thread: NativeActivity
        // may itself be waiting for android_main during a lifecycle transition.
        @JvmStatic fun pollInput(purpose: Int, id: Long, retap: Boolean): String =
            current?.poll(Target(purpose, id), retap) ?: ""

        @JvmStatic fun leaveTask() {
            val activity = current ?: return
            activity.runOnUiThread {
                if (current === activity && activity.resumed) activity.moveTaskToBack(true)
            }
        }

        @JvmStatic fun hideKeyboard() {
            val activity = current ?: return
            activity.runOnUiThread {
                if (current === activity && activity.resumed) activity.editor.hide()
            }
        }
    }

    private data class Target(val purpose: Int = 0, val id: Long = 0)
    private class Pending(var paused: Boolean = false) {
        @Volatile var target = Target()
        var back = false
        val events = ArrayList<String>()
        var queued = 0

        fun clearEvents() {
            events.clear()
            queued = 0
        }
    }

    private lateinit var editor: Editor
    private val lock = Any()
    @Volatile private var pending = Pending()
    private val target get() = pending.target
    @Volatile private var resumed = false
    @Volatile private var insets = "0,0,0,0"
    @Volatile private var imeVisible = false

    override fun onCreate(state: Bundle?) {
        // Decide before NativeActivity starts the Rust thread. Emulator SwiftShader
        // cannot read the shader source metadata produced by debug wgpu builds.
        vulkan = Build.HARDWARE !in setOf("ranchu", "goldfish") &&
            packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_VERSION, 0x00401000)
        MailSecrets.install(this)
        super.onCreate(state)
        editor = Editor()
        addContentView(editor, ViewGroup.LayoutParams(1, 1))
        val decor = window.decorView
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false)
            window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING)
            decor.setOnApplyWindowInsetsListener { view, all ->
                val types = WindowInsets.Type.systemBars() or WindowInsets.Type.systemGestures() or
                    WindowInsets.Type.displayCutout() or WindowInsets.Type.ime()
                val safe = all.getInsets(types)
                insets = "${safe.left},${safe.top},${safe.right},${safe.bottom}"
                imeVisible = all.isVisible(WindowInsets.Type.ime())
                view.onApplyWindowInsets(all)
            }
            decor.requestApplyInsets()
        } else {
            decor.viewTreeObserver.addOnGlobalLayoutListener { legacyInsets(decor) }
        }
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT
            ) { requestBack() }
        }
        current = this
    }

    private fun legacyInsets(view: View) {
        val frame = Rect()
        val xy = IntArray(2)
        view.getWindowVisibleDisplayFrame(frame)
        view.getLocationOnScreen(xy)
        val root = view.rootWindowInsets
        val cut = if (Build.VERSION.SDK_INT >= 28) root?.displayCutout else null
        val gestures = if (Build.VERSION.SDK_INT >= 29) root?.systemGestureInsets else null
        val left = maxOf(frame.left - xy[0], cut?.safeInsetLeft ?: 0, gestures?.left ?: 0)
        val top = maxOf(frame.top - xy[1], cut?.safeInsetTop ?: 0, gestures?.top ?: 0)
        val right = maxOf(xy[0] + view.width - frame.right, cut?.safeInsetRight ?: 0, gestures?.right ?: 0)
        val bottom = maxOf(xy[1] + view.height - frame.bottom, cut?.safeInsetBottom ?: 0, gestures?.bottom ?: 0)
        insets = "$left,$top,$right,$bottom"
        // The keyboard covers far more than the navigation bar. API 30 reports IME visibility directly.
        imeVisible = view.height - frame.bottom > view.height / 5
    }

    @Deprecated("Legacy Back dispatch")
    override fun onBackPressed() = requestBack()

    private fun requestBack() = synchronized(lock) { pending.back = true }

    override fun onResume() {
        super.onResume()
        resumed = true
    }

    override fun onPause() {
        // Drop the entire queue without waiting for the poller or a save.
        resumed = false
        pending = Pending(paused = true)
        editor.disconnect()
        super.onPause()
    }

    override fun onDestroy() {
        if (current === this) current = null
        super.onDestroy()
    }

    private fun poll(next: Target, retap: Boolean): String = synchronized(lock) {
        val q = pending
        if (q.paused) {
            q.paused = false
            return "$insets\u0000P"
        }
        if (resumed && next != q.target) {
            q.clearEvents() // Never send a late commit to a different field.
            q.target = next
            editor.post { if (target === next && resumed) editor.activate(next) }
        } else if (resumed && retap) {
            editor.post { if (target == next && resumed) editor.showKeyboard() }
        }
        val packet = buildString {
            append(insets)
            if (q.back) append("\u0000B")
            if (imeVisible) append("\u0000K")
            for (event in q.events) append('\u0000').append(event)
        }
        q.clearEvents()
        q.back = false
        if (q === pending) packet else insets
    }

    private inner class Editor : View(this@MainActivity) {
        private val manager = context.getSystemService(InputMethodManager::class.java)
        private var connection: Connection? = null
        private var active = Target()

        init {
            isFocusableInTouchMode = true
            isSaveEnabled = false
            importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
            if (Build.VERSION.SDK_INT >= 26) importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO
        }

        // winit calls set_ime_allowed on the decor view, not on this editor.
        override fun checkInputConnectionProxy(view: View) = view === rootView
        override fun onCheckIsTextEditor() = active.purpose != 0

        fun disconnect() {
            connection?.forget()
            connection = null
            active = Target()
            clearFocus()
        }

        fun hide() {
            manager?.hideSoftInputFromWindow(windowToken, 0)
            disconnect()
        }

        fun activate(next: Target) {
            if (next.purpose == 0) {
                manager?.hideSoftInputFromWindow(windowToken, 0)
                disconnect()
                return
            }
            connection?.forget()
            connection = null
            active = next
            requestFocus()
            manager?.restartInput(this)
            post { showKeyboard() }
        }

        fun showKeyboard() {
            if (active === target && active.purpose != 0 && hasFocus()) manager?.showSoftInput(this, 0)
        }

        override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
            super.onWindowFocusChanged(hasWindowFocus)
            if (hasWindowFocus) post { showKeyboard() }
        }

        override fun onCreateInputConnection(info: EditorInfo): InputConnection? {
            val field = active
            if (field.purpose == 0 || field !== target) return null
            info.inputType = InputType.TYPE_CLASS_TEXT or when (field.purpose) {
                2 -> InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS
                3 -> InputType.TYPE_TEXT_VARIATION_PASSWORD or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                4 -> InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                else -> 0
            }
            val action = if (field.purpose == 4) EditorInfo.IME_ACTION_NONE else EditorInfo.IME_ACTION_DONE
            info.imeOptions = action or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            info.initialSelStart = 0
            info.initialSelEnd = 0
            connection?.forget()
            return Connection(field).also { connection = it }
        }

        // egui owns the text and selection. No mirror of the mailbox or password
        // is exposed via getTextBeforeCursor, extract mode or saved view state.
        private inner class Connection(private val field: Target) : BaseInputConnection(this@Editor, true) {
            private var composing = ""
            fun forget() { composing = "" }

            private fun send(event: String): Boolean = synchronized(lock) {
                val q = pending
                if (connection !== this || q.target !== field || !resumed ||
                    q.events.size >= 128 || q.queued + event.length > 32768) return false
                q.events.add(event)
                q.queued += event.length
                true
            }

            private fun queueText(value: CharSequence, preedit: Boolean): Boolean {
                if (value.length > 16384) return false
                val s = value.toString().replace('\u0000', '\uFFFD')
                if (!send(if (preedit) "T$s" else "C$s")) return false
                composing = if (preedit) s else ""
                return true
            }

            override fun setComposingText(text: CharSequence, newCursorPosition: Int) = queueText(text, true)
            override fun commitText(text: CharSequence, newCursorPosition: Int) =
                if (text.length == 1 && (text[0] == '\n' || text[0] == '\r')) performEditorAction(EditorInfo.IME_ACTION_DONE)
                else queueText(text, false)
            override fun finishComposingText() = composing.isEmpty() || queueText(composing, false)
            override fun performEditorAction(actionCode: Int) = finishComposingText() && send("E")

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (beforeLength !in 0..64 || afterLength !in 0..64) return false
                return finishComposingText() && send("D".repeat(beforeLength) + "F".repeat(afterLength))
            }

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
                deleteSurroundingText(beforeLength, afterLength)

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (target !== field || connection !== this) return false
                val down = event.action == KeyEvent.ACTION_DOWN
                return when (event.keyCode) {
                    KeyEvent.KEYCODE_DEL -> !down || deleteSurroundingText(1, 0)
                    KeyEvent.KEYCODE_FORWARD_DEL -> !down || deleteSurroundingText(0, 1)
                    KeyEvent.KEYCODE_ENTER -> !down || performEditorAction(EditorInfo.IME_ACTION_DONE)
                    else -> super.sendKeyEvent(event)
                }
            }
        }
    }
}
