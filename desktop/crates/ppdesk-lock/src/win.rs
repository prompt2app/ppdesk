use crate::{pipe_name, Hello, Op};
use std::ffi::c_void;
use std::fs::File;
use std::io::{Error, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{LocalFree, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{IsWellKnownSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

/// FILE_GENERIC_READ | FILE_GENERIC_WRITE 去掉 FILE_APPEND_DATA（对管道就是 FILE_CREATE_PIPE_INSTANCE）
const CLIENT_ACCESS: u32 = 0x0012_019B;
const MAX_INSTANCES: u32 = 8;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn current_session() -> Option<u32> {
    let mut id = 0;
    // SAFETY: 只写 id
    (unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) } != 0).then_some(id)
}

/// 会话是否锁屏（查不到按没锁处理：宁可不接管）
pub fn session_locked(session: u32) -> bool {
    const WTS_SESSIONSTATE_LOCK: i32 = 0;
    let mut p: *mut u16 = null_mut();
    let mut n = 0u32;
    // SAFETY: 系统分配的缓冲区，长度够才读，读完释放
    unsafe {
        if WTSQuerySessionInformationW(null_mut(), session, WTSSessionInfoEx, &mut p, &mut n) == 0 || p.is_null() {
            return false;
        }
        let locked = n as usize >= std::mem::size_of::<WTSINFOEXW>() && {
            let i = std::ptr::read_unaligned(p as *const WTSINFOEXW);
            i.Level == 1 && i.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK
        };
        WTSFreeMemory(p as *mut c_void);
        locked
    }
}

/// 本进程所在会话是否锁屏（结果缓存 100ms，鼠标移动时不必每次都查）
pub fn locked() -> bool {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    /// 低位 = 是否锁屏，其余 = 查询时刻（毫秒，从 1 起）
    static CACHE: AtomicU64 = AtomicU64::new(0);
    let now = BASE.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let c = CACHE.load(Ordering::Relaxed);
    if c != 0 && now.saturating_sub(c >> 1) < 100 {
        return c & 1 == 1;
    }
    let l = current_session().is_some_and(session_locked);
    CACHE.store(now << 1 | l as u64, Ordering::Relaxed);
    l
}

/// 主程序连接锁屏代理；没装服务 / 没锁屏时管道不存在，立刻返回错误
pub fn connect(hello: Hello) -> Result<File, String> {
    let session = current_session().ok_or("取不到会话编号")?;
    let name = wide(&pipe_name(session));
    // SAFETY: name 以 NUL 结尾；句柄交给 File 管理。只给对端「识别」级别，不让它冒用本用户身份
    let f = unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            CLIENT_ACCESS,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error().to_string());
        }
        File::from_raw_handle(h)
    };
    if !owned_by_system(&f) {
        return Err("管道所有者不是 SYSTEM，拒绝使用".into());
    }
    (&f).write_all(&hello.encode()).map_err(|e| e.to_string())?;
    Ok(f)
}

fn owned_by_system(f: &File) -> bool {
    let mut owner: PSID = null_mut();
    let mut sd = null_mut();
    // SAFETY: owner 指向 sd 内部，用完再释放 sd
    unsafe {
        let r = GetSecurityInfo(
            f.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        );
        let ok = r == 0 && !owner.is_null() && IsWellKnownSid(owner, WinLocalSystemSid) != 0;
        if !sd.is_null() {
            LocalFree(sd);
        }
        ok
    }
}

/// 代理一侧：等一个连接。`first` 要求自己是第一个建这个名字的（名字被占时失败）
pub fn accept(session: u32, user_sid: &str, first: bool) -> Result<File, String> {
    let name = wide(&pipe_name(session));
    let sddl = wide(&format!("O:SYG:SYD:P(A;;GA;;;SY)(A;;0x{CLIENT_ACCESS:x};;;{user_sid})"));
    let mut sd = null_mut();
    // SAFETY: 描述符在建管道期间有效，之后释放；句柄交给 File 管理
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) == 0 {
            return Err(format!("管道权限描述无效：{}", Error::last_os_error()));
        }
        let sa =
            SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let h = CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 },
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_INSTANCES,
            1 << 20,
            1 << 16,
            0,
            &sa,
        );
        let err = Error::last_os_error();
        LocalFree(sd);
        if h == INVALID_HANDLE_VALUE {
            return Err(format!("创建管道失败：{err}"));
        }
        let f = File::from_raw_handle(h);
        if ConnectNamedPipe(h, null_mut()) == 0 {
            const ERROR_PIPE_CONNECTED: i32 = 535;
            let e = Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
                return Err(format!("等待连接失败：{e}"));
            }
        }
        Ok(f)
    }
}

/// 主程序一侧的键鼠通道：锁屏且代理在时把输入交给它
#[derive(Default)]
pub struct InputClient {
    pipe: Option<File>,
    next_try: Option<Instant>,
    /// 从什么时候起锁着屏却连不上代理
    missing_since: Option<Instant>,
}

impl InputClient {
    /// 锁屏后 3 秒还连不上代理：没打开这个功能（或服务没在运行）
    pub fn unavailable(&self) -> bool {
        self.pipe.is_none() && self.missing_since.is_some_and(|t| t.elapsed() > Duration::from_secs(3))
    }

    /// 返回 true = 已交给代理；false = 没锁屏或没有代理，由调用方照常注入
    pub fn send(&mut self, op: Op) -> bool {
        if !locked() {
            self.pipe = None;
            self.next_try = None;
            self.missing_since = None;
            return false;
        }
        if self.pipe.is_none() {
            let now = Instant::now();
            if self.next_try.is_some_and(|t| now < t) {
                return false;
            }
            match connect(Hello::Input) {
                Ok(p) => {
                    log::info!("[lock] 已锁屏，键鼠交给锁屏代理");
                    self.pipe = Some(p);
                    self.missing_since = None;
                }
                Err(_) => {
                    self.next_try = Some(now + Duration::from_millis(300));
                    self.missing_since.get_or_insert(now);
                    return false;
                }
            }
        }
        let ok = self.pipe.as_mut().is_some_and(|p| p.write_all(&op.encode()).is_ok());
        if !ok {
            self.pipe = None;
        }
        ok
    }
}

/// 从代理读一帧 NV12；`Ok(false)` = 画面没变（心跳）
pub fn read_frame(p: &mut File, expect: usize, buf: &mut Vec<u8>) -> Result<bool, String> {
    let mut n = [0u8; 4];
    p.read_exact(&mut n).map_err(|e| e.to_string())?;
    let n = u32::from_le_bytes(n) as usize;
    if n == 0 {
        return Ok(false);
    }
    if n != expect {
        return Err(format!("画面长度不对：{n}，应为 {expect}"));
    }
    buf.resize(n, 0);
    p.read_exact(buf).map_err(|e| e.to_string())?;
    Ok(true)
}

/// 代理写一帧；空切片 = 心跳
pub fn write_frame(p: &mut File, data: &[u8]) -> std::io::Result<()> {
    p.write_all(&(data.len() as u32).to_le_bytes())?;
    p.write_all(data)
}
