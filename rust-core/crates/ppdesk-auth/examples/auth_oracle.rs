//! 交叉验证用的小工具（不进安装包）：从 stdin 逐行读 JSON 请求，调用 ppdesk-auth，向 stdout 逐行写 JSON 结果。
//! 由 `desktop/tests/auth-crosscheck.mjs` 驱动，和 Electron 版 `src/main/auth.js` 用真随机数互跑握手、
//! 对 normalizeCode / sdpFingerprints / fmac 做随机输入比对。
//!
//! 请求：`{"op": "...", ...}`，结果：`{"ok": true, ...}` 或 `{"ok": false, "error": "..."}`。
use ppdesk_auth::*;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};

fn ctx_of(v: &Value) -> Ctx {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    Ctx { nonce: s("nonce"), host_id: s("hostId"), viewer_id: s("viewerId") }
}

fn ty(s: &str) -> Result<VerifyType, String> {
    VerifyType::parse(s).ok_or_else(|| format!("bad type {s}"))
}

fn key_of(v: &Value) -> Result<SessionKey, String> {
    let b = hex::decode(v.as_str().ok_or("key")?).map_err(|e| e.to_string())?;
    b.try_into().map_err(|_| "key len".to_string())
}

fn handle(req: &Value, hosts: &mut HashMap<u64, Vec<HostSecret>>, next: &mut u64) -> Result<Value, String> {
    match req["op"].as_str().unwrap_or("") {
        "hostStart" => {
            let mut cands = vec![];
            for c in req["candidates"].as_array().ok_or("candidates")? {
                cands.push((ty(c["type"].as_str().unwrap_or(""))?, c["code"].as_str().unwrap_or("").to_string()));
            }
            let hs = host_start(&cands);
            *next += 1;
            hosts.insert(*next, hs.secrets);
            let ys: Map<String, Value> = hs.ys.into_iter().map(|(t, y)| (t.as_str().to_string(), json!(y))).collect();
            Ok(json!({"sid": *next, "ys": ys}))
        }
        "hostVerify" => {
            let sid = req["sid"].as_u64().ok_or("sid")?;
            let secrets = hosts.remove(&sid).ok_or("no such sid")?;
            let msg = &req["msg"];
            let r = host_verify(
                &secrets,
                |t| msg["xs"].get(t.as_str()).and_then(|v| v.as_str()),
                |t| msg["tags"].get(t.as_str()).and_then(|v| v.as_str()),
                &ctx_of(&req["ctx"]),
            );
            Ok(match r {
                Some(h) => json!({"verified": true, "type": h.t.as_str(), "key": hex::encode(h.key), "confirm": host_confirm(&h.key)}),
                None => json!({"verified": false}),
            })
        }
        "viewerRespond" => {
            let ys = &req["ys"];
            let r =
                viewer_respond(|t| ys.get(t.as_str()).and_then(|v| v.as_str()), req["code"].as_str().unwrap_or(""), &ctx_of(&req["ctx"]));
            Ok(match r {
                None => json!({"resp": null}),
                Some(r) => {
                    let m = |l: Vec<(VerifyType, String)>| {
                        l.into_iter().map(|(t, v)| (t.as_str().to_string(), json!(v))).collect::<Map<_, _>>()
                    };
                    let keys: Map<String, Value> = r.keys.iter().map(|(t, k)| (t.as_str().to_string(), json!(hex::encode(k)))).collect();
                    json!({"resp": {"msg": {"xs": m(r.xs), "tags": m(r.tags)}, "keys": keys}})
                }
            })
        }
        "viewerFinish" => {
            let mut keys = vec![];
            for (t, k) in req["keys"].as_object().ok_or("keys")? {
                keys.push((ty(t)?, key_of(k)?));
            }
            let r = viewer_finish(&keys, req["via"].as_str().unwrap_or(""), req["confirm"].as_str().unwrap_or(""));
            Ok(json!({"key": r.map(hex::encode)}))
        }
        "normalize" => {
            let t = ty(req["type"].as_str().unwrap_or(""))?;
            let code = req["code"].as_str().unwrap_or("");
            Ok(json!({"out": normalize_code(t, code), "w": scalar_hex(&password_scalar(t, code))}))
        }
        "sdp" => {
            let sdp = req["sdp"].as_str().unwrap_or("");
            let key = key_of(&req["key"])?;
            Ok(json!({"fps": sdp_fingerprints(sdp), "fmac": fingerprint_mac(&key, req["role"].as_str().unwrap_or(""), sdp)}))
        }
        "parse" => Ok(json!({"valid": parse_element(req["hex"].as_str().unwrap_or("")).is_some()})),
        "safeEqual" => Ok(json!({"eq": safe_equal_hex(req["a"].as_str().unwrap_or(""), req["b"].as_str().unwrap_or(""))})),
        op => Err(format!("unknown op {op}")),
    }
}

fn main() {
    let mut hosts = HashMap::new();
    let mut next = 0u64;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let res = match serde_json::from_str::<Value>(&line) {
            Ok(req) => match handle(&req, &mut hosts, &mut next) {
                Ok(mut v) => {
                    v["ok"] = json!(true);
                    v
                }
                Err(e) => json!({"ok": false, "error": e}),
            },
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        };
        // U+2028/2029 在 JSON 字符串里可以原样出现，但 Node readline 会把它们当换行：转义后再输出
        let line = res.to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}
