//! H.264 码流格式转换：VideoToolbox / MF 输出的 AVCC（长度前缀）→ Annex-B（起始码），
//! 以及测试用的 NAL 解析。

pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// 把 AVCC（每个 NAL 前 `len_size` 字节大端长度）追加成 Annex-B。格式错误时返回 false（已追加的部分保留）。
pub fn avcc_to_annexb(src: &[u8], len_size: usize, out: &mut Vec<u8>) -> bool {
    if !(1..=4).contains(&len_size) {
        return false;
    }
    let mut i = 0;
    while i + len_size <= src.len() {
        let mut n = 0usize;
        for b in &src[i..i + len_size] {
            n = (n << 8) | *b as usize;
        }
        i += len_size;
        if n == 0 || i + n > src.len() {
            return false;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&src[i..i + n]);
        i += n;
    }
    i == src.len()
}

/// 拆分 Annex-B 码流，返回每个 NAL（不含起始码）
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else if i + 4 <= data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            starts.push((i, i + 4));
            i += 4;
        } else {
            i += 1;
        }
    }
    let mut out = vec![];
    for (k, &(_, body)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|s| s.0).unwrap_or(data.len());
        if body < end {
            out.push(&data[body..end]);
        }
    }
    out
}

/// NAL 类型（低 5 位）：5 = IDR，7 = SPS，8 = PPS
pub fn nal_types(data: &[u8]) -> Vec<u8> {
    split_annexb(data).iter().map(|n| n[0] & 0x1f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avcc_roundtrip() {
        let avcc = [0, 0, 0, 2, 0x65, 0xaa, 0, 0, 0, 3, 0x41, 1, 2];
        let mut out = vec![];
        assert!(avcc_to_annexb(&avcc, 4, &mut out));
        assert_eq!(out, [0, 0, 0, 1, 0x65, 0xaa, 0, 0, 0, 1, 0x41, 1, 2]);
        assert_eq!(nal_types(&out), vec![5, 1]);
        let nals = split_annexb(&out);
        assert_eq!(nals, vec![&[0x65, 0xaa][..], &[0x41, 1, 2][..]]);
    }

    #[test]
    fn avcc_bad_length() {
        let mut out = vec![];
        assert!(!avcc_to_annexb(&[0, 0, 0, 9, 1, 2], 4, &mut out));
        assert!(!avcc_to_annexb(&[0, 0, 0, 0], 4, &mut out));
        assert!(!avcc_to_annexb(&[1, 2], 5, &mut out));
        let mut out = vec![];
        assert!(avcc_to_annexb(&[0, 1, 0x67], 2, &mut out));
        assert_eq!(out, [0, 0, 0, 1, 0x67]);
    }

    #[test]
    fn split_three_byte_start_codes() {
        let d = [0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3];
        assert_eq!(nal_types(&d), vec![7, 8, 5]);
    }
}
