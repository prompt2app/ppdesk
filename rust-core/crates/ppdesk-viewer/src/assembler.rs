//! 组帧器（SPEC-RS §18.5、§18.6）：包缓冲、组帧、可解码判定、NACK / PLI 决策。纯逻辑，时间由调用方传入（单测用假时钟）。
//!
//! 规则（参考 Parsec 公开资料：不为平滑设延迟缓冲）：
//! - 一帧 = 同一 RTP 时间戳、从帧头到 marker 的连续序号；**完整且前一帧已交给解码器就立即输出**，不看时间戳排期；
//! - 关键帧总是可解码，并清掉它之前所有等待中的帧；非关键帧只在前一帧已输出（参考链连续）时输出；
//! - 发现序号缺口**立即 NACK**，距上次 NACK ≥ 1.25×RTT + 10ms 仍缺就重发，最多 5 次；单个缺口超过 256 包直接放弃；
//! - **只有确实缺包才算卡住**：最早的缺包自发现起过了 `clamp(2.5×RTT + 30ms, 80ms, 700ms)`，或缺的包 5 次 NACK 都没补回
//!   → 放弃这条参考链，请求关键帧（PLI），画面冻结在最后一帧直到关键帧；PLI 发出后 `max(2×RTT + 200ms, 500ms)` 内没等到关键帧就再发。
//!   大帧按发送限速陆续到达、没有缺口时不计时（不然慢网下每个大帧、大 IDR 都会被当成卡住，形成 PLI → IDR → PLI 循环）；
//!   没有已知缺口却组不成帧（尾包丢了、之后没有新包）时，按「最后一个包之后多久没有进展」计，同样的期限；
//! - 会话开始 300ms 内没有可解码的关键帧也发 PLI；解码器报错（[`Assembler::on_decode_error`]）同样。
//! - 没有 RTX：Chromium 没协商 RTX 时用原 SSRC 直接重传，重传包和原包一样按序号放进缓冲。

use crate::depack::{self, Codec};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// 缓冲里最多保留的序号跨度
pub const WINDOW: u64 = 2048;
/// 单个缺口超过这么多包就不 NACK 了（重传比关键帧还慢）
pub const MAX_GAP: u64 = 256;
/// 同一个包最多 NACK 几次。随机丢包 10%+ 的线路上重传包本身也会丢，3 次不够（真机 12% 丢包每 10 秒放弃 2–4 次，
/// 每次都是 PLI + 大关键帧 + 冻结）；但 10 次又太多：北京↔长沙直连实测补回次数分布 [20021, 6896, 126, 4, 1]，
/// 第 3 次以后几乎补不回，补不回的包 10 次也补不回，白等约 700ms 才放弃，拖窗口时每 10 秒冻结 2~3 秒。取 5 次
pub const MAX_NACK_TRIES: u32 = 5;
/// 待解码积压上限（字节）
pub const MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;
const START_PLI_AFTER: Duration = Duration::from_millis(300);

#[derive(Clone, Debug)]
pub struct RtpIn {
    pub seq: u16,
    pub ts: u32,
    pub marker: bool,
    pub payload: bytes::Bytes,
    pub arrival: Instant,
}

/// 组好的一帧（H.264 为 Annex-B，VP8 为去掉描述符的帧）
#[derive(Clone, Debug)]
pub struct AssembledFrame {
    pub codec: Codec,
    pub data: Vec<u8>,
    pub key: bool,
    pub rtp_ts: u32,
    /// 这一帧第一个包到达的时刻
    pub first_arrival: Instant,
    /// 这一帧最后一个包（含重传）到达的时刻：之后再晚交给解码器就是解码端积压
    pub last_arrival: Instant,
    /// 组帧完成（可以交给解码器）的时刻
    pub complete: Instant,
    /// 组帧等待：完成时刻 − 本帧最后一个「非重传」包的到达时刻（没丢包时接近 0；等重传、等前一帧时变大）
    pub wait: Duration,
    /// 本帧是否有包靠重传补回
    pub recovered: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    pub frames: Vec<AssembledFrame>,
    /// 要 NACK 的序号（按发送顺序）
    pub nack: Vec<u16>,
    pub pli: bool,
}

impl PartialEq for AssembledFrame {
    fn eq(&self, o: &Self) -> bool {
        self.data == o.data && self.key == o.key && self.rtp_ts == o.rtp_ts
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AsmStats {
    pub packets: u64,
    pub bytes: u64,
    pub duplicates: u64,
    pub late: u64,
    pub padding: u64,
    /// 发现缺的包数（不含放弃的大缺口）
    pub missing: u64,
    pub nack_packets: u64,
    pub nack_count: u64,
    pub recovered: u64,
    /// 靠重传补回的总耗时（ms）
    pub recover_ms_total: u64,
    pub pli_count: u64,
    pub giveups: u64,
    pub frames: u64,
    pub keyframes: u64,
    pub depack_errors: u64,
    /// 关键帧之前被跳过的等待帧
    pub skipped_frames: u64,
    /// 放弃原因：期限到 / NACK 次数用完 / 大缺口
    pub giveup_timer: u64,
    pub giveup_exhausted: u64,
    pub giveup_gap: u64,
    /// 补回的包按「到达前已发 NACK 次数」分布：0（NACK 前就到了：乱序 / FEC）、1、2、3、4+
    pub recover_tries: [u64; 5],
}

#[derive(Clone, Debug)]
struct Pkt {
    ts: u32,
    marker: bool,
    payload: bytes::Bytes,
    arrival: Instant,
    recovered: bool,
}

#[derive(Clone, Copy, Debug)]
struct Miss {
    detected: Instant,
    tries: u32,
    last_sent: Option<Instant>,
}

pub struct Assembler {
    codec: Codec,
    pkts: BTreeMap<u64, Pkt>,
    /// 可能是关键帧开头的包（扩展序号）
    key_starts: BTreeSet<u64>,
    missing: BTreeMap<u64, Miss>,
    highest: Option<u64>,
    /// 下一帧的第一个包（参考链连续时已知）；None = 等关键帧
    next: Option<u64>,
    /// 小于它的包都已输出或放弃
    floor: u64,
    /// 最后一次收到新包（非重复、非迟到）的时刻：没有已知缺口时「卡住」从这里算
    last_progress: Option<Instant>,
    first_packet: Option<Instant>,
    got_key: bool,
    last_pli: Option<Instant>,
    pending_bytes: usize,
    rtt: Duration,
    want_pli: bool,
    /// NACK 最多发几次（PPDESK_ASM_TRIES，默认 [`MAX_NACK_TRIES`]）
    max_tries: u32,
    /// 放弃期限覆盖（PPDESK_ASM_GIVEUP_MS；None = 按 RTT 算）
    giveup_ms: Option<u64>,
    pub stats: AsmStats,
}

fn env_u64(k: &str) -> Option<u64> {
    std::env::var(k).ok().and_then(|v| v.trim().parse().ok())
}

fn unwrap_seq(highest: Option<u64>, s: u16) -> u64 {
    let Some(h) = highest else { return (1u64 << 32) + s as u64 };
    let base = h & !0xffff;
    let cands = [base.wrapping_sub(0x10000) | s as u64, base | s as u64, (base + 0x10000) | s as u64];
    *cands.iter().min_by_key(|c| (**c as i64 - h as i64).unsigned_abs()).unwrap_or(&(base | s as u64))
}

impl Assembler {
    pub fn new(codec: Codec) -> Assembler {
        Assembler {
            codec,
            pkts: BTreeMap::new(),
            key_starts: BTreeSet::new(),
            missing: BTreeMap::new(),
            highest: None,
            next: None,
            floor: 0,
            last_progress: None,
            first_packet: None,
            got_key: false,
            last_pli: None,
            pending_bytes: 0,
            rtt: Duration::from_millis(100),
            want_pli: false,
            max_tries: env_u64("PPDESK_ASM_TRIES").map_or(MAX_NACK_TRIES, |v| v.clamp(1, 20) as u32),
            giveup_ms: env_u64("PPDESK_ASM_GIVEUP_MS").map(|v| v.clamp(50, 5000)),
            stats: AsmStats::default(),
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// RTT：ICE 候选对 RTT 与 ctrl ping/pong RTT 的较小值；没有时按 100ms
    pub fn set_rtt(&mut self, rtt: Duration) {
        self.rtt = rtt.clamp(Duration::from_millis(1), Duration::from_secs(2));
    }

    pub fn rtt(&self) -> Duration {
        self.rtt
    }

    fn resend_after(&self) -> Duration {
        self.rtt.mul_f64(1.25) + Duration::from_millis(10)
    }

    /// 放弃期限。有已知缺包时等 NACK 补回：`clamp(8×RTT + 100ms, 400ms, 1500ms)`（够重发 5 次；通常 5 次 NACK 用完先放弃；
    /// 等的这段时间后面的帧照常缓冲，补回后一起出，比放弃 → PLI → 大关键帧 → 拥塞再丢包快得多）。
    /// 没有已知缺包（尾包丢了、之后没新包，NACK 无从发起）时仍按短期限 `clamp(2.5×RTT + 30ms, 80ms, 700ms)`
    pub fn giveup_after(&self) -> Duration {
        if let Some(ms) = self.giveup_ms {
            return Duration::from_millis(ms);
        }
        if self.missing.is_empty() {
            return (self.rtt.mul_f64(2.5) + Duration::from_millis(30)).clamp(Duration::from_millis(80), Duration::from_millis(700));
        }
        (self.rtt * 8 + Duration::from_millis(100)).clamp(Duration::from_millis(400), Duration::from_millis(1500))
    }

    pub fn pli_interval(&self) -> Duration {
        (self.rtt * 2 + Duration::from_millis(200)).max(Duration::from_millis(500))
    }

    /// 是否在等关键帧（画面冻结中）
    pub fn waiting_keyframe(&self) -> bool {
        self.next.is_none()
    }

    pub fn push(&mut self, p: RtpIn) {
        let now = p.arrival;
        self.first_packet.get_or_insert(now);
        let ext = unwrap_seq(self.highest, p.seq);
        if ext < self.floor || (self.highest.is_some_and(|h| ext + WINDOW < h)) {
            self.stats.late += 1;
            return;
        }
        if self.pkts.contains_key(&ext) {
            self.stats.duplicates += 1;
            return;
        }
        self.stats.packets += 1;
        self.stats.bytes += p.payload.len() as u64;
        self.last_progress = Some(now);
        let recovered = match self.missing.remove(&ext) {
            Some(m) => {
                self.stats.recover_tries[(m.tries as usize).min(4)] += 1;
                if m.tries > 0 {
                    self.stats.recovered += 1;
                    self.stats.recover_ms_total += now.saturating_duration_since(m.detected).as_millis() as u64;
                }
                true
            }
            None => false,
        };
        match self.highest {
            Some(h) if ext > h + 1 => {
                let gap = ext - h - 1;
                if gap > MAX_GAP {
                    // 大面积丢包：不 NACK，放弃当前参考链
                    log::info!("[viewer] 组帧器放弃：缺口 {gap} 包（不重传）");
                    self.stats.giveup_gap += 1;
                    self.give_up(now);
                } else {
                    self.stats.missing += gap;
                    for s in h + 1..ext {
                        self.missing.insert(s, Miss { detected: now, tries: 0, last_sent: None });
                    }
                }
                self.highest = Some(ext);
            }
            Some(h) if ext <= h => {}
            _ => self.highest = Some(ext),
        }
        if p.payload.is_empty() {
            self.stats.padding += 1;
        } else if depack::is_key_start(self.codec, &p.payload) {
            self.key_starts.insert(ext);
        }
        self.pending_bytes += p.payload.len();
        self.pkts.insert(ext, Pkt { ts: p.ts, marker: p.marker, payload: p.payload, arrival: p.arrival, recovered });
        self.prune();
    }

    /// 解码器报错：这条参考链不能用了，等关键帧
    pub fn on_decode_error(&mut self, now: Instant) {
        self.next = None;
        self.request_pli(now, true);
    }

    /// 解码跟不上（积压）：丢掉这条参考链、请求关键帧（按 PLI 间隔限流）。返回是否请求了 PLI
    pub fn resync(&mut self, now: Instant) -> bool {
        self.next = None;
        self.missing.clear();
        self.request_pli(now, false)
    }

    /// 取走待发的 PLI（不等下一次 poll）
    pub fn take_pli(&mut self) -> bool {
        std::mem::take(&mut self.want_pli)
    }

    /// 卡住的起点：next 这一帧组不成时，有已知缺口按最早缺口的发现时刻，没有缺口按最后一次收到新包的时刻；不卡返回 None
    fn stall_since(&self) -> Option<Instant> {
        let n = self.next?;
        if !self.highest.is_some_and(|h| h >= n) {
            return None;
        }
        match self.missing.values().map(|m| m.detected).min() {
            Some(d) => Some(d),
            None => self.last_progress,
        }
    }

    fn request_pli(&mut self, now: Instant, force: bool) -> bool {
        if force || self.last_pli.is_none_or(|t| now.saturating_duration_since(t) >= self.pli_interval()) {
            self.last_pli = Some(now);
            self.stats.pli_count += 1;
            self.want_pli = true;
            return true;
        }
        false
    }

    fn give_up(&mut self, now: Instant) {
        self.stats.giveups += 1;
        self.next = None;
        // 只丢掉 NACK 状态；包留着（后面可能有完整的关键帧）
        self.missing.clear();
        self.request_pli(now, false);
    }

    fn prune(&mut self) {
        let Some(h) = self.highest else { return };
        let min = h.saturating_sub(WINDOW);
        if self.floor < min {
            self.floor = min;
            if self.next.is_some_and(|n| n < min) {
                self.next = None;
            }
        }
        while let Some((&k, _)) = self.pkts.first_key_value() {
            if k >= self.floor && self.pending_bytes <= MAX_PENDING_BYTES {
                break;
            }
            if k >= self.floor {
                // 积压超限：放弃到这里
                self.floor = k + 1;
                if self.next.is_some_and(|n| n <= k) {
                    self.next = None;
                }
            }
            if let Some(p) = self.pkts.remove(&k) {
                self.pending_bytes -= p.payload.len();
            }
        }
        self.key_starts = self.key_starts.split_off(&self.floor);
        self.missing = self.missing.split_off(&self.floor);
    }

    /// 从 start 开始收集一帧：Some((结束序号, 帧)) 或 None（不完整）
    fn collect(&self, start: u64) -> Option<(u64, Vec<u64>)> {
        let first = self.pkts.get(&start)?;
        let mut seqs = vec![start];
        if first.marker {
            return Some((start, seqs));
        }
        let mut s = start + 1;
        loop {
            let p = self.pkts.get(&s)?;
            if p.ts != first.ts {
                // 没有 marker 但时间戳变了：上一帧在 s-1 结束（容错）
                return Some((s - 1, seqs));
            }
            seqs.push(s);
            if p.marker {
                return Some((s, seqs));
            }
            s += 1;
        }
    }

    fn take_frame(&mut self, seqs: &[u64], now: Instant) -> Option<AssembledFrame> {
        let pkts: Vec<Pkt> = seqs.iter().filter_map(|s| self.pkts.remove(s)).collect();
        for p in &pkts {
            self.pending_bytes -= p.payload.len();
        }
        let first = pkts.first()?;
        let last_orig = pkts.iter().filter(|p| !p.recovered).map(|p| p.arrival).max().unwrap_or(first.arrival);
        let recovered = pkts.iter().any(|p| p.recovered);
        let payloads = pkts.iter().map(|p| p.payload.as_ref());
        let r = match self.codec {
            Codec::H264 => depack::h264_frame(payloads).map(|(d, i)| (d, i.idr)),
            Codec::Vp8 => depack::vp8_frame(payloads),
        };
        match r {
            Ok((data, key)) => Some(AssembledFrame {
                codec: self.codec,
                data,
                key,
                rtp_ts: first.ts,
                first_arrival: pkts.iter().map(|p| p.arrival).min().unwrap_or(first.arrival),
                last_arrival: pkts.iter().map(|p| p.arrival).max().unwrap_or(first.arrival),
                complete: now,
                wait: now.saturating_duration_since(last_orig),
                recovered,
            }),
            Err(e) => {
                self.stats.depack_errors += 1;
                log::debug!("[viewer] 解包失败 {e}");
                None
            }
        }
    }

    /// 在 from 之后找一个完整的关键帧
    fn find_key(&self, from: u64) -> Option<(u64, u64, Vec<u64>)> {
        self.key_starts.range(from..).find_map(|&k| self.collect(k).map(|(end, seqs)| (k, end, seqs)))
    }

    /// 跳过开头的填充包
    fn skip_padding(&mut self, mut s: u64) -> u64 {
        while let Some(p) = self.pkts.get(&s) {
            if !p.payload.is_empty() {
                break;
            }
            self.pkts.remove(&s);
            s += 1;
        }
        s
    }

    /// 输出所有能解码的帧、要发的 NACK 和是否要 PLI。每收到一批包后、以及 [`Self::next_deadline`] 到时调用。
    pub fn poll(&mut self, now: Instant) -> Output {
        let mut out = Output::default();
        loop {
            if let Some(start) = self.next {
                let start = self.skip_padding(start);
                self.next = Some(start);
                self.floor = self.floor.max(start);
                if let Some((end, seqs)) = self.collect(start) {
                    self.advance(end);
                    if let Some(f) = self.take_frame(&seqs, now) {
                        self.emit(f, &mut out);
                    } else {
                        // 解包失败（理论上不会，序号齐全）：等关键帧
                        self.next = None;
                        self.request_pli(now, false);
                    }
                    continue;
                }
                // 卡住了：后面如果有完整的关键帧，直接跳过去
                if let Some((k, end, seqs)) = self.find_key(start + 1) {
                    self.skip_to(k, &mut out);
                    self.advance(end);
                    if let Some(f) = self.take_frame(&seqs, now) {
                        self.emit(f, &mut out);
                    }
                    continue;
                }
                break;
            } else {
                let from = self.floor;
                if let Some((k, end, seqs)) = self.find_key(from) {
                    self.skip_to(k, &mut out);
                    self.advance(end);
                    if let Some(f) = self.take_frame(&seqs, now) {
                        self.emit(f, &mut out);
                    } else {
                        self.next = None;
                    }
                    continue;
                }
                break;
            }
        }
        // 卡住判定与放弃：只看确实缺的包（或尾包丢失后没有进展），正常陆续到达的大帧不计时
        if let Some(since) = self.stall_since() {
            let exhausted = self
                .missing
                .values()
                .any(|m| m.tries >= self.max_tries && m.last_sent.is_some_and(|t| now.saturating_duration_since(t) >= self.resend_after()));
            if now.saturating_duration_since(since) >= self.giveup_after() || exhausted {
                if exhausted {
                    self.stats.giveup_exhausted += 1;
                } else {
                    self.stats.giveup_timer += 1;
                }
                let oldest = self.missing.iter().min_by_key(|(_, m)| m.detected);
                log::info!(
                    "[viewer] 组帧器放弃：{}，最早缺包已等 {}ms、NACK {} 次，缺 {} 包，RTT {}ms，期限 {}ms，累计 补回次数分布 {:?} 放弃 期限{}/次数{}/缺口{}",
                    if exhausted { "NACK 次数用完" } else { "期限到" },
                    now.saturating_duration_since(since).as_millis(),
                    oldest.map_or(0, |(_, m)| m.tries),
                    self.missing.len(),
                    self.rtt.as_millis(),
                    self.giveup_after().as_millis(),
                    self.stats.recover_tries,
                    self.stats.giveup_timer,
                    self.stats.giveup_exhausted,
                    self.stats.giveup_gap,
                );
                self.give_up(now);
            }
        }
        // 开头 300ms 没有关键帧 / 等关键帧时按间隔重发 PLI
        if self.next.is_none() {
            let started = self.first_packet.is_some_and(|t| now.saturating_duration_since(t) >= START_PLI_AFTER);
            if self.got_key || started {
                self.request_pli(now, false);
            }
        }
        // NACK：新缺的立即发，过了重发间隔的再发
        let resend = self.resend_after();
        for (&s, m) in self.missing.iter_mut() {
            let due = match m.last_sent {
                None => true,
                Some(t) => m.tries < self.max_tries && now.saturating_duration_since(t) >= resend,
            };
            if due && out.nack.len() < MAX_GAP as usize {
                m.tries += 1;
                m.last_sent = Some(now);
                out.nack.push(s as u16);
            }
        }
        if !out.nack.is_empty() {
            self.stats.nack_count += 1;
            self.stats.nack_packets += out.nack.len() as u64;
        }
        out.pli = std::mem::take(&mut self.want_pli);
        out
    }

    fn advance(&mut self, end: u64) {
        self.next = Some(end + 1);
        self.floor = end + 1;
        self.key_starts = self.key_starts.split_off(&self.floor);
        self.missing = self.missing.split_off(&self.floor);
    }

    /// 跳到关键帧 k：丢掉之前的包，计跳过的帧数
    fn skip_to(&mut self, k: u64, _out: &mut Output) {
        let mut skipped_ts = BTreeSet::new();
        let old: Vec<u64> = self.pkts.range(..k).map(|(s, _)| *s).collect();
        for s in old {
            if let Some(p) = self.pkts.remove(&s) {
                self.pending_bytes -= p.payload.len();
                if !p.payload.is_empty() {
                    skipped_ts.insert(p.ts);
                }
            }
        }
        self.stats.skipped_frames += skipped_ts.len() as u64;
    }

    fn emit(&mut self, f: AssembledFrame, out: &mut Output) {
        self.stats.frames += 1;
        if f.key {
            self.stats.keyframes += 1;
            self.got_key = true;
            // 关键帧到了：之前为等它发的 PLI 不再重发
            self.last_pli = None;
        }
        out.frames.push(f);
    }

    /// 下一次需要调用 poll 的时刻（NACK 重发、放弃、PLI 重发）
    pub fn next_deadline(&self) -> Option<Instant> {
        let mut d: Option<Instant> = None;
        let mut take = |t: Instant| d = Some(d.map_or(t, |x| x.min(t)));
        let resend = self.resend_after();
        for m in self.missing.values() {
            if let Some(t) = m.last_sent {
                take(t + resend);
            }
        }
        if let Some(b) = self.stall_since() {
            take(b + self.giveup_after());
        }
        if self.next.is_none() {
            match (self.last_pli, self.first_packet) {
                (Some(t), _) => take(t + self.pli_interval()),
                (None, Some(f)) => take(f + START_PLI_AFTER),
                _ => {}
            }
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成 H.264 帧的 RTP 包：关键帧 STAP-A(SPS,PPS) + FU-A(IDR)，P 帧单 NAL 或 FU-A
    struct Gen {
        seq: u16,
        ts: u32,
        t0: Instant,
    }

    impl Gen {
        fn new(seq: u16) -> Gen {
            Gen { seq, ts: 1000, t0: Instant::now() }
        }
        fn frame(&mut self, key: bool, size: usize) -> Vec<RtpIn> {
            let mut payloads: Vec<Vec<u8>> = vec![];
            let nal: Vec<u8> =
                if key { vec![0x65, 0x88] } else { vec![0x41, 0x9a] }.into_iter().chain((0..size).map(|i| (i % 200) as u8 + 1)).collect();
            if key {
                payloads.push(vec![24, 0, 3, 0x67, 0x42, 0x1f, 0, 2, 0x68, 0xce]);
            }
            if nal.len() <= 1000 {
                payloads.push(nal);
            } else {
                let body = &nal[1..];
                let chunks: Vec<&[u8]> = body.chunks(1000).collect();
                for (i, c) in chunks.iter().enumerate() {
                    let mut h = nal[0] & 0x1f;
                    if i == 0 {
                        h |= 0x80;
                    }
                    if i == chunks.len() - 1 {
                        h |= 0x40;
                    }
                    let mut v = vec![(nal[0] & 0xe0) | 28, h];
                    v.extend_from_slice(c);
                    payloads.push(v);
                }
            }
            let n = payloads.len();
            let ts = self.ts;
            self.ts = self.ts.wrapping_add(3000);
            payloads
                .into_iter()
                .enumerate()
                .map(|(i, p)| {
                    let seq = self.seq;
                    self.seq = self.seq.wrapping_add(1);
                    RtpIn { seq, ts, marker: i == n - 1, payload: p.into(), arrival: self.t0 }
                })
                .collect()
        }
    }

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    fn feed(a: &mut Assembler, pkts: &[RtpIn], now: Instant) -> Output {
        for p in pkts {
            a.push(RtpIn { arrival: now, ..p.clone() });
        }
        a.poll(now)
    }

    #[test]
    fn in_order_frames_emitted_immediately() {
        let mut g = Gen::new(65530); // 跨序号回绕
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        let o = feed(&mut a, &g.frame(true, 3000), at(t0, 0));
        assert_eq!(o.frames.len(), 1);
        assert!(o.frames[0].key);
        assert!(o.nack.is_empty() && !o.pli);
        for i in 1..20 {
            let o = feed(&mut a, &g.frame(false, 1500), at(t0, i * 16));
            assert_eq!(o.frames.len(), 1, "第 {i} 帧");
            assert!(!o.frames[0].key);
            assert_eq!(o.frames[0].wait, Duration::ZERO);
        }
        assert_eq!(a.stats.frames, 20);
        assert_eq!(a.next_deadline(), None);
    }

    #[test]
    fn starts_mid_stream_waits_for_keyframe_and_plis() {
        let mut g = Gen::new(100);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        let _ = g.frame(true, 3000); // 错过了第一个关键帧
        let o = feed(&mut a, &g.frame(false, 500), at(t0, 0));
        assert!(o.frames.is_empty());
        assert!(!o.pli, "300ms 内先不发 PLI");
        assert_eq!(a.next_deadline(), Some(at(t0, 300)));
        let o = a.poll(at(t0, 300));
        assert!(o.pli);
        let o = a.poll(at(t0, 400));
        assert!(!o.pli, "PLI 间隔内不重发");
        let o = a.poll(at(t0, 800));
        assert!(o.pli, "500ms 后重发");
        let o = feed(&mut a, &g.frame(true, 2000), at(t0, 900));
        assert_eq!(o.frames.len(), 1);
        assert!(o.frames[0].key);
        assert_eq!(a.stats.skipped_frames, 1);
        let o = feed(&mut a, &g.frame(false, 500), at(t0, 916));
        assert_eq!(o.frames.len(), 1);
    }

    #[test]
    fn loss_is_nacked_immediately_and_recovered() {
        let mut g = Gen::new(1);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        a.set_rtt(Duration::from_millis(40));
        feed(&mut a, &g.frame(true, 3000), at(t0, 0));
        let f1 = g.frame(false, 2500); // 3 个包
        let f2 = g.frame(false, 500);
        assert_eq!(f1.len(), 3);
        // 丢 f1 的第 2 个包
        let o = feed(&mut a, &[f1[0].clone(), f1[2].clone()], at(t0, 16));
        assert!(o.frames.is_empty());
        assert_eq!(o.nack, vec![f1[1].seq], "发现缺口立即 NACK");
        let o = feed(&mut a, &f2, at(t0, 32));
        assert!(o.frames.is_empty(), "f2 依赖 f1，不能先出");
        assert!(o.nack.is_empty(), "重发间隔未到");
        // 1.25×40+10 = 60ms 后重发
        let o = a.poll(at(t0, 76));
        assert_eq!(o.nack, vec![f1[1].seq]);
        // 重传到达：f1、f2 一起出（追帧）
        let o = feed(&mut a, &[f1[1].clone()], at(t0, 80));
        assert_eq!(o.frames.len(), 2);
        assert!(o.frames[0].recovered);
        assert_eq!(o.frames[0].wait, Duration::from_millis(64), "f1 等了重传（80 − 16）");
        assert_eq!(o.frames[1].wait, Duration::from_millis(48), "f2 等了 f1（80 − 32）");
        assert_eq!(a.stats.recovered, 1);
        assert_eq!(a.stats.pli_count, 0);
    }

    #[test]
    fn gives_up_after_deadline_and_requests_keyframe() {
        let mut g = Gen::new(500);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        a.set_rtt(Duration::from_millis(200));
        assert_eq!(a.giveup_after(), Duration::from_millis(530), "没有已知缺包：短期限");
        feed(&mut a, &g.frame(true, 1000), at(t0, 0));
        let f1 = g.frame(false, 2500);
        let o = feed(&mut a, &[f1[0].clone(), f1[2].clone()], at(t0, 16));
        assert_eq!(o.nack.len(), 1);
        assert_eq!(a.giveup_after(), Duration::from_millis(1500), "有缺包：8×200+100 封顶 1500ms");
        // 之后的帧照常到达，但都卡在 f1 后面
        for i in 0..10 {
            let o = feed(&mut a, &g.frame(false, 300), at(t0, 32 + i * 16));
            assert!(o.frames.is_empty());
        }
        assert!(!a.poll(at(t0, 16 + 1499)).pli, "期限前继续等重传");
        let o = a.poll(at(t0, 16 + 1500));
        assert!(o.pli, "卡住 1500ms 放弃并 PLI");
        assert!(a.waiting_keyframe());
        // 关键帧到了就恢复
        let o = feed(&mut a, &g.frame(true, 1000), at(t0, 1700));
        assert_eq!(o.frames.len(), 1);
        assert!(o.frames[0].key);
        assert_eq!(a.stats.giveups, 1);
        assert!(a.stats.skipped_frames >= 10);
    }

    #[test]
    fn nack_tries_exhausted_then_give_up() {
        let mut g = Gen::new(10);
        let t0 = g.t0;
        // 重发间隔 1.25×5+10 = 16.25ms，有缺包时放弃期限 400ms
        let mut a2 = Assembler::new(Codec::H264);
        a2.set_rtt(Duration::from_millis(5));
        feed(&mut a2, &g.frame(true, 1000), at(t0, 0));
        let f1 = g.frame(false, 2500);
        feed(&mut a2, &[f1[0].clone(), f1[2].clone()], at(t0, 10));
        let mut nacks = 1;
        let mut pli_at = None;
        for ms in (11..600).step_by(1) {
            let o = a2.poll(at(t0, ms));
            nacks += o.nack.len();
            if o.pli {
                pli_at = Some(ms);
                break;
            }
        }
        assert_eq!(nacks, MAX_NACK_TRIES as usize);
        assert!(pli_at.unwrap() < 400, "{MAX_NACK_TRIES} 次 NACK 都没补回就放弃（早于 400ms 期限）：{pli_at:?}");
    }

    #[test]
    fn keyframe_after_hole_jumps_ahead() {
        let mut g = Gen::new(60000);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        feed(&mut a, &g.frame(true, 1000), at(t0, 0));
        let f1 = g.frame(false, 2500);
        feed(&mut a, &[f1[0].clone()], at(t0, 16)); // f1 后两个包丢了
        let k = g.frame(true, 3000);
        let o = feed(&mut a, &k, at(t0, 40));
        assert_eq!(o.frames.len(), 1, "后面完整的关键帧直接解");
        assert!(o.frames[0].key);
        let o = feed(&mut a, &g.frame(false, 300), at(t0, 56));
        assert_eq!(o.frames.len(), 1);
        assert!(o.nack.is_empty());
    }

    #[test]
    fn duplicates_reorder_and_padding() {
        let mut g = Gen::new(7);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        let k = g.frame(true, 2500);
        // 乱序到达
        let mut rev = k.clone();
        rev.reverse();
        let o = feed(&mut a, &rev, at(t0, 0));
        assert_eq!(o.frames.len(), 1);
        // 重复包
        let o = feed(&mut a, &k, at(t0, 1));
        assert!(o.frames.is_empty());
        assert_eq!(a.stats.late, k.len() as u64, "已输出的旧包按迟到丢弃");
        // 填充包（空负载，占序号）
        let pad = RtpIn { seq: g.seq, ts: g.ts.wrapping_sub(3000), marker: false, payload: bytes::Bytes::new(), arrival: t0 };
        g.seq = g.seq.wrapping_add(1);
        a.push(pad);
        let o = feed(&mut a, &g.frame(false, 300), at(t0, 16));
        assert_eq!(o.frames.len(), 1, "跳过填充包");
        assert!(o.nack.is_empty());
        assert_eq!(a.stats.padding, 1);
    }

    #[test]
    fn huge_gap_is_not_nacked() {
        let mut g = Gen::new(1);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        feed(&mut a, &g.frame(true, 500), at(t0, 0));
        g.seq = g.seq.wrapping_add(400);
        let o = feed(&mut a, &g.frame(false, 500), at(t0, 16));
        assert!(o.nack.is_empty());
        assert!(o.pli);
        assert!(a.waiting_keyframe());
    }

    #[test]
    fn decode_error_requests_keyframe() {
        let mut g = Gen::new(1);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        feed(&mut a, &g.frame(true, 500), at(t0, 0));
        a.on_decode_error(at(t0, 5));
        let o = feed(&mut a, &g.frame(false, 500), at(t0, 16));
        assert!(o.pli);
        assert!(o.frames.is_empty(), "非关键帧不能接在坏掉的链上");
        let o = feed(&mut a, &g.frame(true, 500), at(t0, 32));
        assert_eq!(o.frames.len(), 1);
    }

    /// 大帧按限速陆续到达、没有丢包：不能当成卡住（审查问题：慢到的大 P 帧被丢、大 IDR 触发 PLI 循环）
    #[test]
    fn slow_large_frames_in_order_are_not_given_up() {
        for rtt in [2u64, 5, 50] {
            let mut g = Gen::new(40000);
            let t0 = g.t0;
            let mut a = Assembler::new(Codec::H264);
            a.set_rtt(Duration::from_millis(rtt));
            let o = feed(&mut a, &g.frame(true, 1000), at(t0, 0));
            assert_eq!(o.frames.len(), 1);
            // 200 包的 P 帧，每 4ms 一个（共 800ms，远超放弃期限）
            let p = g.frame(false, 200 * 1000 - 10);
            assert_eq!(p.len(), 200);
            let mut got = vec![];
            for (i, pk) in p.iter().enumerate() {
                let now = at(t0, 10 + i as u64 * 4);
                // 视频线程也会在 next_deadline 时醒来调 poll
                let o = a.poll(now);
                assert!(!o.pli && o.nack.is_empty(), "RTT {rtt}：第 {i} 包前不应 PLI / NACK");
                let o = feed(&mut a, std::slice::from_ref(pk), now);
                assert!(!o.pli, "RTT {rtt}：第 {i} 包时不应 PLI");
                got.extend(o.frames);
            }
            assert_eq!(got.len(), 1, "RTT {rtt}：大 P 帧应输出");
            // 150 包的 IDR，用 600ms 到齐
            let k = g.frame(true, 150 * 1000 - 10);
            let mut got = vec![];
            for (i, pk) in k.iter().enumerate() {
                let now = at(t0, 900 + i as u64 * 4);
                assert!(!a.poll(now).pli);
                let o = feed(&mut a, std::slice::from_ref(pk), now);
                assert!(!o.pli, "RTT {rtt}：IDR 第 {i} 包时不应 PLI");
                got.extend(o.frames);
            }
            assert_eq!(got.len(), 1);
            assert!(got[0].key);
            assert_eq!(a.stats.pli_count, 0);
            assert_eq!(a.stats.giveups, 0);
            assert!(!a.waiting_keyframe());
        }
    }

    /// 尾包（marker）丢了、之后没有新包：没有已知缺口，按「最后一个包之后没有进展」放弃
    #[test]
    fn tail_loss_without_progress_gives_up() {
        let mut g = Gen::new(9);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        a.set_rtt(Duration::from_millis(20));
        assert_eq!(a.giveup_after(), Duration::from_millis(80));
        feed(&mut a, &g.frame(true, 500), at(t0, 0));
        let f = g.frame(false, 2500);
        let o = feed(&mut a, &f[..2], at(t0, 10));
        assert!(o.frames.is_empty() && o.nack.is_empty());
        assert_eq!(a.next_deadline(), Some(at(t0, 90)));
        assert!(!a.poll(at(t0, 89)).pli);
        assert!(a.poll(at(t0, 90)).pli);
        assert!(a.waiting_keyframe());
    }

    #[test]
    fn seq_unwrap() {
        assert_eq!(unwrap_seq(Some((1 << 32) + 65535), 0), (1 << 32) + 65536);
        assert_eq!(unwrap_seq(Some((1 << 32) + 65536), 65535), (1 << 32) + 65535);
        assert_eq!(unwrap_seq(Some((1 << 32) + 100), 90), (1 << 32) + 90);
    }

    /// 随机丢包仿真：发送端按 27fps 发 P 帧、收到 PLI 后发大关键帧（间隔 ≥500ms），原包和重传包都按同一概率丢，
    /// 单程延迟 RTT/2 + 0–5ms 抖动。返回 (放弃次数, PLI 次数, 冻结总时长 ms, 输出帧数)
    pub(crate) fn simulate(loss_pm: u64, rtt_ms: u64, secs: u64, p_size: usize, key_size: usize, seed: u64) -> (u64, u64, u64, u64) {
        use std::collections::HashMap;
        let mut rng = seed | 1;
        let mut rnd = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut g = Gen::new(1000);
        let t0 = g.t0;
        let mut a = Assembler::new(Codec::H264);
        a.set_rtt(Duration::from_millis(rtt_ms));
        let total = secs * 1000;
        let mut inbox: Vec<Vec<RtpIn>> = vec![vec![]; (total + 2000) as usize];
        let mut sent: HashMap<u16, RtpIn> = HashMap::new();
        let mut want_key = true; // 开头先发关键帧
        let mut last_key_ms: Option<u64> = None;
        let mut pli_arrive: Option<u64> = None;
        let mut send_free_ms = 0f64; // 限速：10Mbps，1000 字节/包 ≈ 0.8ms
        let (mut last_out, mut freeze_ms, mut frames) = (None::<u64>, 0u64, 0u64);
        let half = rtt_ms / 2;
        // SIM_BURST=n：突发丢包（Gilbert–Elliott，平均突发长 n 包，总丢包率不变）；SIM_PACED=1：重传包走同一发送限速队列
        let burst = std::env::var("SIM_BURST").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(1).max(1);
        let paced = std::env::var("SIM_PACED").is_ok_and(|v| v == "1");
        let mut bad = false;
        let mut lost = move |r: u64, r2: u64| -> bool {
            if burst <= 1 {
                return r % 1000 < loss_pm;
            }
            // 坏态里每包都丢，平均停留 burst 包；进入坏态概率 p 使稳态丢包率 = loss
            let leave = 1000 / burst;
            let enter = (loss_pm * leave / (1000 - loss_pm).max(1)).max(1);
            bad = if bad { r2 % 1000 >= leave } else { r2 % 1000 < enter };
            let _ = r;
            bad
        };
        for t in 0..total {
            // 发送端
            if pli_arrive.is_some_and(|x| x <= t) {
                pli_arrive = None;
                want_key = true;
            }
            if t % 37 == 0 {
                let key = want_key && last_key_ms.is_none_or(|k| t >= k + 500);
                if key {
                    want_key = false;
                    last_key_ms = Some(t);
                }
                let pk = g.frame(key, if key { key_size } else { p_size });
                send_free_ms = send_free_ms.max(t as f64);
                for p in pk {
                    let st = send_free_ms;
                    send_free_ms += 0.8;
                    sent.insert(p.seq, p.clone());
                    if !lost(rnd(), rnd()) {
                        let at = st as u64 + half + rnd() % 6;
                        inbox[at as usize].push(p);
                    }
                }
            }
            // 接收端
            let now = t0 + Duration::from_millis(t);
            let arrived = std::mem::take(&mut inbox[t as usize]);
            for p in arrived {
                a.push(RtpIn { arrival: now, ..p });
            }
            let o = a.poll(now);
            for f in &o.frames {
                let _ = f;
                if let Some(l) = last_out {
                    let gap = t - l;
                    if gap > 187 {
                        freeze_ms += gap;
                    }
                }
                last_out = Some(t);
                frames += 1;
            }
            for s in o.nack {
                if let Some(p) = sent.get(&s) {
                    let st = if paced {
                        send_free_ms = send_free_ms.max((t + half) as f64);
                        let st = send_free_ms;
                        send_free_ms += 0.8;
                        st as u64
                    } else {
                        t + half
                    };
                    if !lost(rnd(), rnd()) {
                        let at = st + half + rnd() % 6;
                        if (at as usize) < inbox.len() {
                            inbox[at as usize].push(p.clone());
                        }
                    }
                }
            }
            if o.pli && rnd() % 1000 >= loss_pm {
                pli_arrive = Some(t + half);
            }
        }
        (a.stats.giveups, a.stats.pli_count, freeze_ms, frames)
    }

    #[test]
    #[ignore]
    fn sim_random_loss() {
        for (loss, rtt) in [(0u64, 45u64), (50, 45), (120, 45), (120, 90), (200, 45)] {
            let mut r = (0, 0, 0, 0);
            for seed in 1..=5u64 {
                let x = simulate(loss, rtt, 120, 12_000, 150_000, seed * 7919);
                r = (r.0 + x.0, r.1 + x.1, r.2 + x.2, r.3 + x.3);
            }
            eprintln!("[sim] 丢包 {}‰ RTT {rtt}ms 5×120s：放弃 {} PLI {} 冻结 {}ms 帧 {}", loss, r.0, r.1, r.2, r.3);
        }
    }
}
