package dev.prompt2app.ppdesk_mobile

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * 「记住密码」的 256 位主密钥：随机生成，用系统密钥库里的密钥（取不出来）加密后存在应用私有目录。
 * 设备密码本身在 Rust 里用主密钥加密（rust/src/vault.rs）。
 */
object MasterKey {
    private const val ALIAS = "ppdesk-saved-passwords"
    private const val PREFS = "ppdesk-vault"
    private const val ENTRY = "master-key"
    private const val IV = 12

    /** 密钥库不可用时返回 null：这次不能保存 / 使用密码 */
    fun load(context: Context): ByteArray? = try {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val saved = prefs.getString(ENTRY, null)
        (if (saved != null) open(Base64.decode(saved, Base64.NO_WRAP)) else null) ?: run {
            val key = ByteArray(32).also { SecureRandom().nextBytes(it) }
            // 写不进去就不用：否则下次启动解不开这次保存的密码
            if (prefs.edit().putString(ENTRY, Base64.encodeToString(seal(key), Base64.NO_WRAP)).commit()) key else null
        }
    } catch (e: Exception) {
        Log.w("ppdesk", "系统密钥库不可用，不保存密码：${e.javaClass.simpleName}")
        null
    }

    /** 解不开（换了手机恢复备份、密钥库被清）返回 null，由调用方重新生成；其它错误照常抛出，不覆盖原来的 */
    private fun open(data: ByteArray): ByteArray? {
        val wrap = wrapKey() ?: return null
        if (data.size <= IV) return null
        return try {
            Cipher.getInstance("AES/GCM/NoPadding").run {
                init(Cipher.DECRYPT_MODE, wrap, GCMParameterSpec(128, data, 0, IV))
                doFinal(data, IV, data.size - IV)
            }
        } catch (_: AEADBadTagException) {
            null
        } catch (_: KeyPermanentlyInvalidatedException) {
            null
        }
    }

    private fun seal(key: ByteArray): ByteArray = Cipher.getInstance("AES/GCM/NoPadding").run {
        init(Cipher.ENCRYPT_MODE, wrapKey() ?: newWrapKey())
        iv + doFinal(key)
    }

    private fun wrapKey(): SecretKey? =
        KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.getKey(ALIAS, null) as? SecretKey

    private fun newWrapKey(): SecretKey = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
        init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        generateKey()
    }
}
