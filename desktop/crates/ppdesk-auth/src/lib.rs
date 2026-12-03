//! PP远程验证码认证：SPAKE2（乘法群版本，RFC 3526 group 14）+ DTLS 指纹绑定（fmac）。
//!
//! 逐函数移植自 Electron 版 `src/main/auth.js`，要求**字节级一致**，由
//! `desktop/testdata/auth-vectors.json`（用 auth.js 真实函数生成）做单测。
//!
//! 安全说明：`num-bigint` 的 `modpow` 不是常数时间。被控端的 y、控制端的 x 每次握手都重新生成，
//! 攻击者最多只能对单次握手做计时测量，风险与 Electron 版（JS BigInt，同样非常数时间）相当，可以接受。

use hmac::{Hmac, Mac};
use num_bigint::BigUint;
use num_traits::One;
use sha2::{Digest, Sha256, Sha512};
use std::sync::OnceLock;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// 会话密钥 K（sha256 输出）
pub type SessionKey = [u8; 32];

/// 群元素的 hex 长度（2048 位 = 256 字节 = 512 hex 字符）
pub const ELEM_HEX: usize = 512;

const P_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3D",
    "C2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F",
    "83655D23DCA3AD961C62F356208552BB9ED529077096966D",
    "670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9",
    "DE2BCBF6955817183995497CEA956AE515D2261898FA0510",
    "15728E5A8AACAA68FFFFFFFFFFFFFFFF"
);

/// 验证方式。顺序即 auth.js 的 `VERIFY_TYPES = ['temp', 'fixed']`，hostVerify / viewerRespond 都按这个顺序遍历。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VerifyType {
    Temp,
    Fixed,
}

impl VerifyType {
    pub const ALL: [VerifyType; 2] = [VerifyType::Temp, VerifyType::Fixed];

    pub fn as_str(self) -> &'static str {
        match self {
            VerifyType::Temp => "temp",
            VerifyType::Fixed => "fixed",
        }
    }

    pub fn parse(s: &str) -> Option<VerifyType> {
        match s {
            "temp" => Some(VerifyType::Temp),
            "fixed" => Some(VerifyType::Fixed),
            _ => None,
        }
    }
}

/// 群参数（懒初始化）
pub struct Group {
    pub p: BigUint,
    pub q: BigUint,
    pub g: BigUint,
    pub m: BigUint,
    pub n: BigUint,
}

pub fn group() -> &'static Group {
    static G: OnceLock<Group> = OnceLock::new();
    G.get_or_init(|| {
        let p = BigUint::parse_bytes(P_HEX.as_bytes(), 16).expect("P");
        let q = (&p - BigUint::one()) >> 1;
        let g = BigUint::from(2u32);
        let m = hash_to_group_with(&p, "PPDesk SPAKE2 M v1");
        let n = hash_to_group_with(&p, "PPDesk SPAKE2 N v1");
        Group { p, q, g, m, n }
    })
}

fn hash_to_group_with(p: &BigUint, label: &str) -> BigUint {
    let mut buf = Vec::with_capacity(320);
    for i in 0..5 {
        let mut h = Sha512::new();
        h.update(format!("{label}|{i}").as_bytes());
        buf.extend_from_slice(&h.finalize());
    }
    let h = BigUint::from_bytes_be(&buf) % p;
    h.modpow(&BigUint::from(2u32), p)
}

/// 把任意标签映射到 q 阶子群：sha512(label|0..4) 拼接 mod p 再平方
pub fn hash_to_group(label: &str) -> BigUint {
    hash_to_group_with(&group().p, label)
}

/// 群元素编码：512 字符小写 hex，左补 0
pub fn to_hex(x: &BigUint) -> String {
    format!("{:0>width$}", x.to_str_radix(16), width = ELEM_HEX)
}

/// 标量/w 的 hex：不补零的小写 hex（等同 JS `BigInt.prototype.toString(16)`）
pub fn scalar_hex(x: &BigUint) -> String {
    x.to_str_radix(16)
}

/// 解析并校验群元素：正好 512 hex 字符、1 < x < p-1、x^q mod p == 1；不合法返回 None
pub fn parse_element(hex: &str) -> Option<BigUint> {
    if hex.len() != ELEM_HEX || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let g = group();
    let x = BigUint::parse_bytes(hex.as_bytes(), 16)?;
    if x <= BigUint::one() || x >= &g.p - BigUint::one() {
        return None;
    }
    if !x.modpow(&g.q, &g.p).is_one() {
        return None;
    }
    Some(x)
}

/// JS 正则 `\s` 与 `String.prototype.trim` 认的空白（WhiteSpace + LineTerminator）。
/// 与 Rust `char::is_whitespace` 的差别：JS 有 U+FEFF、没有 U+0085。
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// JS 多行模式下 `^` / `$` 认的行终止符
fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// 验证码规整：临时码去掉全部空白并转大写（不区分大小写）；固定密码只去首尾空白，区分大小写。
pub fn normalize_code(t: VerifyType, code: &str) -> String {
    match t {
        VerifyType::Temp => code.chars().filter(|c| !is_js_space(*c)).collect::<String>().to_uppercase(),
        VerifyType::Fixed => code.trim_matches(is_js_space).to_string(),
    }
}

/// w = BE(sha512(utf8('PPDesk-pw|' + type + '|' + normalizeCode(type, code)))) mod q
pub fn password_scalar(t: VerifyType, code: &str) -> BigUint {
    let mut h = Sha512::new();
    h.update(format!("PPDesk-pw|{}|{}", t.as_str(), normalize_code(t, code)).as_bytes());
    BigUint::from_bytes_be(&h.finalize()) % &group().q
}

/// 随机字节来源（测试里替换成确定性字节流）
pub trait RandomSource {
    fn bytes(&mut self, n: usize) -> Vec<u8>;
}

/// 系统安全随机数
pub struct OsRandom;

impl RandomSource for OsRandom {
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n];
        getrandom::getrandom(&mut v).expect("系统随机数不可用");
        v
    }
}

/// 随机标量 = BE(40 字节) mod q，≤1 时重取
pub fn rand_scalar(rng: &mut dyn RandomSource) -> BigUint {
    let q = &group().q;
    loop {
        let s = BigUint::from_bytes_be(&rng.bytes(40)) % q;
        if s > BigUint::one() {
            return s;
        }
    }
}

/// 16 字节随机 nonce 的小写 hex
pub fn new_nonce() -> String {
    hex::encode(OsRandom.bytes(16))
}

/// 认证上下文：nonce 原样使用；hostId / viewerId 缺失为空串
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub nonce: String,
    pub host_id: String,
    pub viewer_id: String,
}

/// 拼出 K 的原始输入串（单测直接比对）
pub fn key_input(ctx: &Ctx, t: VerifyType, x: &BigUint, y: &BigUint, z: &BigUint, w: &BigUint) -> String {
    ["PPDesk-SPAKE2-v1", t.as_str(), &ctx.nonce, &ctx.host_id, &ctx.viewer_id, &to_hex(x), &to_hex(y), &to_hex(z), &scalar_hex(w)].join("|")
}

fn derive_key(ctx: &Ctx, t: VerifyType, x: &BigUint, y: &BigUint, z: &BigUint, w: &BigUint) -> SessionKey {
    let mut h = Sha256::new();
    h.update(key_input(ctx, t, x, y, z, w).as_bytes());
    h.finalize().into()
}

/// hex(HMAC-SHA256(key, msg))
pub fn hmac_hex(key: &[u8], msg: &str) -> String {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    m.update(msg.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

/// 常数时间比较两个 hex 串：长度相同、a 是 hex；大小写不敏感（对方发大写也能过）
pub fn safe_equal_hex(a: &str, b: &str) -> bool {
    if a.len() != b.len() || a.is_empty() || !a.bytes().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    let (Ok(x), Ok(y)) = (hex::decode(a.to_ascii_lowercase()), hex::decode(b.to_ascii_lowercase())) else {
        return false;
    };
    x.len() == y.len() && bool::from(x.ct_eq(&y))
}

// ---------------------------------------------------------------- 被控端

/// 被控端某一验证方式的本地秘密（只留在本机）
#[derive(Clone)]
pub struct HostSecret {
    pub t: VerifyType,
    pub y: BigUint,
    pub w: BigUint,
    pub big_y: BigUint,
    pub code: String,
}

impl std::fmt::Debug for HostSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSecret").field("t", &self.t).finish_non_exhaustive()
    }
}

/// hostStart 的结果：`ys` 发给控制端（按候选顺序），`secrets` 留在本地
#[derive(Clone, Debug, Default)]
pub struct HostStart {
    pub ys: Vec<(VerifyType, String)>,
    pub secrets: Vec<HostSecret>,
}

/// 被控端：为每个候选验证码生成 SPAKE2 份额。同一类型只取第一个、空码跳过。
pub fn host_start(candidates: &[(VerifyType, String)]) -> HostStart {
    host_start_with(candidates, &mut OsRandom)
}

pub fn host_start_with(candidates: &[(VerifyType, String)], rng: &mut dyn RandomSource) -> HostStart {
    let g = group();
    let mut out = HostStart::default();
    for (t, code) in candidates {
        if code.is_empty() || out.secrets.iter().any(|s| s.t == *t) {
            continue;
        }
        let w = password_scalar(*t, code);
        let y = rand_scalar(rng);
        let big_y = (g.g.modpow(&y, &g.p) * g.n.modpow(&w, &g.p)) % &g.p;
        out.ys.push((*t, to_hex(&big_y)));
        out.secrets.push(HostSecret { t: *t, y, w, big_y, code: code.clone() });
    }
    out
}

/// hostVerify 通过的结果
#[derive(Clone, Debug)]
pub struct HostVerified {
    pub t: VerifyType,
    pub key: SessionKey,
    pub code: String,
}

/// 被控端：校验控制端的 auth 消息。`xs(type)` / `tags(type)` 取对应字段（不是字符串时返回 None）。
/// 按 temp、fixed 顺序遍历本地有秘密的类型，第一个 tag 匹配的胜出。
pub fn host_verify<'a>(
    secrets: &[HostSecret],
    xs: impl Fn(VerifyType) -> Option<&'a str>,
    tags: impl Fn(VerifyType) -> Option<&'a str>,
    ctx: &Ctx,
) -> Option<HostVerified> {
    let g = group();
    let mut hit = None;
    for t in VerifyType::ALL {
        let Some(s) = secrets.iter().find(|s| s.t == t) else { continue };
        let Some(x) = xs(t).and_then(parse_element) else { continue };
        // Z = (X / M^w)^y
        let z = ((&x * g.m.modpow(&(&g.q - &s.w), &g.p)) % &g.p).modpow(&s.y, &g.p);
        let key = derive_key(ctx, t, &x, &s.big_y, &z, &s.w);
        let ok = tags(t).map(|tag| safe_equal_hex(tag, &hmac_hex(&key, "viewer-confirm"))).unwrap_or(false);
        if ok && hit.is_none() {
            hit = Some(HostVerified { t, key, code: s.code.clone() });
        }
    }
    hit
}

/// 被控端确认值 hex(HMAC(K, 'host-confirm'))
pub fn host_confirm(key: &SessionKey) -> String {
    hmac_hex(key, "host-confirm")
}

// ---------------------------------------------------------------- 控制端

/// viewerRespond 的结果
#[derive(Clone, Debug, Default)]
pub struct ViewerResponse {
    pub xs: Vec<(VerifyType, String)>,
    pub tags: Vec<(VerifyType, String)>,
    pub keys: Vec<(VerifyType, SessionKey)>,
}

/// 控制端：用用户输入的码对每个合法的 Y 计算 X、会话密钥和确认值；一个都没有时返回 None
pub fn viewer_respond<'a>(ys: impl Fn(VerifyType) -> Option<&'a str>, code: &str, ctx: &Ctx) -> Option<ViewerResponse> {
    viewer_respond_with(ys, code, ctx, &mut OsRandom)
}

pub fn viewer_respond_with<'a>(
    ys: impl Fn(VerifyType) -> Option<&'a str>,
    code: &str,
    ctx: &Ctx,
    rng: &mut dyn RandomSource,
) -> Option<ViewerResponse> {
    let g = group();
    let mut out = ViewerResponse::default();
    for t in VerifyType::ALL {
        let Some(big_y) = ys(t).and_then(parse_element) else { continue };
        let w = password_scalar(t, code);
        let x = rand_scalar(rng);
        let big_x = (g.g.modpow(&x, &g.p) * g.m.modpow(&w, &g.p)) % &g.p;
        // Z = (Y / N^w)^x
        let z = ((&big_y * g.n.modpow(&(&g.q - &w), &g.p)) % &g.p).modpow(&x, &g.p);
        let key = derive_key(ctx, t, &big_x, &big_y, &z, &w);
        out.xs.push((t, to_hex(&big_x)));
        out.tags.push((t, hmac_hex(&key, "viewer-confirm")));
        out.keys.push((t, key));
    }
    if out.xs.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// 控制端：校验 auth-result 里的被控端确认值，返回协商出的会话密钥
pub fn viewer_finish(keys: &[(VerifyType, SessionKey)], via: &str, confirm: &str) -> Option<SessionKey> {
    let t = VerifyType::parse(via)?;
    let (_, key) = keys.iter().find(|(k, _)| *k == t)?;
    if safe_equal_hex(confirm, &host_confirm(key)) {
        Some(*key)
    } else {
        None
    }
}

// ---------------------------------------------------------------- 控制端「记住密码」（docs/protocol.md，与 Electron 版 auth.rememberDecision 相同）

/// 认证成功后对这台设备保存的密码怎么处理
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remember {
    Save,
    Clear,
    Keep,
}

/// - `remember`：用户在验证框里勾没勾「记住密码」；没勾就清除以前保存的
/// - `via`：auth-result 里被 confirm 认证过的验证方式（viewer_finish 用 keys[via] 校验，改不了）
/// - `matched`：0.1.10 起被控端显式给出的同一个值；有且与 via 不一致就不保存（保守）。老被控端没有这个字段，照样按 via 保存
///
/// 只保存固定密码（临时验证码每次会变）
pub fn remember_decision(remember: bool, via: &str, matched: Option<&str>) -> Remember {
    if !remember {
        return Remember::Clear;
    }
    if matched.is_some_and(|m| m != via) {
        return Remember::Keep;
    }
    if via == VerifyType::Fixed.as_str() {
        Remember::Save
    } else {
        Remember::Keep
    }
}

// ---------------------------------------------------------------- DTLS 指纹绑定

/// 在 `s[i..]` 上尝试匹配 JS 正则 `^a=fingerprint:([A-Za-z0-9-]+)\s+([0-9A-Fa-f:]+)\s*$`（m 标志），
/// i 必须是行首。由于各段字符集互不相交，贪婪匹配不需要回溯，只需判断行尾条件。
fn match_fingerprint_at(s: &str) -> Option<(String, String)> {
    let rest = s.strip_prefix("a=fingerprint:")?;
    let algo_len = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(rest.len());
    if algo_len == 0 {
        return None;
    }
    let algo = &rest[..algo_len];
    let rest = &rest[algo_len..];
    let ws_len = rest.find(|c: char| !is_js_space(c)).unwrap_or(rest.len());
    if ws_len == 0 {
        return None;
    }
    let rest = &rest[ws_len..];
    let fp_len = rest.find(|c: char| !(c.is_ascii_hexdigit() || c == ':')).unwrap_or(rest.len());
    if fp_len == 0 {
        return None;
    }
    let fp = &rest[..fp_len];
    let rest = &rest[fp_len..];
    // `\s*$`：后面的空白段要么一直到串尾，要么其中含行终止符（$ 在终止符前成立）
    let mut ok = false;
    for c in rest.chars() {
        if is_js_line_terminator(c) {
            ok = true;
            break;
        }
        if !is_js_space(c) {
            break;
        }
    }
    if !ok && rest.chars().all(is_js_space) {
        ok = true;
    }
    if !ok {
        return None;
    }
    Some((algo.to_ascii_lowercase(), fp.to_ascii_uppercase()))
}

/// 从 SDP 中提取 DTLS 指纹：`algo小写 + ' ' + 指纹大写`，去重，按字节序排序，逗号连接；没有返回 ""
pub fn sdp_fingerprints(sdp: &str) -> String {
    let mut set = std::collections::BTreeSet::new();
    let mut line_start = true;
    for (i, c) in sdp.char_indices() {
        if line_start {
            if let Some((a, f)) = match_fingerprint_at(&sdp[i..]) {
                set.insert(format!("{a} {f}"));
            }
        }
        line_start = is_js_line_terminator(c);
    }
    // JS 的 sort() 按 UTF-16 码元排序；这里的内容全是 ASCII，与字节序一致
    set.into_iter().collect::<Vec<_>>().join(",")
}

/// 给 offer/answer 计算指纹 MAC；SDP 里没有指纹时返回 None
pub fn fingerprint_mac(key: &SessionKey, role: &str, sdp: &str) -> Option<String> {
    let fps = sdp_fingerprints(sdp);
    if fps.is_empty() {
        return None;
    }
    Some(hmac_hex(key, &format!("fp|{role}|{fps}")))
}

pub fn verify_fingerprint_mac(key: &SessionKey, role: &str, sdp: &str, mac: &str) -> bool {
    match fingerprint_mac(key, role, sdp) {
        Some(expected) => safe_equal_hex(mac, &expected),
        None => false,
    }
}

/// 生成 8 位临时验证码，字符集 `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`（32 个字符，取随机字节低 5 位即均匀）
pub fn gen_temp_code() -> String {
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    OsRandom.bytes(8).iter().map(|b| CHARS[(b & 31) as usize] as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_decision_like_electron() {
        assert_eq!(remember_decision(true, "fixed", Some("fixed")), Remember::Save);
        assert_eq!(remember_decision(true, "fixed", None), Remember::Save, "老被控端没有 matched：via 已被 confirm 认证，照样保存");
        assert_eq!(remember_decision(true, "temp", Some("temp")), Remember::Keep, "临时验证码不保存");
        assert_eq!(remember_decision(true, "temp", None), Remember::Keep);
        assert_eq!(remember_decision(true, "fixed", Some("temp")), Remember::Keep, "matched 与 via 不一致不保存");
        assert_eq!(remember_decision(false, "fixed", Some("fixed")), Remember::Clear, "没勾记住密码：清除以前保存的");
        assert_eq!(remember_decision(false, "temp", None), Remember::Clear);
    }

    #[test]
    fn roundtrip_random_handshakes() {
        for i in 0..20 {
            let code = gen_temp_code();
            let ctx = Ctx { nonce: new_nonce(), host_id: "835948575".into(), viewer_id: "123456789".into() };
            let hs = host_start(&[(VerifyType::Temp, code.clone()), (VerifyType::Fixed, format!("pw{i}xyz!"))]);
            let ys = hs.ys.clone();
            let get = |t: VerifyType| ys.iter().find(|(k, _)| *k == t).map(|(_, v)| v.as_str());
            let vr = viewer_respond(get, &code.to_lowercase(), &ctx).unwrap();
            let xs = vr.xs.clone();
            let tags = vr.tags.clone();
            let hv = host_verify(
                &hs.secrets,
                |t| xs.iter().find(|(k, _)| *k == t).map(|(_, v)| v.as_str()),
                |t| tags.iter().find(|(k, _)| *k == t).map(|(_, v)| v.as_str()),
                &ctx,
            )
            .expect("应通过");
            assert_eq!(hv.t, VerifyType::Temp);
            let k = viewer_finish(&vr.keys, "temp", &host_confirm(&hv.key).to_uppercase()).unwrap();
            assert_eq!(k, hv.key);
            // 错误的码
            let vr2 = viewer_respond(get, "WRONGCOD", &ctx).unwrap();
            let hv2 = host_verify(
                &hs.secrets,
                |t| vr2.xs.iter().find(|(k, _)| *k == t).map(|(_, v)| v.as_str()),
                |t| vr2.tags.iter().find(|(k, _)| *k == t).map(|(_, v)| v.as_str()),
                &ctx,
            );
            assert!(hv2.is_none());
        }
    }

    #[test]
    fn temp_code_charset() {
        for _ in 0..200 {
            let c = gen_temp_code();
            assert_eq!(c.len(), 8);
            assert!(c.bytes().all(|b| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(&b)));
        }
    }

    #[test]
    fn safe_equal_hex_rules() {
        assert!(safe_equal_hex("abCD", "ABcd"));
        assert!(!safe_equal_hex("abc", "abcd"));
        assert!(!safe_equal_hex("zz", "zz"));
        assert!(!safe_equal_hex("", ""));
    }
}
