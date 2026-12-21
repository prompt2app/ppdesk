//! 日志：写 `<userData>/logs/ppdesk.log`，超过 5MB 改名为 `ppdesk.old.log` 后重新开始（与 filelog.js 相同）。
//! 行格式 `ISO时间 LEVEL 内容`，LEVEL 为 INFO / WARN / ERROR / FATAL / PAGE（另有 DEBUG / TRACE）。
//!
//! 默认级别 INFO，webrtc 相关模块默认 WARN；环境变量 `PPDESK_LOG`（如 `debug` 或 `debug,webrtc=warn`）覆盖。
//! 不记验证码、固定密码、会话密钥、deviceKey。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_LOG: u64 = 5 * 1024 * 1024;

struct Inner {
    path: Option<PathBuf>,
    file: Option<File>,
    size: u64,
}

pub struct FileLogger {
    inner: Mutex<Inner>,
    default_level: log::LevelFilter,
    directives: Vec<(String, log::LevelFilter)>,
    echo: bool,
}

static LOGGER: std::sync::OnceLock<FileLogger> = std::sync::OnceLock::new();

fn parse_level(s: &str) -> Option<log::LevelFilter> {
    s.trim().parse().ok()
}

/// 解析 `PPDESK_LOG`：`level` 或 `level,target=level,...`
fn parse_spec(spec: &str) -> (log::LevelFilter, Vec<(String, log::LevelFilter)>) {
    let mut def = log::LevelFilter::Info;
    // webrtc-rs 各子 crate 的 info 很吵（每个 ICE / DTLS 状态都记），默认只记 warn；
    // DTLS 对浏览器 ClientHello 里不认识的扩展、mDNS 的回落提示每次连接都有，只记 error
    let mut dirs: Vec<(String, log::LevelFilter)> = [
        ("webrtc", log::LevelFilter::Warn),
        ("rtc", log::LevelFilter::Warn),
        ("rtc_dtls", log::LevelFilter::Error),
        ("rtc_mdns", log::LevelFilter::Error),
        // 收到重传 / 重复的 SRTP 包每个都记一条 warn（"srtp ... duplicated"），弱网时几分钟写满 5MB 把日志轮转掉
        ("rtc::peer_connection::handler", log::LevelFilter::Error),
    ]
    .into_iter()
    .map(|(t, l)| (t.to_string(), l))
    .collect();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((t, l)) = part.split_once('=') {
            if let Some(l) = parse_level(l) {
                dirs.retain(|(x, _)| x != t.trim());
                dirs.push((t.trim().to_string(), l));
            }
        } else if let Some(l) = parse_level(part) {
            def = l;
        }
    }
    // 更长（更具体）的前缀优先
    dirs.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    (def, dirs)
}

/// ISO 8601 UTC 时间（毫秒），与 JS `new Date().toISOString()` 相同
pub fn iso_now() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    iso_from_ms(d.as_millis() as i64)
}

pub fn iso_from_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // 公历换算（Howard Hinnant 的 civil_from_days）
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60, millis)
}

impl FileLogger {
    fn level_for(&self, target: &str) -> log::LevelFilter {
        for (t, l) in &self.directives {
            if target.starts_with(t.as_str()) {
                return *l;
            }
        }
        self.default_level
    }

    /// 直接写一行（级别名任意，例如 PAGE / FATAL）
    pub fn write_line(&self, level: &str, msg: &str) {
        let line = format!("{} {} {}\n", iso_now(), level, msg);
        if self.echo {
            eprint!("{line}");
        }
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let Some(path) = g.path.clone() else { return };
        if g.file.is_none() || g.size > MAX_LOG {
            if g.size > MAX_LOG {
                g.file = None;
                let _ = std::fs::rename(&path, path.with_file_name("ppdesk.old.log"));
            }
            let mut opts = OpenOptions::new();
            opts.create(true).append(true);
            #[cfg(unix)]
            {
                // 日志里有设备 ID、对端 ID 等，只给本人读
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(f) => {
                    g.size = f.metadata().map(|m| m.len()).unwrap_or(0);
                    g.file = Some(f);
                }
                Err(_) => return,
            }
        }
        if let Some(f) = g.file.as_mut() {
            if f.write_all(line.as_bytes()).is_ok() {
                g.size += line.len() as u64;
            }
        }
    }
}

impl log::Log for FileLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level_for(m.target())
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let lvl = match r.level() {
            log::Level::Error => "ERROR",
            log::Level::Warn => "WARN",
            log::Level::Info => "INFO",
            log::Level::Debug => "DEBUG",
            log::Level::Trace => "TRACE",
        };
        let target = r.target();
        let msg = if target.starts_with("ppdesk") { format!("{}", r.args()) } else { format!("[{}] {}", target, r.args()) };
        self.write_line(lvl, &msg);
    }

    fn flush(&self) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(f) = g.file.as_mut() {
                let _ = f.flush();
            }
        }
    }
}

/// 初始化日志（只生效一次）；返回日志文件路径。同时安装 panic hook 写 FATAL。
pub fn init(user_data: &Path) -> Option<PathBuf> {
    let dir = user_data.join("logs");
    let path = std::fs::create_dir_all(&dir).ok().map(|_| dir.join("ppdesk.log"));
    let (default_level, directives) = parse_spec(&std::env::var("PPDESK_LOG").unwrap_or_default());
    let logger = FileLogger {
        inner: Mutex::new(Inner { path: path.clone(), file: None, size: 0 }),
        default_level,
        directives,
        echo: cfg!(debug_assertions) || std::env::var("PPDESK_LOG_STDERR").is_ok(),
    };
    if let (Ok(()), Some(l)) = (LOGGER.set(logger), LOGGER.get()) {
        let max = l.directives.iter().map(|d| d.1).chain([l.default_level]).max().unwrap_or(log::LevelFilter::Info);
        let _ = log::set_logger(l);
        log::set_max_level(max);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let t = std::thread::current();
            write_line("FATAL", &format!("panic（线程 {}）: {info}", t.name().unwrap_or("?")));
            prev(info);
        }));
    }
    path
}

/// 写一行任意级别（日志未初始化时忽略）
pub fn write_line(level: &str, msg: &str) {
    if let Some(l) = LOGGER.get() {
        l.write_line(level, msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_format() {
        assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(1733123456789), "2024-12-02T07:10:56.789Z");
        assert_eq!(iso_from_ms(951782400000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn spec_parsing() {
        let (d, dirs) = parse_spec("debug,webrtc=error,ppdesk_signal=trace");
        assert_eq!(d, log::LevelFilter::Debug);
        assert!(dirs.contains(&("webrtc".into(), log::LevelFilter::Error)));
        assert!(dirs.contains(&("ppdesk_signal".into(), log::LevelFilter::Trace)));
        let (d, dirs) = parse_spec("");
        assert_eq!(d, log::LevelFilter::Info);
        // 更具体的前缀排在前面
        let pos = |t: &str| dirs.iter().position(|x| x.0 == t).unwrap();
        assert!(pos("rtc_dtls") < pos("rtc"));
        assert!(pos("rtc::peer_connection::handler") < pos("rtc"));
    }
}
