//! 单一管理器持有本地授权表。这里只判断公钥授权，不证明私钥持有或设备身份。
use serde::{Deserialize, Serialize};
use ssh_key::{Algorithm, HashAlg, PublicKey};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrustEntry {
    pub name: String,
    pub public_key: String,
    #[serde(rename = "addedAt")]
    pub added_at_ms: u64,
    #[serde(rename = "lastUsedAt")]
    pub last_used_at_ms: u64,
    /// 0 表示始终信任。
    #[serde(rename = "expiresAt")]
    pub expires_at_ms: u64,
}
fn now() -> Result<u64, String> {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).map_err(|_| "系统时间无效".into())
}
fn parse(text: &str) -> Result<PublicKey, String> {
    let invalid = "需要单个 Ed25519 公钥";
    let text = text.trim();
    if text.len() > 4096 || text.chars().any(char::is_control) {
        return Err(invalid.into());
    }
    let line = if text.contains(' ') { text.to_owned() } else { format!("ssh-ed25519 {text}") };
    let key = PublicKey::from_openssh(&line).map_err(|_| invalid)?;
    if key.algorithm() != Algorithm::Ed25519 {
        return Err(invalid.into());
    }
    Ok(PublicKey::new(key.key_data().clone(), ""))
}
pub fn fingerprint(pk: &PublicKey) -> String {
    pk.fingerprint(HashAlg::Sha256).to_string()
}
pub fn public_fingerprint(text: &str) -> Result<String, String> {
    parse(text).map(|key| fingerprint(&key))
}
fn id(text: &str) -> Result<String, String> {
    if text.starts_with("SHA256:") {
        Ok(text.to_string())
    } else {
        parse(text).map(|key| fingerprint(&key))
    }
}
impl TrustEntry {
    pub fn summary(&self) -> Result<serde_json::Value, String> {
        Ok(
            serde_json::json!({"name":self.name, "fingerprint":public_fingerprint(&self.public_key)?, "expiresAt":self.expires_at_ms, "lastUsedAt":self.last_used_at_ms}),
        )
    }
    fn active(&self, at: u64) -> bool {
        at >= self.added_at_ms && (self.expires_at_ms == 0 || at < self.expires_at_ms)
    }
}
type Entries = BTreeMap<String, TrustEntry>;
pub struct TrustStore {
    path: PathBuf,
    entries: Entries,
}
impl TrustStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        let rows: Vec<TrustEntry> = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "信任列表格式错误")?,
            Err(e) if e.kind() == ErrorKind::NotFound => vec![],
            Err(e) => return Err(e.to_string()),
        };
        let mut entries = Entries::new();
        for row in rows {
            let key = parse(&row.public_key)?;
            if entries.insert(fingerprint(&key), row).is_some() {
                return Err("信任列表存在重复密钥".into());
            }
        }
        Ok(Self { path: path.to_owned(), entries })
    }
    pub fn list(&self) -> Vec<TrustEntry> {
        let Ok(at) = now() else { return vec![] };
        self.entries.values().filter(|e| e.active(at)).cloned().collect()
    }
    // 授权写入失败不能在内存中生效。临时文件与目标同目录，避免跨卷替换。
    fn save(&mut self, mut next: Entries) -> Result<(), String> {
        let at = now()?;
        next.retain(|_, e| e.expires_at_ms == 0 || e.expires_at_ms > at);
        let dir = self.path.parent().ok_or("无效路径")?;
        // 被控端第一次被配对时 ssh/ 目录可能还没有（只有当过协助方才会建）
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer(file.as_file_mut(), &next.values().collect::<Vec<_>>()).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(&self.path).map_err(|e| e.to_string())?;
        self.entries = next;
        Ok(())
    }
    pub fn add(&mut self, name: &str, key: &str, expires_at_ms: u64) -> Result<TrustEntry, String> {
        let at = now()?;
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err("设备名无效".into());
        }
        if expires_at_ms != 0 && expires_at_ms <= at {
            return Err("授权已过期".into());
        }
        let pk = parse(key)?;
        let fp = fingerprint(&pk);
        let old = self.entries.get(&fp).filter(|e| e.active(at));
        let row = TrustEntry {
            name: name.into(),
            public_key: pk.to_openssh().map_err(|e| e.to_string())?,
            added_at_ms: old.map_or(at, |e| e.added_at_ms),
            last_used_at_ms: old.map_or(0, |e| e.last_used_at_ms),
            expires_at_ms,
        };
        let mut next = self.entries.clone();
        next.insert(fp, row.clone());
        self.save(next)?;
        Ok(row)
    }
    pub fn remove(&mut self, key: &str) -> Result<bool, String> {
        let mut next = self.entries.clone();
        if next.remove(&id(key)?).is_none() {
            return Ok(false);
        }
        self.save(next)?;
        Ok(true)
    }
    pub fn set_expiry(&mut self, key: &str, expiry: u64) -> Result<bool, String> {
        let at = now()?;
        let mut next = self.entries.clone();
        let Some(e) = next.get_mut(&id(key)?).filter(|e| e.active(at)) else { return Ok(false) };
        e.expires_at_ms = expiry;
        self.save(next)?;
        Ok(true)
    }
    /// 仅在签名和本机许可验过后调用，不能用作公钥探测接口。
    pub fn authorized(&mut self, key: &PublicKey) -> Option<TrustEntry> {
        let at = now().ok()?;
        let fp = fingerprint(key);
        let mut e = self.entries.get(&fp)?.clone();
        if !e.active(at) {
            return None;
        }
        e.last_used_at_ms = at;
        let mut next = self.entries.clone();
        next.insert(fp.clone(), e);
        self.save(next).ok()?;
        self.entries.get(&fp).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RAW: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB";
    const FP: &str = "SHA256:RXm/ruZ0eTzRXKwi1AQEDynB0VgHQ2ac9KPSFdf/YnA";
    fn setup() -> (tempfile::TempDir, TrustStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::open(&dir.path().join("trust.json")).unwrap();
        (dir, store)
    }
    #[test]
    fn add_creates_missing_parent_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh/trust.json");
        TrustStore::open(&path).unwrap().add("技术支持", RAW, 0).unwrap();
        assert_eq!(TrustStore::open(&path).unwrap().list().len(), 1);
    }
    #[test]
    fn management_uses_fingerprint_without_exposing_key() {
        let (_d, mut s) = setup();
        let e = s.add("技术支持", RAW, 0).unwrap();
        let view = e.summary().unwrap();
        assert_eq!(view["fingerprint"], FP);
        assert_eq!(view["expiresAt"], 0);
        assert!(!view.to_string().contains(RAW));
    }
    #[test]
    fn add_parses_openssh_key_and_lists_it() {
        let (d, mut s) = setup();
        let e = s.add("客服", &format!("ssh-ed25519 {RAW} comment"), 0).unwrap();
        assert_eq!(e.public_key, format!("ssh-ed25519 {RAW}"));
        assert_eq!(fingerprint(&parse(RAW).unwrap()), FP);
        assert_eq!(TrustStore::open(&d.path().join("trust.json")).unwrap().list(), vec![e]);
    }
    #[test]
    fn add_rejects_garbage_key() {
        let (_d, mut s) = setup();
        for bad in ["garbage", "ssh-rsa AAAA", &format!("ssh-ed25519 {RAW}\nssh-ed25519 {RAW}")] {
            assert!(s.add("a", bad, 0).is_err());
        }
        assert!(s.list().is_empty());
    }
    #[test]
    fn duplicate_key_updates_name_not_count() {
        let (_d, mut s) = setup();
        s.add("a", RAW, 0).unwrap();
        s.add("b", &format!("ssh-ed25519 {RAW}"), u64::MAX).unwrap();
        assert_eq!(s.list().len(), 1);
        assert_eq!(s.list()[0].name, "b");
        assert_eq!(s.list()[0].expires_at_ms, u64::MAX);
    }
    #[test]
    fn remove_by_fingerprint_works() {
        let (d, mut s) = setup();
        s.add("a", RAW, 0).unwrap();
        assert!(s.remove("YnA").is_err());
        assert!(!s.remove("SHA256:YnA").unwrap());
        assert!(s.remove(FP).unwrap());
        assert!(TrustStore::open(&d.path().join("trust.json")).unwrap().list().is_empty());
    }
    #[test]
    fn expired_entry_is_not_authorized_and_not_listed() {
        let (_d, mut s) = setup();
        let k = parse(RAW).unwrap();
        s.add("a", RAW, 0).unwrap();
        assert!(s.authorized(&k).is_some());
        assert!(s.set_expiry(FP, 1).unwrap());
        assert!(s.authorized(&k).is_none());
        assert!(s.list().is_empty());
        assert!(!s.set_expiry(FP, 0).unwrap());
    }
    #[cfg(unix)]
    #[test]
    fn file_mode_is_0600_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let (d, mut s) = setup();
        s.add("a", RAW, 0).unwrap();
        assert_eq!(std::fs::metadata(d.path().join("trust.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    #[test]
    fn unknown_key_and_damaged_store_fail_closed() {
        let (d, mut s) = setup();
        s.add("a", RAW, 0).unwrap();
        let other = parse("AAAAC3NzaC1lZDI1NTE5AAAAIAICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIC").unwrap();
        assert!(s.authorized(&other).is_none());
        let p = d.path().join("trust.json");
        std::fs::write(&p, b"[{}").unwrap();
        assert!(TrustStore::open(&p).is_err());
    }
}
