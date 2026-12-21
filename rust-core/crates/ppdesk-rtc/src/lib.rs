//! 被控端（ppdesk-host）与原生控制端（ppdesk-viewer）共用的 webrtc-rs 辅助（SPEC-RS §18.4）：
//! - 服务器下发的 iceServers → webrtc-rs 能用的（webrtc-rs 不支持 TURN over TCP/TLS）；
//! - 对端描述（offer / answer）里 webrtc-rs 实际会用的 DTLS 指纹必须都在 fmac 覆盖的集合里（两个 SDP 解析器的差异，见 [`check_fingerprints`]）；
//! - ICE 候选与浏览器 `RTCIceCandidate.toJSON()` 相同字段的 JSON 互转；只记 m 行的 SDP 摘要（日志用）。

pub mod ifbind;
pub mod natprobe;
pub mod portpredict;
pub mod upnp;
use serde_json::{json, Value};
use webrtc::peer_connection::{RTCIceCandidateInit, RTCIceServer, RTCPeerConnectionIceEvent, RTCSessionDescription};

pub const MAX_ICE_SERVERS: usize = 16;
/// SCTP 单条消息上限与 Chrome 相同（256KB），剪贴板消息最大 200KB；webrtc-rs 默认只有 64KB
pub const MAX_MESSAGE_SIZE: u32 = 256 * 1024;

/// 服务器下发的 iceServers → webrtc-rs 能用的（去掉 turns: 和 transport=tcp）
pub fn ice_servers(v: &Value) -> Vec<RTCIceServer> {
    let mut out = vec![];
    for s in v.as_array().into_iter().flatten().take(MAX_ICE_SERVERS) {
        let urls: Vec<String> = match s.get("urls") {
            Some(Value::String(u)) => vec![u.clone()],
            Some(Value::Array(a)) => a.iter().filter_map(|u| u.as_str().map(String::from)).collect(),
            _ => vec![],
        };
        let urls: Vec<String> = urls
            .into_iter()
            .filter(|u| {
                let l = u.to_ascii_lowercase();
                (l.starts_with("stun:") || l.starts_with("turn:")) && !l.contains("transport=tcp")
            })
            .collect();
        if urls.is_empty() {
            continue;
        }
        out.push(RTCIceServer {
            urls,
            username: s.get("username").and_then(|x| x.as_str()).unwrap_or("").to_owned(),
            credential: s.get("credential").and_then(|x| x.as_str()).unwrap_or("").to_owned(),
        });
    }
    out
}

/// iceServers 里有没有只能经 TCP / TLS 连的中转（webrtc-rs 用不了；原生控制端 ICE 失败时据此改用兼容模式，SPEC-RS §18.13）
pub fn has_tcp_only_relay(v: &Value) -> bool {
    v.as_array().into_iter().flatten().take(MAX_ICE_SERVERS).any(|s| {
        let urls: Vec<&str> = match s.get("urls") {
            Some(Value::String(u)) => vec![u.as_str()],
            Some(Value::Array(a)) => a.iter().filter_map(|u| u.as_str()).collect(),
            _ => vec![],
        };
        urls.iter().any(|u| {
            let l = u.to_ascii_lowercase();
            l.starts_with("turns:") || (l.starts_with("turn:") && l.contains("transport=tcp"))
        })
    })
}

/// 本地候选 → 与浏览器 RTCIceCandidate.toJSON() 相同的驼峰字段
pub fn candidate_json(ev: &RTCPeerConnectionIceEvent) -> Option<Value> {
    let c = ev.candidate.to_json().ok()?;
    Some(json!({
        "candidate": c.candidate,
        "sdpMid": c.sdp_mid,
        "sdpMLineIndex": c.sdp_mline_index,
        "usernameFragment": c.username_fragment,
    }))
}

/// 对端发来的候选 JSON → webrtc-rs；没有 candidate 字段（或为空，表示收集结束）返回 None
pub fn candidate_init(c: &Value) -> Option<RTCIceCandidateInit> {
    let init = RTCIceCandidateInit {
        candidate: c.get("candidate").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        sdp_mid: c.get("sdpMid").and_then(|v| v.as_str()).map(String::from),
        sdp_mline_index: c.get("sdpMLineIndex").and_then(|v| v.as_u64()).map(|v| v as u16),
        username_fragment: c.get("usernameFragment").and_then(|v| v.as_str()).map(String::from),
        ..Default::default()
    };
    (!init.candidate.is_empty()).then_some(init)
}

/// 信令里的 sdp 字段：字符串或 RTCSessionDescriptionInit（{type, sdp}）
pub fn sdp_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(o)) => o.get("sdp").and_then(|s| s.as_str()).unwrap_or("").to_string(),
        _ => String::new(),
    }
}

/// 对端描述（被控端收到的 answer、原生控制端收到的 offer）里 webrtc-rs 实际会拿来校验 DTLS 证书的指纹，必须全部在 fmac 覆盖的集合里。
///
/// SessionManager 按 auth.js 的 JS 正则语义（`\r`、U+2028/2029 也算行尾，`\s` 不含 U+0085）提取指纹算 fmac，
/// webrtc-rs 的 rtc-sdp 只按 `\n` 分行、对值做 Unicode trim、每个段只取第一个 `a=fingerprint`。
/// 两边理解不一致时，信令中间人可以把合法指纹藏在 `\r` 后面（只有 JS 语义看得到）、
/// 再塞一条末尾带 U+0085 的自己的指纹（只有 rtc-sdp 看得到）：fmac 照样通过，DTLS 却跟中间人握手。
/// 所以这里用 webrtc-rs 自己的解析结果再核对一遍：所有 fingerprint 属性都必须是 fmac 覆盖过的。
pub fn check_fingerprints(desc: &RTCSessionDescription) -> Result<(), String> {
    let what = format!("{}", desc.sdp_type);
    let maced: std::collections::HashSet<String> =
        ppdesk_auth::sdp_fingerprints(&desc.sdp).split(',').filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()).collect();
    let parsed = desc.unmarshal().map_err(|e| format!("解析 {what} 失败：{e}"))?;
    let attrs = parsed.attributes.iter().chain(parsed.media_descriptions.iter().flat_map(|m| m.attributes.iter()));
    let mut n = 0;
    for a in attrs.filter(|a| a.key.trim().eq_ignore_ascii_case("fingerprint")) {
        n += 1;
        let v = a.value.as_deref().unwrap_or("").to_ascii_lowercase();
        if !maced.contains(&v) {
            return Err(format!("{what} 里有未经 fmac 认证的 DTLS 指纹"));
        }
    }
    if n == 0 {
        return Err(format!("{what} 里没有 DTLS 指纹"));
    }
    Ok(())
}

/// 只记录 SDP 的 m 行（不记指纹、ufrag 等）
pub fn sdp_summary(sdp: &str) -> String {
    let m: Vec<&str> = sdp.lines().filter(|l| l.starts_with("m=")).collect();
    m.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ice_server_filter() {
        let v = json!([
            {"urls": "stun:stun.example.com:3478"},
            {"urls": ["turn:t.example.com:3478?transport=udp", "turn:t.example.com:3478?transport=tcp", "turns:t.example.com:443"],
             "username": "u", "credential": "p"},
            {"urls": ["turns:only.example.com:443"]},
            {"urls": 5},
        ]);
        let s = ice_servers(&v);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].urls, vec!["stun:stun.example.com:3478"]);
        assert_eq!(s[1].urls, vec!["turn:t.example.com:3478?transport=udp"]);
        assert_eq!((s[1].username.as_str(), s[1].credential.as_str()), ("u", "p"));
        assert!(ice_servers(&json!(null)).is_empty());
        let many: Vec<Value> = (0..40).map(|i| json!({"urls": format!("stun:s{i}.example.com")})).collect();
        assert_eq!(ice_servers(&Value::Array(many)).len(), MAX_ICE_SERVERS);
        assert!(has_tcp_only_relay(&v));
        assert!(!has_tcp_only_relay(&json!([{"urls": "stun:s"}, {"urls": ["turn:t?transport=udp"]}])));
        assert!(has_tcp_only_relay(&json!([{"urls": "turn:t:3478?transport=tcp"}])));
    }

    fn desc_sdp(setup: &str, fp_lines: &str) -> String {
        format!(
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\n\
             m=video 9 UDP/TLS/RTP/SAVPF 102\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=setup:{setup}\r\n{fp_lines}a=recvonly\r\n"
        )
    }

    fn answer(sdp: String) -> RTCSessionDescription {
        RTCSessionDescription::answer(sdp).unwrap()
    }

    #[test]
    fn fingerprints_must_be_maced() {
        let legit = (0..32).map(|i| format!("{:02X}", i)).collect::<Vec<_>>().join(":");
        let evil = (0..32).map(|i| format!("{:02X}", 255 - i)).collect::<Vec<_>>().join(":");
        // 正常的 answer（浏览器的格式）
        let ok = desc_sdp("active", &format!("a=fingerprint:sha-256 {legit}\r\n"));
        assert_eq!(ppdesk_auth::sdp_fingerprints(&ok), format!("sha-256 {legit}"));
        assert_eq!(check_fingerprints(&answer(ok)), Ok(()));

        // 中间人构造：合法指纹藏在 \r 后（JS 语义可见、rtc-sdp 看成 x-pad 的值），
        // 自己的指纹末尾带 U+0085（JS 正则不认、rtc-sdp trim 掉）
        let forged = desc_sdp("active", &format!("a=fingerprint:sha-256 {evil}\u{85}\r\na=x-pad:1\ra=fingerprint:sha-256 {legit}\r\n"));
        // fmac 覆盖的集合只有合法指纹 → SessionManager 的 fmac 校验会通过
        assert_eq!(ppdesk_auth::sdp_fingerprints(&forged), format!("sha-256 {legit}"));
        // 而 webrtc-rs 实际用的是中间人的指纹
        let d = answer(forged.clone());
        let p = d.unmarshal().unwrap();
        assert_eq!(p.media_descriptions[0].attribute("fingerprint"), Some(Some(format!("sha-256 {evil}").as_str())));
        assert!(check_fingerprints(&d).is_err(), "未经 fmac 认证的指纹必须拒绝");
        // offer 同样（原生控制端收到的 offer，SPEC-RS §18.4 第 2 步）
        let fo = desc_sdp("actpass", &format!("a=fingerprint:sha-256 {evil}\u{85}\r\na=x-pad:1\ra=fingerprint:sha-256 {legit}\r\n"));
        let e = check_fingerprints(&RTCSessionDescription::offer(fo).unwrap()).unwrap_err();
        assert!(e.contains("offer"), "{e}");

        // 同一段里两条指纹（rtc-sdp 只取第一条）：第一条不在 fmac 集合里
        let two = desc_sdp("active", &format!("a=fingerprint:sha-256 {evil}\u{85}\r\na=fingerprint:sha-256 {legit}\r\n"));
        assert!(check_fingerprints(&answer(two)).is_err());
        // 没有指纹
        assert!(check_fingerprints(&answer(desc_sdp("active", ""))).is_err());
        // 大小写不同但同一个指纹：允许（webrtc-rs 比较时转小写）
        let lower = desc_sdp("active", &format!("a=fingerprint:sha-256 {}\r\n", legit.to_lowercase()));
        assert_eq!(check_fingerprints(&answer(lower)), Ok(()));
    }

    #[test]
    fn candidate_roundtrip_fields() {
        let c = json!({"candidate": "candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host", "sdpMid": "0", "sdpMLineIndex": 0});
        let i = candidate_init(&c).unwrap();
        assert_eq!(i.sdp_mid.as_deref(), Some("0"));
        assert_eq!(i.sdp_mline_index, Some(0));
        assert!(candidate_init(&json!({"candidate": ""})).is_none());
        assert_eq!(sdp_text(Some(&json!({"type": "offer", "sdp": "v=0"}))), "v=0");
        assert_eq!(sdp_text(Some(&json!("v=1"))), "v=1");
        assert_eq!(sdp_text(None), "");
    }

    #[test]
    fn summary_only_m_lines() {
        let s = "v=0\r\na=fingerprint:sha-256 AA\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=ice-ufrag:x\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert_eq!(sdp_summary(s), "m=video 9 UDP/TLS/RTP/SAVPF 102 | m=application 9 UDP/DTLS/SCTP webrtc-datachannel");
    }
}
