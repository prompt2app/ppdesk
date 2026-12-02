//! webrtc-rs 连接的搭建（SPEC-RS §4.5）：只注册 H.264（PT 102，42e01f，packetization-mode=1），
//! NACK 响应（发送缓冲 [`NACK_BUFFER`] 包）、RTCP 报告、TWCC 拦截器 + 把 PLI/FIR 交给应用的拦截器；ICE 服务器只用 stun: 和 UDP 的 turn:
//! （webrtc-rs 不支持 TURN over TCP/TLS）；本机所有网卡的 UDP 候选，mDNS 只查询（能解析浏览器的 .local 候选）。

use rtc::interceptor::{Attribute, Interceptor, NackResponderBuilder, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::peer_connection::configuration::setting_engine::SctpMaxMessageSize;
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::sansio::Protocol;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use webrtc::peer_connection::{
    configure_rtcp_reports, configure_simulcast_extension_headers, configure_twcc_receiver_only, MediaEngine, PeerConnection,
    PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder, RTCPeerConnectionIceEvent, RTCPeerConnectionState,
    SettingEngineBuilder,
};

pub const H264_PT: u8 = 102;
pub const H264_FMTP: &str = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
pub use ppdesk_rtc::{ice_servers, sdp_summary, MAX_ICE_SERVERS, MAX_MESSAGE_SIZE};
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

/// 连接事件（PC 回调 → 会话 actor）
pub enum PcEvent {
    State(RTCPeerConnectionState),
    Candidate(Value),
}

struct Handler(mpsc::UnboundedSender<PcEvent>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, ev: RTCPeerConnectionIceEvent) {
        if let Some(c) = ppdesk_rtc::candidate_json(&ev) {
            let _ = self.0.send(PcEvent::Candidate(c));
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

/// 测试用的「网络丢包」：在最靠近网络的位置（NACK 响应缓冲之后）随机丢弃发出的 RTP，
/// 原包已进 NACK 缓冲，控制端的 NACK 能把它要回来（重传包同样可能再被丢），与真实网络丢包一致。
/// 与 [`crate::HostConfig::fake_loss`]（打包后直接丢、不可重传，测自适应码率）不同。
pub struct NetLossInterceptor {
    permille: u64,
    rng: u64,
    read_q: VecDeque<TaggedPacket>,
    write_q: VecDeque<TaggedPacket>,
}

impl NetLossInterceptor {
    pub fn new(loss: f64) -> NetLossInterceptor {
        NetLossInterceptor {
            permille: (loss.clamp(0.0, 0.5) * 1000.0).round() as u64,
            rng: (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            read_q: VecDeque::new(),
            write_q: VecDeque::new(),
        }
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for NetLossInterceptor {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.read_q.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_q.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        if matches!(msg.message.packet, Packet::Rtp(_)) && self.permille > 0 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            if self.rng % 1000 < self.permille {
                return Ok(());
            }
        }
        self.write_q.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_q.pop_front()
    }
}

impl Interceptor for NetLossInterceptor {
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

pub async fn build(ice: &Value, net_loss: f64, events: mpsc::UnboundedSender<PcEvent>) -> Result<Arc<dyn PeerConnection>, String> {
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
    // 比所有内置拦截器都靠近网络（发送方向最后经过）
    let reg = if net_loss > 0.0 { reg.with(Slot::from(500), NetLossInterceptor::new(net_loss)) } else { reg };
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

/// answer 里 webrtc-rs 实际会用的 DTLS 指纹必须全部在 fmac 覆盖的集合里（见 [`ppdesk_rtc::check_fingerprints`]）
pub fn check_answer_fingerprints(desc: &rtc::peer_connection::sdp::RTCSessionDescription) -> Result<(), String> {
    ppdesk_rtc::check_fingerprints(desc)
}
