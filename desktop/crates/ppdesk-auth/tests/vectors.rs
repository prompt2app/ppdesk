//! 用 Electron 版 auth.js 真实函数生成的向量（desktop/testdata/auth-vectors.json）逐项校验。
use num_bigint::BigUint;
use ppdesk_auth::*;
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};

fn vectors() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/auth-vectors.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("读取向量")).expect("解析向量")
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_else(|| panic!("字段 {k} 不是字符串"))
}

fn big(h: &str) -> BigUint {
    BigUint::parse_bytes(h.as_bytes(), 16).unwrap()
}

/// 与 gen-auth-vectors.js 的 detBytes 相同：sha512(seed|counter) 依次拼接后截断
struct DetRandom {
    seed: String,
    counter: u64,
    log: Vec<String>,
}

impl DetRandom {
    fn new(seed: String) -> Self {
        DetRandom { seed, counter: 0, log: vec![] }
    }
}

impl RandomSource for DetRandom {
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while out.len() < n {
            let mut h = Sha512::new();
            h.update(format!("{}|{}", self.seed, self.counter).as_bytes());
            self.counter += 1;
            out.extend_from_slice(&h.finalize());
        }
        out.truncate(n);
        self.log.push(hex::encode(&out));
        out
    }
}

#[test]
fn group_parameters() {
    let v = vectors();
    let g = group();
    assert_eq!(g.p.to_str_radix(16), s(&v["group"], "p"));
    assert_eq!(g.q.to_str_radix(16), s(&v["group"], "q"));
    assert_eq!(to_hex(&g.m), s(&v["group"], "M"));
    assert_eq!(to_hex(&g.n), s(&v["group"], "N"));
    assert_eq!(to_hex(&hash_to_group("PPDesk SPAKE2 M v1")), s(&v["group"], "M"));
}

#[test]
fn normalize_and_w() {
    let v = vectors();
    let list = v["normalize"].as_array().unwrap();
    assert!(!list.is_empty());
    for c in list {
        let t = VerifyType::parse(s(c, "type")).unwrap();
        let input = s(c, "input");
        assert_eq!(normalize_code(t, input), s(c, "output"), "normalize {input:?}");
        assert_eq!(scalar_hex(&password_scalar(t, input)), s(c, "w"), "w {input:?}");
    }
}

#[test]
fn sdp_fingerprint_cases() {
    let v = vectors();
    for c in v["sdpFingerprints"].as_array().unwrap() {
        assert_eq!(sdp_fingerprints(s(c, "sdp")), s(c, "fingerprints"), "{}", s(c, "name"));
    }
    let sdps: Vec<(String, String)> =
        v["sdpFingerprints"].as_array().unwrap().iter().map(|c| (s(c, "name").to_string(), s(c, "sdp").to_string())).collect();
    for c in v["fmacFixedKey"].as_array().unwrap() {
        let key: SessionKey = hex::decode(s(c, "keyHex")).unwrap().try_into().unwrap();
        let sdp = &sdps.iter().find(|(n, _)| n == s(c, "name")).unwrap().1;
        assert_eq!(fingerprint_mac(&key, "offer", sdp).as_deref(), c["offer"].as_str(), "{}", s(c, "name"));
        assert_eq!(fingerprint_mac(&key, "answer", sdp).as_deref(), c["answer"].as_str(), "{}", s(c, "name"));
    }
}

#[test]
fn parse_element_cases() {
    let v = vectors();
    for c in v["parseElement"].as_array().unwrap() {
        assert_eq!(parse_element(s(c, "hex")).is_some(), c["valid"].as_bool().unwrap(), "{}", s(c, "name"));
    }
}

#[test]
fn spake2_full_vectors() {
    let v = vectors();
    let list = v["vectors"].as_array().unwrap();
    assert_eq!(list.len(), 6);
    for vec in list {
        let name = s(vec, "name");
        let ctx = Ctx { nonce: s(vec, "nonce").into(), host_id: s(vec, "hostId").into(), viewer_id: s(vec, "viewerId").into() };
        let types = &vec["types"];
        let candidates: Vec<(VerifyType, String)> = vec["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                let t = t.as_str().unwrap();
                (VerifyType::parse(t).unwrap(), s(&types[t], "hostCode").to_string())
            })
            .collect();

        // ---- 被控端 hostStart（确定性随机）
        let mut hr = DetRandom::new(format!("ppdesk-vector|{name}|host"));
        let hs = host_start_with(&candidates, &mut hr);
        for (i, (t, _)) in candidates.iter().enumerate() {
            let tv = &types[t.as_str()];
            assert_eq!(hr.log[i], s(tv, "yRandomBytes"), "{name} y 随机字节");
            let sec = hs.secrets.iter().find(|x| x.t == *t).unwrap();
            assert_eq!(normalize_code(*t, s(tv, "hostCode")), s(tv, "normalizedHostCode"));
            assert_eq!(scalar_hex(&sec.w), s(tv, "wHost"), "{name} wHost");
            assert_eq!(scalar_hex(&sec.y), s(tv, "y"), "{name} y");
            assert_eq!(hs.ys.iter().find(|(k, _)| k == t).unwrap().1, s(tv, "Y"), "{name} Y");
            assert_eq!(s(tv, "Y"), s(&vec["challenge"]["ys"], t.as_str()));
        }

        // ---- 控制端 viewerRespond（确定性随机）
        let mut vr_rng = DetRandom::new(format!("ppdesk-vector|{name}|viewer"));
        let ys = vec["challenge"]["ys"].clone();
        let code = s(vec, "viewerCode");
        let vr = viewer_respond_with(|t| ys[t.as_str()].as_str(), code, &ctx, &mut vr_rng).expect("viewerRespond");
        let mut vi = 0;
        for t in VerifyType::ALL {
            let tv = &types[t.as_str()];
            if tv.is_null() {
                continue;
            }
            assert_eq!(vr_rng.log[vi], s(tv, "xRandomBytes"), "{name} x 随机字节");
            vi += 1;
            assert_eq!(normalize_code(t, code), s(tv, "viewerNormalizedCode"));
            assert_eq!(scalar_hex(&password_scalar(t, code)), s(tv, "wViewer"), "{name} wViewer");
            let x = BigUint::from_bytes_be(&hex::decode(s(tv, "xRandomBytes")).unwrap()) % &group().q;
            assert_eq!(scalar_hex(&x), s(tv, "x"));
            let xs = &vr.xs.iter().find(|(k, _)| *k == t).unwrap().1;
            assert_eq!(xs, s(tv, "X"), "{name} X");
            assert_eq!(xs, s(&vec["auth"]["xs"], t.as_str()));
            // K 的原始拼接串（控制端视角）
            let w = password_scalar(t, code);
            let zv = big(s(tv, "Zviewer"));
            let kin = key_input(&ctx, t, &big(s(tv, "X")), &big(s(tv, "Y")), &zv, &w);
            assert_eq!(kin, s(tv, "keyInputViewer"), "{name} K 输入");
            let k: [u8; 32] = Sha256::digest(kin.as_bytes()).into();
            assert_eq!(hex::encode(k), s(tv, "keyViewer"));
            let key = &vr.keys.iter().find(|(kk, _)| *kk == t).unwrap().1;
            assert_eq!(hex::encode(key), s(tv, "keyViewer"), "{name} keyViewer");
            let tag = &vr.tags.iter().find(|(kk, _)| *kk == t).unwrap().1;
            assert_eq!(tag, s(tv, "tagViewer"), "{name} tag");
            assert_eq!(tag, s(&vec["auth"]["tags"], t.as_str()));
            // Z（被控端视角）
            let sec = hs.secrets.iter().find(|x| x.t == t).unwrap();
            let g = group();
            let zh = ((&big(s(tv, "X")) * g.m.modpow(&(&g.q - &sec.w), &g.p)) % &g.p).modpow(&sec.y, &g.p);
            assert_eq!(to_hex(&zh), s(tv, "Zhost"), "{name} Zhost");
            let kh = Sha256::digest(key_input(&ctx, t, &big(s(tv, "X")), &sec.big_y, &zh, &sec.w).as_bytes());
            assert_eq!(hex::encode(kh), s(tv, "keyHost"), "{name} keyHost");
            assert_eq!(hmac_hex(&kh, "viewer-confirm"), s(tv, "expectedTagHost"));
        }

        // ---- 被控端 hostVerify（用向量里的 auth 消息）
        let auth = vec["auth"].clone();
        let hv = host_verify(&hs.secrets, |t| auth["xs"][t.as_str()].as_str(), |t| auth["tags"][t.as_str()].as_str(), &ctx);
        assert_eq!(hv.is_some(), vec["hostVerifyOk"].as_bool().unwrap(), "{name} hostVerifyOk");
        if let Some(hv) = hv {
            assert_eq!(hv.t.as_str(), s(vec, "via"));
            assert_eq!(hex::encode(hv.key), s(vec, "sessionKey"));
            assert_eq!(host_confirm(&hv.key), s(vec, "hostConfirm"));
            assert_eq!(s(&vec["authResult"], "confirm"), s(vec, "hostConfirm"));
            let fin = viewer_finish(&vr.keys, s(vec, "via"), s(vec, "hostConfirm"));
            assert_eq!(fin.is_some(), vec["viewerFinishOk"].as_bool().unwrap());
            assert_eq!(fin.unwrap(), hv.key);
            // 大写确认值也能过；错的不行
            assert!(viewer_finish(&vr.keys, s(vec, "via"), &s(vec, "hostConfirm").to_uppercase()).is_some());
            assert!(viewer_finish(&vr.keys, s(vec, "via"), &"0".repeat(64)).is_none());
            assert!(viewer_finish(&vr.keys, "bogus", s(vec, "hostConfirm")).is_none());
            // fmac（offer/answer 用 sdpFingerprints 里同名的 SDP）
            let sdps = v["sdpFingerprints"].as_array().unwrap();
            let offer = s(sdps.iter().find(|c| s(c, "name") == "offer-dup-case").unwrap(), "sdp");
            let answer = s(sdps.iter().find(|c| s(c, "name") == "answer-two-algos-lf").unwrap(), "sdp");
            assert_eq!(format!("fp|offer|{}", sdp_fingerprints(offer)), s(vec, "fmacOfferInput"));
            assert_eq!(format!("fp|answer|{}", sdp_fingerprints(answer)), s(vec, "fmacAnswerInput"));
            assert_eq!(fingerprint_mac(&hv.key, "offer", offer).unwrap(), s(vec, "fmacOffer"), "{name} fmacOffer");
            assert_eq!(fingerprint_mac(&hv.key, "answer", answer).unwrap(), s(vec, "fmacAnswer"), "{name} fmacAnswer");
            assert!(verify_fingerprint_mac(&hv.key, "offer", offer, &s(vec, "fmacOffer").to_uppercase()));
            assert!(!verify_fingerprint_mac(&hv.key, "answer", offer, s(vec, "fmacOffer")));
            assert!(!verify_fingerprint_mac(&hv.key, "offer", "v=0\r\n", s(vec, "fmacOffer")));
        } else {
            assert_eq!(vec["authResult"]["reason"], "bad-code");
        }
    }
}
