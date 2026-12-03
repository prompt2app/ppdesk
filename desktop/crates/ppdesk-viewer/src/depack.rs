//! RTP 负载解包（SPEC-RS §18.5）：H.264（RFC 6184，packetization-mode=1：单 NAL、STAP-A、FU-A）→ Annex-B；
//! VP8（RFC 7741 负载描述符）→ 原始 VP8 帧。按「一帧的全部包、按序号排好」整体解包，每帧独立状态，前一帧残留的 FU-A 不会污染下一帧。
//! 另提供单个包的判定：是不是帧头、是不是关键帧的开头（组帧器重新同步时找关键帧用）。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Vp8,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "H264",
            Codec::Vp8 => "VP8",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DepackError {
    Empty,
    /// 不支持的 NAL 类型（STAP-B / MTAP / FU-B，packetization-mode=1 不会出现）
    Unsupported(u8),
    Truncated,
    /// FU-A 分片缺头 / 缺尾
    BrokenFragment,
}

impl std::fmt::Display for DepackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DepackError::Empty => write!(f, "空帧"),
            DepackError::Unsupported(t) => write!(f, "不支持的 NAL 类型 {t}"),
            DepackError::Truncated => write!(f, "负载截断"),
            DepackError::BrokenFragment => write!(f, "FU-A 分片不完整"),
        }
    }
}

const START: [u8; 4] = [0, 0, 0, 1];
pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;
const STAP_A: u8 = 24;
const FU_A: u8 = 28;

/// 一帧 H.264 解包结果里的 NAL 类型统计
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct H264Info {
    pub idr: bool,
    pub sps: bool,
    pub pps: bool,
    pub slices: u32,
}

/// 一帧的全部 RTP 负载（按序号）→ Annex-B（每个 NAL 前 00 00 00 01）
pub fn h264_frame<'a>(payloads: impl IntoIterator<Item = &'a [u8]>) -> Result<(Vec<u8>, H264Info), DepackError> {
    let mut out = Vec::new();
    let mut info = H264Info::default();
    let mut in_fu = false;
    let note = |t: u8, info: &mut H264Info| match t {
        NAL_IDR => {
            info.idr = true;
            info.slices += 1;
        }
        1..=4 => info.slices += 1,
        NAL_SPS => info.sps = true,
        NAL_PPS => info.pps = true,
        _ => {}
    };
    for p in payloads {
        if p.is_empty() {
            continue; // 填充包
        }
        let t = p[0] & 0x1f;
        match t {
            1..=23 => {
                if in_fu {
                    return Err(DepackError::BrokenFragment);
                }
                out.extend_from_slice(&START);
                out.extend_from_slice(p);
                note(t, &mut info);
            }
            STAP_A => {
                if in_fu {
                    return Err(DepackError::BrokenFragment);
                }
                let mut i = 1;
                while i < p.len() {
                    if i + 2 > p.len() {
                        return Err(DepackError::Truncated);
                    }
                    let n = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                    i += 2;
                    if n == 0 || i + n > p.len() {
                        return Err(DepackError::Truncated);
                    }
                    out.extend_from_slice(&START);
                    out.extend_from_slice(&p[i..i + n]);
                    note(p[i] & 0x1f, &mut info);
                    i += n;
                }
            }
            FU_A => {
                if p.len() < 2 {
                    return Err(DepackError::Truncated);
                }
                let (s, e, inner) = (p[1] & 0x80 != 0, p[1] & 0x40 != 0, p[1] & 0x1f);
                if s {
                    if in_fu {
                        return Err(DepackError::BrokenFragment);
                    }
                    out.extend_from_slice(&START);
                    out.push((p[0] & 0xe0) | inner);
                    note(inner, &mut info);
                    in_fu = true;
                } else if !in_fu {
                    return Err(DepackError::BrokenFragment);
                }
                out.extend_from_slice(&p[2..]);
                if e {
                    in_fu = false;
                }
            }
            0 | 30 | 31 => {} // 保留类型：忽略
            t => return Err(DepackError::Unsupported(t)),
        }
    }
    if in_fu {
        return Err(DepackError::BrokenFragment);
    }
    if out.is_empty() {
        return Err(DepackError::Empty);
    }
    Ok((out, info))
}

/// slice header 第一个字段 first_mb_in_slice 为 0（ue(v) 的 0 编码为单个 1 比特）
fn first_mb_zero(slice_data_first_byte: Option<&u8>) -> bool {
    slice_data_first_byte.is_some_and(|b| b & 0x80 != 0)
}

/// 单个包的第一个 NAL：(类型, 是否为该 NAL 的开头, slice 数据的第一个字节)
fn h264_first_nal(p: &[u8]) -> Option<(u8, bool, Option<&u8>)> {
    let t = *p.first()? & 0x1f;
    match t {
        1..=23 => Some((t, true, p.get(1))),
        STAP_A => {
            let n = u16::from_be_bytes([*p.get(1)?, *p.get(2)?]) as usize;
            let nal = p.get(3..3 + n)?;
            Some((nal.first()? & 0x1f, true, nal.get(1)))
        }
        FU_A => {
            let h = *p.get(1)?;
            Some((h & 0x1f, h & 0x80 != 0, p.get(2)))
        }
        _ => None,
    }
}

/// 这个包是不是一帧的第一个包：第一个 NAL 是 SPS/PPS/AUD/SEI，或 first_mb_in_slice == 0 的 slice 开头
pub fn h264_is_frame_start(p: &[u8]) -> bool {
    match h264_first_nal(p) {
        Some((NAL_SPS | NAL_PPS | NAL_AUD | NAL_SEI, true, _)) => true,
        Some((1..=5, true, b)) => first_mb_zero(b),
        _ => false,
    }
}

/// 这个包是不是关键帧的第一个包：以 SPS 开头（Chromium、Rust 被控端都在 IDR 前带 SPS/PPS），或 first_mb == 0 的 IDR slice 开头
pub fn h264_is_key_start(p: &[u8]) -> bool {
    match h264_first_nal(p) {
        Some((NAL_SPS, true, _)) => true,
        Some((NAL_IDR, true, b)) => first_mb_zero(b),
        _ => false,
    }
}

/// VP8 负载描述符：(描述符长度, S 位, 分区号 PID)
fn vp8_descriptor(p: &[u8]) -> Option<(usize, bool, u8)> {
    let b0 = *p.first()?;
    let (s, pid) = (b0 & 0x10 != 0, b0 & 0x07);
    let mut i = 1;
    if b0 & 0x80 != 0 {
        let x = *p.get(i)?;
        i += 1;
        if x & 0x80 != 0 {
            // PictureID：M 位为 1 时 15 位（2 字节）
            let m = *p.get(i)?;
            i += if m & 0x80 != 0 { 2 } else { 1 };
        }
        if x & 0x40 != 0 {
            i += 1; // TL0PICIDX
        }
        if x & 0x30 != 0 {
            i += 1; // TID / Y / KEYIDX
        }
    }
    (i <= p.len()).then_some((i, s, pid))
}

/// 一帧的全部 RTP 负载（按序号）→ VP8 帧（去掉负载描述符）；返回 (数据, 是否关键帧)
pub fn vp8_frame<'a>(payloads: impl IntoIterator<Item = &'a [u8]>) -> Result<(Vec<u8>, bool), DepackError> {
    let mut out = Vec::new();
    let mut key = None;
    for p in payloads {
        if p.is_empty() {
            continue;
        }
        let (n, s, pid) = vp8_descriptor(p).ok_or(DepackError::Truncated)?;
        let body = &p[n..];
        if key.is_none() {
            if !(s && pid == 0) {
                return Err(DepackError::BrokenFragment);
            }
            key = Some(body.first().ok_or(DepackError::Truncated)? & 0x01 == 0);
        }
        out.extend_from_slice(body);
    }
    match key {
        Some(k) if !out.is_empty() => Ok((out, k)),
        _ => Err(DepackError::Empty),
    }
}

pub fn vp8_is_frame_start(p: &[u8]) -> bool {
    matches!(vp8_descriptor(p), Some((_, true, 0)))
}

pub fn vp8_is_key_start(p: &[u8]) -> bool {
    match vp8_descriptor(p) {
        Some((n, true, 0)) => p.get(n).is_some_and(|b| b & 0x01 == 0),
        _ => false,
    }
}

pub fn is_frame_start(c: Codec, p: &[u8]) -> bool {
    match c {
        Codec::H264 => h264_is_frame_start(p),
        Codec::Vp8 => vp8_is_frame_start(p),
    }
}

/// VP8 关键帧头里的画面尺寸（组好的帧，已去掉负载描述符）：帧标记 3 字节（第 0 位为 0 表示关键帧）、
/// 起始码 9d 01 2a、宽高各 2 字节（低 14 位是尺寸，高 2 位是缩放）。不是关键帧或格式不对返回 None
pub fn vp8_key_size(frame: &[u8]) -> Option<(u32, u32)> {
    if frame.len() < 10 || frame[0] & 1 != 0 || frame[3..6] != [0x9d, 0x01, 0x2a] {
        return None;
    }
    let w = u16::from_le_bytes([frame[6], frame[7]]) & 0x3fff;
    let h = u16::from_le_bytes([frame[8], frame[9]]) & 0x3fff;
    Some((w as u32, h as u32))
}

pub fn is_key_start(c: Codec, p: &[u8]) -> bool {
    match c {
        Codec::H264 => h264_is_key_start(p),
        Codec::Vp8 => vp8_is_key_start(p),
    }
}

/// Annex-B → NAL 列表（不含起始码）；解码器用
pub fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut out = vec![];
    let mut i = 0;
    let mut start = None;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start {
                let mut e = i;
                while e > s && data[e - 1] == 0 {
                    e -= 1;
                }
                out.push(&data[s..e]);
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if s < data.len() {
            out.push(&data[s..]);
        }
    }
    out.into_iter().filter(|n| !n.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fu(nal: &[u8], mtu: usize) -> Vec<Vec<u8>> {
        let ind = (nal[0] & 0xe0) | FU_A;
        let t = nal[0] & 0x1f;
        let body = &nal[1..];
        let chunks: Vec<&[u8]> = body.chunks(mtu).collect();
        chunks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut h = t;
                if i == 0 {
                    h |= 0x80;
                }
                if i == chunks.len() - 1 {
                    h |= 0x40;
                }
                let mut v = vec![ind, h];
                v.extend_from_slice(c);
                v
            })
            .collect()
    }

    #[test]
    fn h264_stap_and_fu() {
        let sps = vec![0x67, 0x42, 0xe0, 0x1f, 0xaa];
        let pps = vec![0x68, 0xce, 0x3c, 0x80];
        let idr: Vec<u8> = std::iter::once(0x65).chain(std::iter::once(0x88)).chain((0..3000).map(|i| (i % 251) as u8)).collect();
        let mut stap = vec![STAP_A];
        for n in [&sps, &pps] {
            stap.extend_from_slice(&(n.len() as u16).to_be_bytes());
            stap.extend_from_slice(n);
        }
        let mut pkts = vec![stap.clone()];
        pkts.extend(fu(&idr, 1000));
        assert!(h264_is_frame_start(&pkts[0]));
        assert!(h264_is_key_start(&pkts[0]));
        assert!(h264_is_key_start(&pkts[1]), "FU-A 开头的 IDR（first_mb=0）");
        assert!(!h264_is_frame_start(&pkts[2]), "FU-A 中间片");
        let (data, info) = h264_frame(pkts.iter().map(|p| p.as_slice())).unwrap();
        assert!(info.idr && info.sps && info.pps);
        let nals = annexb_nals(&data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &sps[..]);
        assert_eq!(nals[1], &pps[..]);
        assert_eq!(nals[2], &idr[..]);
        // 缺中间片
        let broken: Vec<&[u8]> = vec![&pkts[0], &pkts[1], pkts.last().unwrap()];
        assert!(h264_frame(broken.iter().copied()).is_ok(), "缺中间片无法从负载本身发现（由组帧器按序号保证），这里只检查头尾");
        let no_tail: Vec<&[u8]> = vec![&pkts[0], &pkts[1]];
        assert_eq!(h264_frame(no_tail.iter().copied()), Err(DepackError::BrokenFragment));
        let no_head: Vec<&[u8]> = vec![&pkts[2], &pkts[3]];
        assert_eq!(h264_frame(no_head.iter().copied()), Err(DepackError::BrokenFragment));
        // P 帧单 NAL，first_mb != 0 的第二个 slice 不是帧头
        assert!(h264_is_frame_start(&[0x41, 0x9a, 0x00]));
        assert!(!h264_is_frame_start(&[0x41, 0x1a, 0x00]));
        assert!(!h264_is_key_start(&[0x41, 0x9a, 0x00]));
        assert_eq!(h264_frame([&[0x3a_u8, 0, 0][..]]), Err(DepackError::Unsupported(26)));
    }

    #[test]
    fn vp8_descriptors() {
        // X=1, I=1（15 位 PictureID），S=1 PID=0，关键帧（P=0）
        let key = [0x90, 0x80, 0x81, 0x23, 0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a];
        assert!(vp8_is_frame_start(&key));
        assert!(vp8_is_key_start(&key));
        let cont = [0x80, 0x80, 0x81, 0x23, 0xaa, 0xbb];
        assert!(!vp8_is_frame_start(&cont));
        let (data, k) = vp8_frame([&key[..], &cont[..]]).unwrap();
        assert!(k);
        assert_eq!(data, vec![0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, 0xaa, 0xbb]);
        // 7 位 PictureID、带 TL0PICIDX 和 TID，非关键帧
        let delta = [0x90, 0xe0, 0x05, 0x07, 0x40, 0x31, 0x00];
        assert!(vp8_is_frame_start(&delta) && !vp8_is_key_start(&delta));
        let (d, k) = vp8_frame([&delta[..]]).unwrap();
        assert!(!k);
        assert_eq!(d, vec![0x31, 0x00]);
        // 没有扩展字段的最简描述符
        assert!(vp8_is_key_start(&[0x10, 0x00, 0x00]));
        assert_eq!(vp8_frame([&cont[..]]), Err(DepackError::BrokenFragment));
        assert_eq!(vp8_frame([&[0x90_u8, 0x80][..]]), Err(DepackError::Truncated));
    }

    #[test]
    fn annexb_split() {
        let d = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        let n = annexb_nals(&d);
        assert_eq!(n, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5][..]]);
    }

    #[test]
    fn vp8_key_size_from_header() {
        // 关键帧：标记 3 字节（第 0 位 0）+ 9d 01 2a + 宽 1920 + 高 1080（高 2 位缩放不算尺寸）
        let mut f = vec![0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a];
        f.extend_from_slice(&(1920u16 | 0x4000).to_le_bytes());
        f.extend_from_slice(&1080u16.to_le_bytes());
        f.extend_from_slice(&[0; 8]);
        assert_eq!(vp8_key_size(&f), Some((1920, 1080)));
        let mut big = f.clone();
        big[6..10].copy_from_slice(&[0xff, 0x3f, 0xff, 0x3f]);
        assert_eq!(vp8_key_size(&big), Some((16383, 16383)));
        assert!(!crate::decode::size_ok(16383, 16383));
        assert!(crate::decode::size_ok(7680, 4320) && crate::decode::size_ok(1920, 1080));
        assert!(!crate::decode::size_ok(8192, 8192), "面积超限");
        // P 帧、截断、起始码不对
        let mut p = f.clone();
        p[0] |= 1;
        assert_eq!(vp8_key_size(&p), None);
        assert_eq!(vp8_key_size(&f[..9]), None);
        let mut bad = f.clone();
        bad[4] = 0;
        assert_eq!(vp8_key_size(&bad), None);
    }
}
