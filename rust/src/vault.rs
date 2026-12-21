//! 「记住密码」的系统加密（格式与 PC 端 ppdesk-core/src/vault.rs 相同，配置里存 `kc:` 开头的密文）：
//! - iOS：钥匙串里只放一把随机的 256 位主密钥（服务名 [`KEYCHAIN_SERVICE`]，账户 `master-key`），
//!   设备密码用 AES-256-GCM 加密（附加数据 = 设备 ID），存成 `kc:<base64(nonce|密文)>`。
//! - 其它平台：[`NoVault`]，不保存。
//! 解不开（钥匙串被清 / 数据被改）时当作没有保存，由调用方清掉。
use ppdesk_core::vault::Vault;
use std::sync::Arc;

/// 钥匙串条目的服务名（与 PC 端 MAC_SERVICE 一致）
pub const KEYCHAIN_SERVICE: &str = "PP远程 Rust 保存的设备密码";

/// 不能保存（非 iOS 平台）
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

/// 本平台的系统加密：iOS 用钥匙串，其它平台不可用
pub fn platform() -> Arc<dyn Vault> {
    #[cfg(target_os = "ios")]
    {
        Arc::new(ios::IosVault::new(KEYCHAIN_SERVICE))
    }
    #[cfg(not(target_os = "ios"))]
    {
        Arc::new(NoVault)
    }
}

/// AES-256-GCM：nonce(12) | 密文 | tag，附加数据 = 设备 ID
#[cfg(target_os = "ios")]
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

    pub fn random_key() -> Option<[u8; 32]> {
        let mut k = [0u8; 32];
        SystemRandom::new().fill(&mut k).ok()?;
        Some(k)
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use ppdesk_core::store::{b64_decode, b64_encode};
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
            Some(format!("kc:{}", b64_encode(&gcm::seal(&k, device_id, pw.as_bytes())?)))
        }
        fn open(&self, device_id: &str, token: &str) -> Option<String> {
            let raw = b64_decode(token.strip_prefix("kc:")?)?;
            let k = self.key(false)?;
            String::from_utf8(gcm::open(&k, device_id, &raw)?).ok()
        }
    }
}
