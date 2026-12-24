package io.github.billsecond.mailcraft

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.UserNotAuthenticatedException
import android.util.Base64
import java.io.DataInputStream
import java.io.EOFException
import java.io.File
import java.security.KeyStore
import java.security.MessageDigest
import javax.crypto.BadPaddingException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** One authenticated record per sign-in. Only ciphertext and the public IV leave memory. */
object MailSecrets {
    private const val PROVIDER = "AndroidKeyStore"
    private const val CIPHER = "AES/GCM/NoPadding"
    private const val IV_BYTES = 12
    private const val TAG_BYTES = 16
    private const val MAX_BYTES = 64_000 // 16 desktop pieces × 1000 scalars × 4 UTF-8 bytes

    // JNI: get returns the number of bytes copied, zero on a miss. Mutations return zero
    // on success. Never pass exception text, a key, or a credential back as an error.
    private const val OK = 0
    private const val FAILED = -1
    private const val LOCKED = -2
    private var app: Context? = null

    /** Call before NativeActivity.onCreate starts the Rust thread. */
    @JvmStatic
    @Synchronized
    fun install(context: Context) {
        app = context.applicationContext
    }

    private class Slot(dir: File, name: String) {
        val aad = name.toByteArray(Charsets.UTF_8)
        private val digest = MessageDigest.getInstance("SHA-256").digest(aad)
        private val id = Base64.encodeToString(digest, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)
        val alias = "mailcraft.secret.v1.$id"
        val file = File(dir, alias)
        val pending = File(dir, "$alias.tmp")

        private fun keyStore(): KeyStore = KeyStore.getInstance(PROVIDER).apply { load(null) }

        private fun generate(): SecretKey {
            val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
            val spec = KeyGenParameterSpec.Builder(alias, purposes)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true)
                .build()
            return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
                .apply { init(spec) }.generateKey()
        }

        // Even if the keystore is unavailable, still try to remove both files. Conversely,
        // destroying the slot's own key makes a leftover encrypted file unusable.
        fun erase(): Int {
            val removed = remove(file)
            val discarded = remove(pending)
            keyStore().deleteEntry(alias)
            return if (removed && discarded) OK else FAILED
        }

        fun read(out: ByteArray): Int {
            if (!file.exists()) return if (pending.exists()) erase() else OK
            if (!remove(pending)) return FAILED
            val size = file.length()
            val overhead = IV_BYTES + TAG_BYTES
            if (size <= overhead || size > overhead + MAX_BYTES) return erase()
            val iv = ByteArray(IV_BYTES)
            val sealed = ByteArray(size.toInt() - IV_BYTES)
            DataInputStream(file.inputStream()).use {
                it.readFully(iv)
                it.readFully(sealed)
                if (it.read() != -1) return erase()
            }
            val key = keyStore().getKey(alias, null) as? SecretKey ?: return erase()
            val cipher = Cipher.getInstance(CIPHER)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BYTES * 8, iv))
            cipher.updateAAD(aad)
            val plain = cipher.doFinal(sealed)
            try {
                if (plain.isEmpty() || plain.size > out.size) return FAILED
                plain.copyInto(out)
                return plain.size
            } finally {
                plain.fill(0)
            }
        }

        fun write(secret: ByteArray): Int {
            var committed = false
            try {
                committed = replace(secret)
                return if (committed) OK else FAILED
            } finally {
                // A failed replacement must leave no partial record or orphaned first key.
                if (!committed) {
                    if (file.exists()) remove(pending) else erase()
                }
            }
        }

        private fun replace(secret: ByteArray): Boolean {
            val key = keyStore().getKey(alias, null) as? SecretKey ?: generate()
            val cipher = Cipher.getInstance(CIPHER)
            // AndroidKeyStore generates a fresh random IV for every encryption.
            cipher.init(Cipher.ENCRYPT_MODE, key)
            cipher.updateAAD(aad)
            val sealed = cipher.doFinal(secret)
            val iv = cipher.iv
            if (iv.size != IV_BYTES || sealed.size != secret.size + TAG_BYTES) return false
            pending.outputStream().use {
                it.write(iv)
                it.write(sealed)
                it.fd.sync()
            }
            // Same directory: a reader sees the old record or the entire replacement.
            return pending.renameTo(file)
        }
    }

    private fun remove(file: File): Boolean = try {
        !file.exists() || file.delete()
    } catch (_: SecurityException) {
        false
    }

    private fun withSlot(name: String, action: (Slot) -> Int): Int {
        if (name.length > 4096 || !(name.startsWith("password:") || name.startsWith("refresh:")) ||
            name.substringAfter(':').isBlank()
        ) return FAILED
        return try {
            val dir = app?.noBackupFilesDir ?: return FAILED
            val slot = Slot(dir, name)
            try {
                action(slot)
            } catch (_: KeyPermanentlyInvalidatedException) {
                slot.erase()
                FAILED
            }
        } catch (_: UserNotAuthenticatedException) {
            LOCKED
        } catch (_: Exception) {
            FAILED
        }
    }

    @JvmStatic
    @Synchronized
    fun get(name: String, out: ByteArray): Int = withSlot(name) { slot ->
        try {
            slot.read(out)
        } catch (_: BadPaddingException) {
            // Includes AEADBadTagException. A damaged record is a miss, not a locked store.
            slot.erase()
        } catch (_: EOFException) {
            slot.erase()
        }
    }

    @JvmStatic
    @Synchronized
    fun set(name: String, secret: ByteArray): Int = try {
        if (secret.size !in 1..MAX_BYTES) FAILED else withSlot(name) { it.write(secret) }
    } finally {
        secret.fill(0)
    }

    @JvmStatic
    @Synchronized
    fun delete(name: String): Int = withSlot(name) { it.erase() }
}
