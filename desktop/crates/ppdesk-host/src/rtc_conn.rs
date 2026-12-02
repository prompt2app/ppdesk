//! webrtc-rs 连接的搭建（SPEC-RS §4.5）：只注册 H.264（PT 102，42e01f，packetization-mode=1），
//! NACK 响应（发送缓冲 [`NACK_BUFFER`] 包）、RTCP 报告、TWCC 拦截器 + 把 PLI/FIR 交给应用的拦截器；ICE 服务器只用 stun: 和 UDP 的 turn:
//! （webrtc-rs 不支持 TURN over TCP/TLS）；本机所有网卡的 UDP 候选，mDNS 只查询（能解析浏览器的 .local 候选）。

use rtc::interceptor::{Attribute, Interceptor, NackResponderBuilder, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::peer_connection::configuration::setting_engine::SctpMaxMessageSize;
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::sansio::Protocol;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use webrtc::peer_connection::{
    configure_rtcp_reports, configure_simulcast_extension_headers, configure_twcc_receiver_only, MediaEngine, PeerConnection,
    PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceServer, RTCPeerConnectionIceEvent,
    RTCPeerConnectionState, SettingEngineBuilder,
};

pub const H264_PT: u8 = 102;
pub const H264_FMTP: &str = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
pub const MAX_ICE_SERVERS: usize = 16;
pub const MAX_MESSAGE_SIZE: u32 = 256 * 1024;
/// NACK 响应的发送缓冲（包数，须为 2 的幂）：默认 1024 包在 12Mbps 时不到 1 秒，大 IDR 之后的 NACK 可能已找不到包；
/// 4096 包约 3 秒（SPEC-RS §18.6）
pub const NACK_BUFFER: u16 = 4096;

pub fn h264_codec() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: "video/H264".to_owned(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: H264_FMTP.to_owned(),
        rtcp_feedback: vec![],
    }
}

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

/// 连接事件（PC 回调 → 会话 actor）
pub enum PcEvent {
    State(RTCPeerConnectionState),
    Candidate(Value),
}

struct Handler(mpsc::UnboundedSender<PcEvent>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, ev: RTCPeerConnectionIceEvent) {
        if let Ok(c) = ev.candidate.to_json() {
            // 与浏览器 RTCIceCandidate.toJSON() 相同的驼峰字段
            let _ = self.0.send(PcEvent::Candidate(json!({
                "candidate": c.candidate,
                "sdpMid": c.sdp_mid,
                "sdpMLineIndex": c.sdp_mline_index,
                "usernameFragment": c.username_fragment,
            })));
        }
    }

    async fn on_connection_state_change(&self, s: RTCPeerConnectionState) {
        let _ = self.0.send(PcEvent::State(s));
    }
}

/// 把入站 RTCP 里的关键帧请求（PLI、FIR）交给应用（其余 RTCP 由前面的拦截器消化）。
/// 思路参照 webrtc-rs 的 rtcp-processing 示例（MIT/Apache-2.0）。
#[derive(Default)]
pub struct KeyframeRequestInterceptor {
    read_q: VecDeque<TaggedPacket>,
    write_q: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for KeyframeRequestInterceptor {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(pkts) = &msg.message.packet {
            let reqs: Vec<Box<dyn rtc::rtcp::Packet>> =
                pkts.iter().filter(|p| p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>()).cloned().collect();
            if reqs.is_empty() {
                return Ok(());
            }
            msg.message.packet = Packet::Rtcp(reqs);
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read_q.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_q.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.write_q.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_q.pop_front()
    }
}

impl Interceptor for KeyframeRequestInterceptor {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

/// 与 webrtc-rs 的 register_default_interceptors 相同，只是 NACK 响应缓冲加大到 [`NACK_BUFFER`]；
/// 被控端只发不收视频，不需要 NACK 生成器
fn interceptors(me: &mut MediaEngine) -> Result<Registry, String> {
    for parameter in ["", "pli"] {
        me.register_feedback(
            rtc::rtp_transceiver::rtp_sender::RTCPFeedback { typ: "nack".into(), parameter: parameter.into() },
            RtpCodecKind::Video,
        );
    }
    let reg = Registry::new().with(Slot::NackResponder, NackResponderBuilder::new().with_size(NACK_BUFFER).build());
    configure_simulcast_extension_headers(me).map_err(|e| format!("注册头扩展失败：{e}"))?;
    let reg = configure_twcc_receiver_only(reg, me).map_err(|e| format!("注册 TWCC 失败：{e}"))?;
    Ok(configure_rtcp_reports(reg))
}

/// 判断 RTCP 包列表里有没有关键帧请求
pub fn has_keyframe_request(pkts: &[Box<dyn rtc::rtcp::Packet>]) -> bool {
    pkts.iter().any(|p| p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>())
}

pub async fn build(ice: &Value, events: mpsc::UnboundedSender<PcEvent>) -> Result<Arc<dyn PeerConnection>, String> {
    let mut me = MediaEngine::default();
    me.register_codec(RTCRtpCodecParameters { rtp_codec: h264_codec(), payload_type: H264_PT }, RtpCodecKind::Video)
        .map_err(|e| format!("注册 H.264 失败：{e}"))?;
    // 浏览器只有在 SDP 里看到 ccm fir / nack pli 时才会发关键帧请求
    me.register_feedback(
        rtc::rtp_transceiver::rtp_sender::RTCPFeedback { typ: "ccm".into(), parameter: "fir".into() },
        RtpCodecKind::Video,
    );
    let reg = interceptors(&mut me)?;
    let reg = reg.with(Slot::from(14_000), KeyframeRequestInterceptor::default());
    let servers = ice_servers(ice);
    let cfg = RTCConfigurationBuilder::new().with_ice_servers(servers).build();
    // SCTP 单条消息上限与 Chrome 相同（256KB），剪贴板消息最大 200KB；webrtc-rs 默认只有 64KB
    let se = SettingEngineBuilder::new().with_sctp_max_message_size(SctpMaxMessageSize::Bounded(MAX_MESSAGE_SIZE)).build();
    let pc = PeerConnectionBuilder::new()
        .with_configuration(cfg)
        .with_setting_engine(se)
        .with_media_engine(me)
        .with_interceptor_registry(reg)
        .with_handler(Arc::new(Handler(events)))
        .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
        .build()
        .await
        .map_err(|e| format!("创建 PeerConnection 失败：{e}"))?;
    Ok(Arc::new(pc))
}

/// answer 里 webrtc-rs 实际会拿来校验 DTLS 证书的指纹，必须全部在 fmac 覆盖的集合里。
///
/// SessionManager 按 auth.js 的 JS 正则语义（`\r`、U+2028/2029 也算行尾，`\s` 不含 U+0085）提取指纹算 fmac，
/// webrtc-rs 的 rtc-sdp 只按 `\n` 分行、对值做 Unicode trim、每个段只取第一个 `a=fingerprint`。
/// 两边理解不一致时，信令中间人可以把合法指纹藏在 `\r` 后面（只有 JS 语义看得到）、
/// 再塞一条末尾带 U+0085 的自己的指纹（只有 rtc-sdp 看得到）：fmac 照样通过，DTLS 却跟中间人握手。
/// 所以这里用 webrtc-rs 自己的解析结果再核对一遍：所有 fingerprint 属性都必须是 fmac 覆盖过的。
pub fn check_answer_fingerprints(desc: &rtc::peer_connection::sdp::RTCSessionDescription) -> Result<(), String> {
    let maced: std::collections::HashSet<String> =
        ppdesk_auth::sdp_fingerprints(&desc.sdp).split(',').filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()).collect();
    let parsed = desc.unmarshal().map_err(|e| format!("解析 answer 失败：{e}"))?;
    let attrs = parsed.attributes.iter().chain(parsed.media_descriptions.iter().flat_map(|m| m.attributes.iter()));
    let mut n = 0;
    for a in attrs.filter(|a| a.key.trim().eq_ignore_ascii_case("fingerprint")) {
        n += 1;
        let v = a.value.as_deref().unwrap_or("").to_ascii_lowercase();
        if !maced.contains(&v) {
            return Err("answer 里有未经 fmac 认证的 DTLS 指纹".into());
        }
    }
    if n == 0 {
        return Err("answer 里没有 DTLS 指纹".into());
    }
    Ok(())
}

/// 只记录 SDP 的 m 行和候选类型（不记指纹、ufrag 等）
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
    }

    fn answer_sdp(fp_lines: &str) -> String {
        format!(
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\n\
             m=video 9 UDP/TLS/RTP/SAVPF 102\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=setup:active\r\n{fp_lines}a=recvonly\r\n"
        )
    }

    fn answer(sdp: String) -> rtc::peer_connection::sdp::RTCSessionDescription {
        rtc::peer_connection::sdp::RTCSessionDescription::answer(sdp).unwrap()
    }

    #[test]
    fn answer_fingerprints_must_be_maced() {
        let legit = (0..32).map(|i| format!("{:02X}", i)).collect::<Vec<_>>().join(":");
        let evil = (0..32).map(|i| format!("{:02X}", 255 - i)).collect::<Vec<_>>().join(":");
        // 正常的 answer（浏览器的格式）
        let ok = answer_sdp(&format!("a=fingerprint:sha-256 {legit}\r\n"));
        assert_eq!(ppdesk_auth::sdp_fingerprints(&ok), format!("sha-256 {legit}"));
        assert_eq!(check_answer_fingerprints(&answer(ok)), Ok(()));

        // 中间人构造：合法指纹藏在 \r 后（JS 语义可见、rtc-sdp 看成 x-pad 的值），
        // 自己的指纹末尾带 U+0085（JS 正则不认、rtc-sdp trim 掉）
        let forged = answer_sdp(&format!("a=fingerprint:sha-256 {evil}\u{85}\r\na=x-pad:1\ra=fingerprint:sha-256 {legit}\r\n"));
        // fmac 覆盖的集合只有合法指纹 → SessionManager 的 fmac 校验会通过
        assert_eq!(ppdesk_auth::sdp_fingerprints(&forged), format!("sha-256 {legit}"));
        // 而 webrtc-rs 实际用的是中间人的指纹
        let d = answer(forged);
        let p = d.unmarshal().unwrap();
        assert_eq!(p.media_descriptions[0].attribute("fingerprint"), Some(Some(format!("sha-256 {evil}").as_str())));
        assert!(check_answer_fingerprints(&d).is_err(), "未经 fmac 认证的指纹必须拒绝");

        // 同一段里两条指纹（rtc-sdp 只取第一条）：第一条不在 fmac 集合里
        let two = answer_sdp(&format!("a=fingerprint:sha-256 {evil}\u{85}\r\na=fingerprint:sha-256 {legit}\r\n"));
        assert!(check_answer_fingerprints(&answer(two)).is_err());
        // 没有指纹
        assert!(check_answer_fingerprints(&answer(answer_sdp(""))).is_err());
        // 大小写不同但同一个指纹：允许（webrtc-rs 比较时转小写）
        let lower = answer_sdp(&format!("a=fingerprint:sha-256 {}\r\n", legit.to_lowercase()));
        assert_eq!(check_answer_fingerprints(&answer(lower)), Ok(()));
    }

    #[test]
    fn summary_only_m_lines() {
        let s = "v=0\r\na=fingerprint:sha-256 AA\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=ice-ufrag:x\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert_eq!(sdp_summary(s), "m=video 9 UDP/TLS/RTP/SAVPF 102 | m=application 9 UDP/DTLS/SCTP webrtc-datachannel");
    }
}
