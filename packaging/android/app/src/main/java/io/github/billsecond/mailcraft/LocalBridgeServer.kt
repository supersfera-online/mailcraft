package io.github.billsecond.mailcraft

import android.net.LocalServerSocket
import android.net.LocalSocket
import android.os.Process
import org.json.JSONObject
import java.io.BufferedReader
import java.io.BufferedWriter
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean

/**
 * In-process abstract Unix domain socket bridge between Kotlin (Android Keystore, WindowInsets,
 * IME input type) and safe Rust (`std::os::unix::net::UnixStream`).
 *
 * Security:
 * 1. Kernel-enforced `SO_PEERCRED`: rejects any client whose UID or PID does not match this process.
 * 2. Per-launch 256-bit random session token kept only in process memory (passed via `Os.setenv`),
 *    verified in constant time on every request.
 * 3. Secret values are never logged.
 */
class LocalBridgeServer(
    private val keystore: KeystoreSecretStore,
    private val readInsets: () -> InsetsSnapshot,
    private val onImeKind: (String) -> Unit,
) {
    data class InsetsSnapshot(
        val top: Int = 0,
        val bottom: Int = 0,
        val left: Int = 0,
        val right: Int = 0,
        val imeBottom: Int = 0,
    )

    val socketName: String = "mailcraft-bridge-${randomHex(16)}"
    val token: String = randomHex(32)

    private val running = AtomicBoolean(false)
    private var serverSocket: LocalServerSocket? = null
    private var acceptThread: Thread? = null
    private val imeLock = Any()
    private var imeSeq: Long = 0
    private val imeStates: ArrayDeque<Pair<Long, ImeSnap>> = ArrayDeque()

    data class ImeSnap(
        val text: String,
        val selectionStart: Int,
        val selectionEnd: Int,
        val composeStart: Int,
        val composeEnd: Int,
    )

    fun start() {
        if (!running.compareAndSet(false, true)) return
        val server = LocalServerSocket(socketName)
        serverSocket = server
        acceptThread = Thread(
            {
                while (running.get()) {
                    val client = try {
                        server.accept()
                    } catch (_: Exception) {
                        break
                    }
                    handleClient(client)
                }
            },
            "mailcraft-bridge",
        ).apply {
            isDaemon = true
            start()
        }
    }

    /** Record a GameTextInput snapshot from the UI thread. Text is never logged. */
    fun noteImeState(
        text: String,
        selectionStart: Int = 0,
        selectionEnd: Int = 0,
        composeStart: Int = -1,
        composeEnd: Int = -1,
    ) {
        val clipped = if (text.length > MAX_IME_CHARS) text.substring(0, MAX_IME_CHARS) else text
        val snap = ImeSnap(clipped, selectionStart, selectionEnd, composeStart, composeEnd)
        synchronized(imeLock) {
            imeSeq += 1
            imeStates.addLast(imeSeq to snap)
            while (imeStates.size > MAX_IME_STATES) {
                imeStates.removeFirst()
            }
        }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        try {
            serverSocket?.close()
        } catch (_: Exception) {
            // Ignore close errors during teardown.
        }
        serverSocket = null
    }

    private fun handleClient(client: LocalSocket) {
        try {
            client.use { socket ->
                socket.soTimeout = 5_000
                val creds = socket.peerCredentials
                if (creds == null || creds.uid != Process.myUid() || creds.pid != Process.myPid()) {
                    return
                }
                val reader = BufferedReader(InputStreamReader(socket.inputStream, Charsets.UTF_8))
                val writer = BufferedWriter(OutputStreamWriter(socket.outputStream, Charsets.UTF_8))
                val line = reader.readLine() ?: return
                if (line.length > MAX_REQUEST_CHARS) {
                    writeJson(writer, JSONObject().put("ok", false).put("error", "request too large"))
                    return
                }
                val reply = dispatch(line)
                writeJson(writer, reply)
            }
        } catch (_: Exception) {
            // Never crash or log sensitive request data.
        }
    }

    private fun dispatch(raw: String): JSONObject {
        val req = try {
            JSONObject(raw)
        } catch (_: Exception) {
            return JSONObject().put("ok", false).put("error", "malformed json")
        }
        val givenToken = req.optString("token", "")
        if (!MessageDigest.isEqual(givenToken.toByteArray(Charsets.UTF_8), token.toByteArray(Charsets.UTF_8))) {
            return JSONObject().put("ok", false).put("error", "unauthorized")
        }
        return when (req.optString("op", "")) {
            "secret.get" -> when (val r = keystore.get(req.optString("key", ""))) {
                is KeystoreSecretStore.Result.Ok ->
                    JSONObject().put("ok", true).put("value", r.value ?: JSONObject.NULL)
                is KeystoreSecretStore.Result.Failure -> failureJson(r)
            }
            "secret.set" -> when (val r = keystore.set(req.optString("key", ""), req.optString("value", ""))) {
                is KeystoreSecretStore.Result.Ok -> JSONObject().put("ok", true)
                is KeystoreSecretStore.Result.Failure -> failureJson(r)
            }
            "secret.delete" -> when (val r = keystore.delete(req.optString("key", ""))) {
                is KeystoreSecretStore.Result.Ok -> JSONObject().put("ok", true)
                is KeystoreSecretStore.Result.Failure -> failureJson(r)
            }
            "insets" -> {
                val ins = readInsets()
                JSONObject()
                    .put("ok", true)
                    .put("top", ins.top)
                    .put("bottom", ins.bottom)
                    .put("left", ins.left)
                    .put("right", ins.right)
                    .put("imeBottom", ins.imeBottom)
            }
            "ime.kind" -> {
                onImeKind(req.optString("kind", "normal"))
                JSONObject().put("ok", true)
            }
            "ime.drain" -> {
                val after = req.optLong("after", 0L).coerceAtLeast(0L)
                val states = org.json.JSONArray()
                val seq = synchronized(imeLock) {
                    for (entry in imeStates) {
                        if (entry.first > after) {
                            val snap = entry.second
                            states.put(
                                JSONObject()
                                    .put("text", snap.text)
                                    .put("selectionStart", snap.selectionStart)
                                    .put("selectionEnd", snap.selectionEnd)
                                    .put("composeStart", snap.composeStart)
                                    .put("composeEnd", snap.composeEnd),
                            )
                        }
                    }
                    imeSeq
                }
                JSONObject().put("ok", true).put("seq", seq).put("states", states)
            }
            else -> JSONObject().put("ok", false).put("error", "unknown op")
        }
    }

    private fun failureJson(f: KeystoreSecretStore.Result.Failure): JSONObject {
        val obj = JSONObject().put("ok", false).put("error", f.message)
        if (f.trouble != null) {
            obj.put("trouble", f.trouble)
        }
        return obj
    }

    private fun writeJson(writer: BufferedWriter, obj: JSONObject) {
        writer.write(obj.toString())
        writer.newLine()
        writer.flush()
    }

    companion object {
        private const val MAX_REQUEST_CHARS = 64 * 1024
        private const val MAX_IME_CHARS = 16_384
        private const val MAX_IME_STATES = 64

        private fun randomHex(bytes: Int): String {
            val buf = ByteArray(bytes)
            SecureRandom().nextBytes(buf)
            return buf.joinToString("") { "%02x".format(it) }
        }
    }
}
