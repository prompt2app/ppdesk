//! 「记住密码」的系统加密（格式与 PC 端 ppdesk-core/src/vault.rs 相同，配置里存 `kc:` 开头的密文）：
//! - iOS：钥匙串里只放一把随机的 256 位主密钥（服务名 [`KEYCHAIN_SERVICE`]，账户 `master-key`），
//!   设备密码用 AES-256-GCM 加密（附加数据 = 设备 ID），存成 `kc:<base64(nonce|密文)>`。
//! - Android：主密钥由 `MasterKey.kt` 用系统密钥库（Keystore）里的密钥加密保存，启动时解开交给 [`set_master_key`]；密码的加密和格式与 iOS 相同。
//! - 其它平台、Android 密钥库不可用时：[`NoVault`]，不保存。
//! 解不开（钥匙串被清 / 数据被改）时当作没有保存，由调用方清掉。
use ppdesk_core::store::{b64_decode, b64_encode};
use ppdesk_core::vault::Vault;
use std::sync::Arc;

/// 钥匙串条目的服务名（与 PC 端 MAC_SERVICE 一致）
pub const KEYCHAIN_SERVICE: &str = "PP远程 Rust 保存的设备密码";

/// 不能保存
#[allow(dead_code)]
pub struct NoVault;

impl Vault for NoVault {
    fn available(&self) -> bool {
        false
    }
    fn seal(&self, _device_id: &str, _pw: &str) -> Option<String> {
        None
    }
    fn open(&self, _device_id: &str, _token: &str) -> Option<String> {
        None
    }
}

/// 本平台的系统加密：iOS 用钥匙串，Android 用密钥库，其它平台不可用
pub fn platform() -> Arc<dyn Vault> {
    #[cfg(target_os = "ios")]
    {
        Arc::new(ios::IosVault::new(KEYCHAIN_SERVICE))
    }
    #[cfg(target_os = "android")]
    if let Some(k) = ANDROID_KEY.get() {
        return Arc::new(KeyVault(*k));
    }
    #[cfg(not(target_os = "ios"))]
    {
        Arc::new(NoVault)
    }
}

#[cfg(target_os = "android")]
static ANDROID_KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();

/// Android 启动时（Dart 初始化核心之前）交来主密钥；长度不对就不用，按不能保存处理
#[cfg(target_os = "android")]
pub fn set_master_key(k: &[u8]) {
    if let Ok(k) = <[u8; 32]>::try_from(k) {
        let _ = ANDROID_KEY.set(k);
    }
}

fn seal_token(key: &[u8; 32], device_id: &str, pw: &str) -> Option<String> {
    Some(format!("kc:{}", b64_encode(&gcm::seal(key, device_id, pw.as_bytes())?)))
}

fn open_token(key: &[u8; 32], device_id: &str, token: &str) -> Option<String> {
    String::from_utf8(gcm::open(key, device_id, &b64_decode(token.strip_prefix("kc:")?)?)?).ok()
}

/// 主密钥已经在手里（Android）
#[cfg(any(target_os = "android", test))]
struct KeyVault([u8; 32]);

#[cfg(any(target_os = "android", test))]
impl Vault for KeyVault {
    fn available(&self) -> bool {
        true
    }
    fn seal(&self, device_id: &str, pw: &str) -> Option<String> {
        seal_token(&self.0, device_id, pw)
    }
    fn open(&self, device_id: &str, token: &str) -> Option<String> {
        open_token(&self.0, device_id, token)
    }
}

/// AES-256-GCM：nonce(12) | 密文 | tag，附加数据 = 设备 ID
mod gcm {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
    use ring::rand::{SecureRandom, SystemRandom};

    pub fn seal(key: &[u8; 32], aad: &str, pw: &[u8]) -> Option<Vec<u8>> {
        let k = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
        let mut n = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut n).ok()?;
        let mut buf = pw.to_vec();
        k.seal_in_place_append_tag(Nonce::assume_unique_for_key(n), Aad::from(aad.as_bytes()), &mut buf).ok()?;
        let mut out = n.to_vec();
        out.extend_from_slice(&buf);
        Some(out)
    }

    pub fn open(key: &[u8; 32], aad: &str, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < NONCE_LEN + 16 {
            return None;
        }
        let k = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
        let (n, ct) = data.split_at(NONCE_LEN);
        let mut buf = ct.to_vec();
        let pt = k.open_in_place(Nonce::try_assume_unique_for_key(n).ok()?, Aad::from(aad.as_bytes()), &mut buf).ok()?;
        Some(pt.to_vec())
    }

    #[cfg(target_os = "ios")]
    pub fn random_key() -> Option<[u8; 32]> {
        let mut k = [0u8; 32];
        SystemRandom::new().fill(&mut k).ok()?;
        Some(k)
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use security_framework::passwords::{get_generic_password, set_generic_password};
    use std::sync::Mutex;

    const ACCOUNT: &str = "master-key";

    /// 主密钥读一次后留在内存里；钥匙串里没有时，保存密码时才生成
    pub struct IosVault {
        service: &'static str,
        key: Mutex<Option<[u8; 32]>>,
    }

    impl IosVault {
        pub fn new(service: &'static str) -> IosVault {
            IosVault { service, key: Mutex::new(None) }
        }

        fn key(&self, create: bool) -> Option<[u8; 32]> {
            let mut g = self.key.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(k) = *g {
                return Some(k);
            }
            match get_generic_password(self.service, ACCOUNT) {
                Ok(v) if v.len() == 32 => {
                    let mut k = [0u8; 32];
                    k.copy_from_slice(&v);
                    *g = Some(k);
                    return Some(k);
                }
                Ok(_) => log::warn!("[vault] 钥匙串里的主密钥长度不对，忽略"),
                Err(e) if e.code() == -25300 => {} // errSecItemNotFound
                Err(e) => {
                    log::warn!("[vault] 读钥匙串失败（{e}），不使用保存的密码");
                    return None;
                }
            }
            if !create {
                return None;
            }
            let k = gcm::random_key()?;
            if let Err(e) = set_generic_password(self.service, ACCOUNT, &k) {
                log::warn!("[vault] 写钥匙串失败（{e}），不保存密码");
                return None;
            }
            *g = Some(k);
            Some(k)
        }
    }

    impl Vault for IosVault {
        fn available(&self) -> bool {
            true
        }
        fn seal(&self, device_id: &str, pw: &str) -> Option<String> {
            let k = self.key(true)?;
            seal_token(&k, device_id, pw)
        }
        fn open(&self, device_id: &str, token: &str) -> Option<String> {
            let k = self.key(false)?;
            open_token(&k, device_id, token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_vault_roundtrip() {
        let v = KeyVault([7; 32]);
        let t = v.seal("987654321", "Fixed#123 密码").unwrap();
        assert!(ppdesk_core::vault::is_token(&t), "store 认识的格式，否则重启后会被丢弃");
        assert!(!t.contains("Fixed"));
        assert_eq!(v.open("987654321", &t).as_deref(), Some("Fixed#123 密码"));
        assert_eq!(v.open("111111111", &t), None, "换到别的设备上解不开");
        assert_eq!(KeyVault([8; 32]).open("987654321", &t), None, "主密钥不同解不开");
    }
}
