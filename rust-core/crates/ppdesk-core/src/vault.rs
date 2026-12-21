//! 控制端「记住密码」的系统加密（协议与规则见 main 分支 docs/protocol.md「控制端记住密码」，与 Electron 版 0.1.10 互通）。
//!
//! 只保存对方的**固定密码**，存在历史设备记录里（config.json 的 `devices[].savedPw`），绝不明文落盘、不写日志、不交给界面：
//! - mac：钥匙串里放一把随机的 256 位主密钥（服务名 [`MAC_SERVICE`]），密码用 AES-256-GCM 加密（附加数据 = 设备 ID），
//!   存成 `kc:<base64(nonce|密文)>`。只有一个钥匙串条目，ad-hoc 签名的新版本第一次读时系统最多问一次（与 Electron 的 safeStorage 相同）。
//! - Windows：DPAPI（CryptProtectData，当前用户，附加熵含设备 ID），存成 `dpapi:<base64>`。
//! - 其它平台：不可用，不保存。
//! - 测试（dev-flags 的 PPDESK_FAKE_SAFESTORAGE=1，与 Electron 版同名）：[`FakeVault`]，`fake:` 前缀，不碰系统钥匙串。
//!
//! 解不开（换了系统账户 / 钥匙串被重置 / 数据被改）时当作没有保存，由调用方清掉。

use crate::store::{b64_decode, b64_encode};
use std::sync::Arc;

/// 密码最长 64 个字符（与 Electron 版 setDevicePassword 相同）
pub const MAX_PW_CHARS: usize = 64;

/// mac 钥匙串条目的服务名（在「钥匙串访问」里能看到）
pub const MAC_SERVICE: &str = "PP远程 Rust 保存的设备密码";

pub trait Vault: Send + Sync {
    /// 能不能保存（系统加密可用）
    fn available(&self) -> bool;
    /// 加密，返回存进配置的字符串；失败返回 None（不保存）
    fn seal(&self, device_id: &str, pw: &str) -> Option<String>;
    /// 解密；没有 / 解不开返回 None
    fn open(&self, device_id: &str, token: &str) -> Option<String>;
}

/// 配置里的 savedPw 是不是本模块认识的格式（其它一律丢弃，见 store.rs sanitize_device）
pub fn is_token(s: &str) -> bool {
    let body = ["kc:", "dpapi:", "fake:"].iter().find_map(|p| s.strip_prefix(p));
    let Some(body) = body else { return false };
    (4..=8192).contains(&body.len())
        && body.trim_end_matches('=').bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        && body.len() - body.trim_end_matches('=').len() <= 2
}

/// 不能保存（Linux 等）
pub struct NoVault;

impl Vault for NoVault {
    fn available(&self) -> bool {
        false
    }
    fn seal(&self, _: &str, _: &str) -> Option<String> {
        None
    }
    fn open(&self, _: &str, _: &str) -> Option<String> {
        None
    }
}

/// 测试用：不碰系统钥匙串（简单异或，**不是**加密，只在 dev-flags 下启用）
pub struct FakeVault;

fn fake_xor(device_id: &str, data: &[u8]) -> Vec<u8> {
    let key: Vec<u8> = format!("{device_id}|ppdesk-fake-vault").into_bytes();
    data.iter().enumerate().map(|(i, b)| b ^ key[i % key.len()]).collect()
}

impl Vault for FakeVault {
    fn available(&self) -> bool {
        true
    }
    fn seal(&self, device_id: &str, pw: &str) -> Option<String> {
        Some(format!("fake:{}", b64_encode(&fake_xor(device_id, pw.as_bytes()))))
    }
    fn open(&self, device_id: &str, token: &str) -> Option<String> {
        let raw = b64_decode(token.strip_prefix("fake:")?)?;
        String::from_utf8(fake_xor(device_id, &raw)).ok()
    }
}

/// 本平台的系统加密
pub fn platform() -> Arc<dyn Vault> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(mac::MacVault::new(MAC_SERVICE))
    }
    #[cfg(windows)]
    {
        Arc::new(win::DpapiVault)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Arc::new(NoVault)
    }
}

/// AES-256-GCM：nonce(12) | 密文 | tag，附加数据 = 设备 ID
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use security_framework::passwords::{get_generic_password, set_generic_password};
    use std::sync::Mutex;

    const ACCOUNT: &str = "master-key";

    /// 主密钥读一次后留在内存里（与 Chromium safeStorage 相同）；钥匙串里没有时，保存密码时才生成
    pub struct MacVault {
        service: &'static str,
        key: Mutex<Option<[u8; 32]>>,
    }

    impl MacVault {
        pub fn new(service: &'static str) -> MacVault {
            MacVault { service, key: Mutex::new(None) }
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

    impl Vault for MacVault {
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

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    pub struct DpapiVault;

    fn entropy(device_id: &str) -> Vec<u8> {
        format!("ppdesk-rs-saved-pw|{device_id}").into_bytes()
    }

    fn blob(v: &mut [u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: v.len() as u32, pbData: v.as_mut_ptr() }
    }

    /// 取出 DPAPI 分配的输出并释放
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if out.pbData.is_null() {
            return vec![];
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut core::ffi::c_void)));
        v
    }

    impl Vault for DpapiVault {
        fn available(&self) -> bool {
            true
        }
        fn seal(&self, device_id: &str, pw: &str) -> Option<String> {
            let mut data = pw.as_bytes().to_vec();
            let mut ent = entropy(device_id);
            let (input, ent_b) = (blob(&mut data), blob(&mut ent));
            let mut out = CRYPT_INTEGER_BLOB::default();
            let r = unsafe {
                CryptProtectData(&input, windows::core::PCWSTR::null(), Some(&ent_b), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            };
            if let Err(e) = r {
                log::warn!("[vault] DPAPI 加密失败（{e}），不保存密码");
                return None;
            }
            let v = unsafe { take(out) };
            (!v.is_empty()).then(|| format!("dpapi:{}", b64_encode(&v)))
        }
        fn open(&self, device_id: &str, token: &str) -> Option<String> {
            let mut raw = b64_decode(token.strip_prefix("dpapi:")?)?;
            let mut ent = entropy(device_id);
            let (input, ent_b) = (blob(&mut raw), blob(&mut ent));
            let mut out = CRYPT_INTEGER_BLOB::default();
            let r = unsafe { CryptUnprotectData(&input, None, Some(&ent_b), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
            if r.is_err() {
                return None;
            }
            String::from_utf8(unsafe { take(out) }).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_vault_round_trip_and_binds_device() {
        let v = FakeVault;
        let t = v.seal("123456789", "Abc#123").unwrap();
        assert!(t.starts_with("fake:") && is_token(&t), "{t}");
        assert!(!t.contains("Abc#123"));
        assert_eq!(v.open("123456789", &t).as_deref(), Some("Abc#123"));
        assert_ne!(v.open("987654321", &t).as_deref(), Some("Abc#123"), "换了设备 ID 解不出原密码");
        assert_eq!(v.open("123456789", "kc:AAAA"), None);
    }

    #[test]
    fn token_format() {
        assert!(is_token("kc:QUJDRA=="));
        assert!(is_token("dpapi:QUJDREVG"));
        assert!(!is_token("enc:QUJDRA=="), "Electron 的 safeStorage 格式 Rust 版解不开");
        assert!(!is_token("plain:QUJDRA=="));
        assert!(!is_token("kc:"));
        assert!(!is_token("kc:QU JD"));
        assert!(!is_token("kc:QUJD==="));
        assert!(!is_token("Abc#123"));
    }

    #[test]
    fn gcm_round_trip_binds_aad() {
        let k = gcm::random_key().unwrap();
        let c = gcm::seal(&k, "123456789", b"pw-1").unwrap();
        assert_eq!(gcm::open(&k, "123456789", &c).as_deref(), Some(&b"pw-1"[..]));
        assert_eq!(gcm::open(&k, "000000000", &c), None, "附加数据（设备 ID）不对时解不开");
        let mut bad = c.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(gcm::open(&k, "123456789", &bad), None);
        assert_eq!(gcm::open(&gcm::random_key().unwrap(), "123456789", &c), None);
        assert_eq!(gcm::open(&k, "123456789", &c[..10]), None);
    }

    /// 真钥匙串（会在登录钥匙串里建一个测试条目再删掉）：`cargo test -p ppdesk-core mac_keychain -- --ignored`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn mac_keychain_round_trip() {
        const SVC: &str = "PP远程 Rust 单元测试（可删除）";
        let _ = security_framework::passwords::delete_generic_password(SVC, "master-key");
        let v = mac::MacVault::new(SVC);
        assert_eq!(v.open("123456789", "kc:QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo="), None, "没有主密钥时解不开、也不建");
        let t = v.seal("123456789", "Fixed#123").unwrap();
        assert!(t.starts_with("kc:") && is_token(&t));
        // 新实例（模拟重启）从钥匙串读主密钥
        assert_eq!(mac::MacVault::new(SVC).open("123456789", &t).as_deref(), Some("Fixed#123"));
        assert_eq!(mac::MacVault::new(SVC).open("987654321", &t), None);
        security_framework::passwords::delete_generic_password(SVC, "master-key").unwrap();
        assert_eq!(mac::MacVault::new(SVC).open("123456789", &t), None, "钥匙串里的主密钥没了就解不开");
    }

    #[test]
    fn no_vault_saves_nothing() {
        assert!(!NoVault.available());
        assert_eq!(NoVault.seal("123456789", "x"), None);
    }
}
