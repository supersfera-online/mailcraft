package io.github.billsecond.mailcraft

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.UserNotAuthenticatedException
import java.io.File
import java.security.KeyStore
import java.security.MessageDigest
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Credential store backed by a non-exportable AES-256-GCM key in the Android Keystore.
 *
 * Ciphertext and IV live under app-private internal storage (`<filesDir>/mailcraft/keystore_secrets/`),
 * named by the SHA-256 of the lookup key so neither secrets nor account addresses appear in plain
 * text on disk or in logs.
 */
class KeystoreSecretStore(private val baseDir: File) {
    sealed class Result<out T> {
        data class Ok<T>(val value: T) : Result<T>()
        data class Failure(val trouble: String?, val message: String) : Result<Nothing>()
    }

    private val lock = Any()
    private val secretsDir = File(baseDir, "mailcraft/keystore_secrets")

    fun get(key: String): Result<String?> = synchronized(lock) {
        if (key.isEmpty() || key.length > MAX_KEY_LEN) {
            return Result.Ok(null)
        }
        val file = entryFile(key)
        if (!file.isFile) {
            return Result.Ok(null)
        }
        try {
            val raw = file.readBytes()
            if (raw.size < HEADER_LEN + GCM_TAG_BYTES) {
                file.delete()
                return Result.Ok(null)
            }
            val version = raw[0].toInt() and 0xFF
            val ivLen = raw[1].toInt() and 0xFF
            if (version != FORMAT_VERSION || ivLen != GCM_IV_BYTES || raw.size <= 2 + ivLen + GCM_TAG_BYTES) {
                file.delete()
                return Result.Ok(null)
            }
            val iv = raw.copyOfRange(2, 2 + ivLen)
            val ciphertext = raw.copyOfRange(2 + ivLen, raw.size)
            val secretKey = getOrCreateKey()
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, secretKey, GCMParameterSpec(GCM_TAG_BITS, iv))
            val plaintext = cipher.doFinal(ciphertext)
            Result.Ok(String(plaintext, Charsets.UTF_8))
        } catch (_: AEADBadTagException) {
            // Corrupted entry or key rotated; drop unreadable ciphertext and ask the user again.
            file.delete()
            Result.Ok(null)
        } catch (_: KeyPermanentlyInvalidatedException) {
            deleteInvalidatedKey()
            file.delete()
            Result.Ok(null)
        } catch (_: UnrecoverableKeyException) {
            deleteInvalidatedKey()
            file.delete()
            Result.Ok(null)
        } catch (e: UserNotAuthenticatedException) {
            Result.Failure("locked", "Android Keystore is locked: ${e.javaClass.simpleName}")
        } catch (e: Exception) {
            Result.Failure("unavailable", "Android Keystore unavailable: ${e.javaClass.simpleName}")
        }
    }

    fun set(key: String, value: String): Result<Unit> = synchronized(lock) {
        if (key.isEmpty() || key.length > MAX_KEY_LEN || value.length > MAX_VALUE_LEN) {
            return Result.Failure(null, "invalid credential key or length")
        }
        try {
            if (!secretsDir.exists() && !secretsDir.mkdirs()) {
                return Result.Failure("unavailable", "cannot create private keystore directory")
            }
            val secretKey = getOrCreateKey()
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.ENCRYPT_MODE, secretKey)
            val iv = cipher.iv
            if (iv == null || iv.size != GCM_IV_BYTES) {
                return Result.Failure("unavailable", "unexpected Android Keystore IV length")
            }
            val ciphertext = cipher.doFinal(value.toByteArray(Charsets.UTF_8))
            val blob = ByteArray(2 + iv.size + ciphertext.size)
            blob[0] = FORMAT_VERSION.toByte()
            blob[1] = iv.size.toByte()
            System.arraycopy(iv, 0, blob, 2, iv.size)
            System.arraycopy(ciphertext, 0, blob, 2 + iv.size, ciphertext.size)

            val target = entryFile(key)
            val tmp = File(secretsDir, "${target.name}.tmp")
            tmp.writeBytes(blob)
            if (!tmp.renameTo(target)) {
                tmp.delete()
                return Result.Failure("unavailable", "cannot persist encrypted credential")
            }
            Result.Ok(Unit)
        } catch (e: KeyPermanentlyInvalidatedException) {
            deleteInvalidatedKey()
            Result.Failure("unavailable", "Android Keystore key invalidated: ${e.javaClass.simpleName}")
        } catch (e: UserNotAuthenticatedException) {
            Result.Failure("locked", "Android Keystore is locked: ${e.javaClass.simpleName}")
        } catch (e: Exception) {
            Result.Failure("unavailable", "Android Keystore failed: ${e.javaClass.simpleName}")
        }
    }

    fun delete(key: String): Result<Unit> = synchronized(lock) {
        if (key.isNotEmpty() && key.length <= MAX_KEY_LEN) {
            entryFile(key).delete()
        }
        Result.Ok(Unit)
    }

    private fun entryFile(key: String): File {
        val digest = MessageDigest.getInstance("SHA-256").digest(key.toByteArray(Charsets.UTF_8))
        val hex = digest.joinToString("") { "%02x".format(it) }
        return File(secretsDir, "$hex.bin")
    }

    private fun getOrCreateKey(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getKey(KEY_ALIAS, null) as? SecretKey)?.let { return it }
        val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setRandomizedEncryptionRequired(true)
            .build()
        keyGenerator.init(spec)
        return keyGenerator.generateKey()
    }

    private fun deleteInvalidatedKey() {
        try {
            val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
            if (ks.containsAlias(KEY_ALIAS)) {
                ks.deleteEntry(KEY_ALIAS)
            }
        } catch (_: Exception) {
            // Best-effort cleanup only.
        }
    }

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "io.github.billsecond.mailcraft.secrets.v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val FORMAT_VERSION = 1
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BITS = 128
        private const val GCM_TAG_BYTES = 16
        private const val HEADER_LEN = 2 + GCM_IV_BYTES
        private const val MAX_KEY_LEN = 512
        private const val MAX_VALUE_LEN = 32 * 1024
    }
}
