//! 「锁屏后也能远程控制」（Windows）：安装 / 卸载、SYSTEM 服务、锁屏代理。协议和安全边界见 ppdesk-lock。
//!
//! - `--lock-install` / `--lock-uninstall`：由设置页经 UAC 以管理员身份启动一次。把本程序复制到
//!   `%ProgramFiles%\PPDesk Lock`（普通用户改不了；主程序装在用户目录里，不能直接让 SYSTEM 去运行），再注册服务。
//! - `--lock-service`：服务。每 300ms 看一次各会话，锁屏的会话里启动代理，解锁就结束它。
//! - `--lock-agent`：代理，以 SYSTEM 身份跑在锁屏会话里，跟随当前输入桌面抓屏、注入。

use ppdesk_core::i18n::pick;
use ppdesk_lock::{wide, Hello, Op, HELLO_LEN, OP_LEN, PROTO};
use std::collections::HashMap;
use std::ffi::{c_void, OsString};
use std::io::{Error, Read};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::RemoteDesktop::*;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::StationsAndDesktops::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};

const SERVICE: &str = "PPDeskLock";
const DIR: &str = "PPDesk Lock";
const EXE: &str = "PPDeskLock.exe";
const KEY: &str = r"SOFTWARE\prompt2app\PPDeskLock";
const POLICY_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
/// 1 = 允许服务发 Ctrl+Alt+Del（SendSAS）
const POLICY: &str = "SoftwareSASGeneration";
/// 代理请服务发 Ctrl+Alt+Del 的事件；默认权限只有 SYSTEM 和管理员能打开
const SAS_EVENT: &str = r"Global\PPDeskLockSas";

pub fn dispatch(args: &[OsString]) -> Option<i32> {
    let r = match args.get(1)?.to_str()? {
        "--lock-install" => install(),
        "--lock-uninstall" => uninstall(),
        "--lock-service" => service_main(),
        "--lock-agent" => agent_main(args.get(2)?.to_str()?.parse().ok()?),
        _ => return None,
    };
    Some(match r {
        Ok(()) => 0,
        Err(e) => {
            // 服务 / 管理员进程没有界面，把原因留在 HKLM 下供排查
            let _ = reg_set_str(KEY, "LastError", &e);
            1
        }
    })
}

// ------------------------------------------------------------------ 设置页

pub fn status() -> &'static str {
    match service_state() {
        None => "missing",
        Some(_) if reg_dword(KEY, "Proto") != Some(PROTO) => "outdated",
        Some(SERVICE_RUNNING) => "running",
        Some(_) => "stopped",
    }
}

pub fn change(action: &str) -> Result<(), String> {
    let arg = match action {
        "install" => "--lock-install",
        "uninstall" => "--lock-uninstall",
        _ => return Err(pick("操作无效", "Invalid operation").into()),
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if crate::windows_ssh::native::elevated_path(&exe, arg)? != 0 {
        let why = reg_str(KEY, "LastError").unwrap_or_default();
        return Err(format!("{}{why}", pick("操作失败：", "The operation failed: ")));
    }
    log::info!("[lock] {action} 完成，状态 {}", status());
    Ok(())
}

// ------------------------------------------------------------------ 注册表

fn reg_dword(key: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    // SAFETY: 只读一个 DWORD
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut v as *mut u32 as *mut c_void,
            &mut n,
        )
    };
    (r == 0).then_some(v)
}

fn reg_str(key: &str, name: &str) -> Option<String> {
    let mut b = [0u16; 512];
    let mut n = std::mem::size_of_val(&b) as u32;
    // SAFETY: 缓冲区大小已给出，RegGetValueW 保证以 NUL 结尾
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            b.as_mut_ptr() as *mut c_void,
            &mut n,
        )
    };
    (r == 0).then(|| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(0)]))
}

fn reg_write(key: &str, name: &str, typ: u32, data: &[u8]) -> Result<(), String> {
    // SAFETY: data 在调用期间有效
    let r = unsafe {
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, wide(key).as_ptr(), wide(name).as_ptr(), typ, data.as_ptr() as *const c_void, data.len() as u32)
    };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("写注册表 {name} 失败：{}", Error::from_raw_os_error(r as i32)))
    }
}

fn reg_set_dword(key: &str, name: &str, v: u32) -> Result<(), String> {
    reg_write(key, name, REG_DWORD, &v.to_le_bytes())
}

fn reg_set_str(key: &str, name: &str, v: &str) -> Result<(), String> {
    let v: String = v.chars().take(200).collect();
    reg_write(key, name, REG_SZ, &wide(&v).iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>())
}

fn reg_delete_value(key: &str, name: &str) {
    // SAFETY: 名字以 NUL 结尾
    unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, wide(key).as_ptr(), wide(name).as_ptr()) };
}

// ------------------------------------------------------------------ 安装 / 卸载（管理员）

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: 由 OpenSCManagerW / OpenServiceW / CreateServiceW 得到的有效句柄
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager(access: u32) -> Result<Sc, String> {
    // SAFETY: 本机服务管理器
    let h = unsafe { OpenSCManagerW(null(), null(), access) };
    if h.is_null() {
        return Err(format!("打开服务管理器失败：{}", Error::last_os_error()));
    }
    Ok(Sc(h))
}

fn open_service(m: &Sc, access: u32) -> Option<Sc> {
    // SAFETY: m 有效
    let h = unsafe { OpenServiceW(m.0, wide(SERVICE).as_ptr(), access) };
    (!h.is_null()).then_some(Sc(h))
}

fn query(s: &Sc) -> u32 {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: 句柄有查询权限
    unsafe { QueryServiceStatus(s.0, &mut st) };
    st.dwCurrentState
}

fn service_state() -> Option<u32> {
    let m = manager(SC_MANAGER_CONNECT).ok()?;
    open_service(&m, SERVICE_QUERY_STATUS).map(|s| query(&s))
}

fn wait_state(s: &Sc, want: u32) -> bool {
    for _ in 0..60 {
        if query(s) == want {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

fn stop_service(s: &Sc) -> Result<(), String> {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: 句柄有停止权限；没在运行时返回错误，忽略
    unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut st) };
    if wait_state(s, SERVICE_STOPPED) {
        Ok(())
    } else {
        Err("旧的锁屏服务停不下来，请重启电脑后再试".into())
    }
}

/// `%ProgramFiles%\PPDesk Lock`。用系统接口取，不看环境变量（环境变量用户能改）
fn install_dir() -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    let mut p = null_mut();
    // SAFETY: 成功时返回以 NUL 结尾的字符串，用完释放
    unsafe {
        let r = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &mut p);
        let s = (r == 0 && !p.is_null()).then(|| {
            let n = (0..).take_while(|i| *p.add(*i) != 0).count();
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(p, n)))
        });
        CoTaskMemFree(p as *const c_void);
        s.map(|d| d.join(DIR)).ok_or_else(|| "找不到 Program Files 目录".into())
    }
}

fn install() -> Result<(), String> {
    let m = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let access = SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP | SERVICE_CHANGE_CONFIG;
    let old = open_service(&m, access);
    if let Some(s) = &old {
        stop_service(s)?;
    }
    let dir = install_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    let exe = dir.join(EXE);
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    // 服务刚停时旧文件可能还占用着
    let mut r = Ok(0);
    for _ in 0..20 {
        r = std::fs::copy(&me, &exe);
        if r.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    r.map_err(|e| format!("复制到 {} 失败：{e}", exe.display()))?;
    // 路径含空格，必须带引号
    let cmd = wide(&format!("\"{}\" --lock-service", exe.display()));
    let s = match old {
        Some(s) => {
            // SAFETY: 字符串以 NUL 结尾；其余参数保持不变
            let ok = unsafe {
                ChangeServiceConfigW(
                    s.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    cmd.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    null(),
                )
            };
            if ok == 0 {
                return Err(format!("更新服务失败：{}", Error::last_os_error()));
            }
            s
        }
        None => {
            // SAFETY: 字符串以 NUL 结尾；账户为空 = LocalSystem
            let h = unsafe {
                CreateServiceW(
                    m.0,
                    wide(SERVICE).as_ptr(),
                    w!("PPDesk PP远程 锁屏控制"),
                    access,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    cmd.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(),
                    null(),
                )
            };
            if h.is_null() {
                return Err(format!("创建服务失败：{}", Error::last_os_error()));
            }
            Sc(h)
        }
    };
    // 允许服务发 Ctrl+Alt+Del（有的电脑锁屏后要先按它）。只在原来不允许时改，并记下来，卸载时还原
    let old_policy = reg_dword(POLICY_KEY, POLICY);
    if !matches!(old_policy, Some(1 | 3)) {
        if let Some(v) = old_policy {
            reg_set_dword(KEY, "OldPolicy", v)?;
        }
        reg_set_dword(KEY, "PolicyChanged", 1)?;
        reg_set_dword(POLICY_KEY, POLICY, 1)?;
    }
    // SAFETY: 句柄有启动权限
    if unsafe { StartServiceW(s.0, 0, null()) } == 0 {
        return Err(format!("启动服务失败：{}", Error::last_os_error()));
    }
    if !wait_state(&s, SERVICE_RUNNING) {
        return Err("锁屏服务没有正常运行".into());
    }
    reg_set_dword(KEY, "Proto", PROTO)
}

fn uninstall() -> Result<(), String> {
    let m = manager(SC_MANAGER_CONNECT)?;
    // SERVICE_ALL_ACCESS 里只要这几项；DELETE = 0x10000
    if let Some(s) = open_service(&m, SERVICE_QUERY_STATUS | SERVICE_STOP | 0x0001_0000) {
        stop_service(&s)?;
        // SAFETY: 句柄有删除权限
        if unsafe { DeleteService(s.0) } == 0 {
            return Err(format!("删除服务失败：{}", Error::last_os_error()));
        }
    }
    if reg_dword(KEY, "PolicyChanged") == Some(1) {
        match reg_dword(KEY, "OldPolicy") {
            Some(v) => reg_set_dword(POLICY_KEY, POLICY, v)?,
            None => reg_delete_value(POLICY_KEY, POLICY),
        }
    }
    // SAFETY: 只删本功能自己的键
    unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, wide(KEY).as_ptr()) };
    let dir = install_dir()?;
    for _ in 0..20 {
        let r = std::fs::remove_file(dir.join(EXE));
        if r.is_ok() || r.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            // 只删空目录
            let _ = std::fs::remove_dir(&dir);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(format!("服务已删除，但 {} 还在使用中，重启电脑后可手动删除", dir.display()))
}

// ------------------------------------------------------------------ 服务（SYSTEM，会话 0）

static STOP: AtomicBool = AtomicBool::new(false);
static STATUS: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

fn report(state: u32) {
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        ..Default::default()
    };
    // SAFETY: 句柄由 RegisterServiceCtrlHandlerW 返回，服务期间一直有效
    unsafe { SetServiceStatus(STATUS.load(Ordering::SeqCst), &st) };
}

unsafe extern "system" fn on_control(ctrl: u32) {
    if ctrl == SERVICE_CONTROL_STOP || ctrl == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::SeqCst);
    }
}

unsafe extern "system" fn service_entry(_argc: u32, _argv: *mut *mut u16) {
    // SAFETY: 在服务主线程里注册控制函数
    let h = unsafe { RegisterServiceCtrlHandlerW(wide(SERVICE).as_ptr(), Some(on_control)) };
    if h.is_null() {
        return;
    }
    STATUS.store(h, Ordering::SeqCst);
    report(SERVICE_RUNNING);
    if let Err(e) = std::panic::catch_unwind(service_loop).unwrap_or_else(|_| Err("服务内部错误".into())) {
        let _ = reg_set_str(KEY, "LastError", &e);
    }
    report(SERVICE_STOPPED);
}

fn service_main() -> Result<(), String> {
    let mut name = wide(SERVICE);
    let table =
        [SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_entry) }, SERVICE_TABLE_ENTRYW::default()];
    // SAFETY: 表以空项结尾；服务停止后才返回
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(format!("只能由系统服务管理器启动：{}", Error::last_os_error()));
    }
    Ok(())
}

/// 自动关闭的句柄
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: 有效句柄，只关一次
        unsafe { CloseHandle(self.0) };
    }
}

fn service_loop() -> Result<(), String> {
    // SAFETY: 标准作业对象 / 事件调用。作业关闭时系统结束里面的代理，服务被强制结束也不会留下代理
    let (job, sas) = unsafe {
        let job = Handle(CreateJobObjectW(null(), null()));
        let mut li = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        li.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &li as *const _ as *const c_void,
            std::mem::size_of_val(&li) as u32,
        );
        if job.0.is_null() || ok == 0 {
            return Err(format!("创建作业对象失败：{}", Error::last_os_error()));
        }
        let sas = CreateEventW(null(), 0, 0, wide(SAS_EVENT).as_ptr());
        if sas.is_null() {
            return Err(format!("创建事件失败：{}", Error::last_os_error()));
        }
        (job, Handle(sas))
    };
    let mut agents: HashMap<u32, (Handle, Instant)> = HashMap::new();
    while !STOP.load(Ordering::SeqCst) {
        let locked: Vec<u32> = active_sessions().into_iter().filter(|s| ppdesk_lock::session_locked(*s)).collect();
        agents.retain(|s, (p, started)| {
            // SAFETY: 进程句柄有效
            let alive = unsafe { WaitForSingleObject(p.0, 0) } == WAIT_TIMEOUT;
            if alive && !locked.contains(s) {
                // SAFETY: 同上。代理自己也会退出，这里兜底
                unsafe { TerminateProcess(p.0, 0) };
                return false;
            }
            // 起不来的代理每 3 秒才重试一次
            alive || (locked.contains(s) && started.elapsed() < Duration::from_secs(3))
        });
        for s in locked {
            if let std::collections::hash_map::Entry::Vacant(v) = agents.entry(s) {
                match spawn_agent(s, &job) {
                    Ok(p) => {
                        v.insert((p, Instant::now()));
                    }
                    Err(e) => {
                        let _ = reg_set_str(KEY, "LastError", &e);
                    }
                }
            }
        }
        // SAFETY: 事件句柄有效
        if unsafe { WaitForSingleObject(sas.0, 300) } == WAIT_OBJECT_0 && !agents.is_empty() {
            send_sas();
        }
    }
    Ok(())
}

fn active_sessions() -> Vec<u32> {
    let mut p: *mut WTS_SESSION_INFOW = null_mut();
    let mut n = 0;
    // SAFETY: 系统分配的数组，读完释放
    unsafe {
        if WTSEnumerateSessionsW(null_mut(), 0, 1, &mut p, &mut n) == 0 || p.is_null() {
            return vec![];
        }
        let v = std::slice::from_raw_parts(p, n as usize).iter().filter(|s| s.State == WTSActive && s.SessionId != 0);
        let v = v.map(|s| s.SessionId).collect();
        WTSFreeMemory(p as *mut c_void);
        v
    }
}

/// 复制自己的 SYSTEM 令牌、改到目标会话，在那个会话的 Winlogon 桌面上启动代理
fn spawn_agent(session: u32, job: &Handle) -> Result<Handle, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let err = |what: &str| format!("{what}失败：{}", Error::last_os_error());
    // SAFETY: 标准令牌 / 进程调用，返回值都检查，句柄都由 Handle 关闭
    unsafe {
        let mut t = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut t) == 0 {
            return Err(err("打开令牌"));
        }
        let t = Handle(t);
        let mut d = null_mut();
        if DuplicateTokenEx(t.0, TOKEN_ALL_ACCESS, null(), SecurityIdentification, TokenPrimary, &mut d) == 0 {
            return Err(err("复制令牌"));
        }
        let d = Handle(d);
        if SetTokenInformation(d.0, TokenSessionId, &session as *const u32 as *const c_void, 4) == 0 {
            return Err(err("设置令牌会话"));
        }
        let app = wide(&exe.to_string_lossy());
        let mut cmd = wide(&format!("\"{}\" --lock-agent {session}", exe.display()));
        let mut desktop = wide(r"winsta0\Winlogon");
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: desktop.as_mut_ptr(), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        // 先挂起，放进作业后再运行
        if CreateProcessAsUserW(
            d.0,
            app.as_ptr(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            null(),
            null(),
            &si,
            &mut pi,
        ) == 0
        {
            return Err(err("启动锁屏代理"));
        }
        let (p, th) = (Handle(pi.hProcess), Handle(pi.hThread));
        if AssignProcessToJobObject(job.0, p.0) == 0 {
            let e = err("锁屏代理加入作业");
            TerminateProcess(p.0, 1);
            return Err(e);
        }
        ResumeThread(th.0);
        Ok(p)
    }
}

fn send_sas() {
    // SAFETY: 只从系统目录加载 sas.dll；SendSAS(BOOL AsUser) 无返回值
    unsafe {
        let m = LoadLibraryExW(w!("sas.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if m.is_null() {
            return;
        }
        if let Some(f) = GetProcAddress(m, c"SendSAS".as_ptr() as *const u8) {
            let f: unsafe extern "system" fn(i32) = std::mem::transmute(f);
            f(0);
        }
        FreeLibrary(m);
    }
}

// ------------------------------------------------------------------ 锁屏代理（SYSTEM，锁屏会话）

fn agent_main(session: u32) -> Result<(), String> {
    if ppdesk_lock::current_session() != Some(session) {
        return Err("锁屏代理不在目标会话里".into());
    }
    // SAFETY: 进程启动后立刻设置，之后坐标都是物理像素
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let sid = session_user_sid(session)?;
    std::thread::spawn(move || {
        let mut first = true;
        loop {
            match ppdesk_lock::accept(session, &sid, first) {
                Ok(p) => {
                    std::thread::spawn(move || serve(p, session));
                }
                Err(e) if first => {
                    let _ = reg_set_str(KEY, "LastError", &e);
                    std::process::exit(1);
                }
                // 实例数满了：等有连接断开
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
            first = false;
        }
    });
    while ppdesk_lock::session_locked(session) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// 会话登录用户的 SID 字符串（管道只给它开权限）
fn session_user_sid(session: u32) -> Result<String, String> {
    // SAFETY: 令牌信息缓冲区按 8 字节对齐、长度传给系统；SID 指向缓冲区内部
    unsafe {
        let mut t = null_mut();
        if WTSQueryUserToken(session, &mut t) == 0 {
            return Err(format!("取登录用户失败：{}", Error::last_os_error()));
        }
        let t = Handle(t);
        let mut b = [0u64; 32];
        let mut n = 0;
        if GetTokenInformation(t.0, TokenUser, b.as_mut_ptr() as *mut c_void, std::mem::size_of_val(&b) as u32, &mut n) == 0 {
            return Err(format!("读用户 SID 失败：{}", Error::last_os_error()));
        }
        let mut s = null_mut();
        if ConvertSidToStringSidW((*(b.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s) == 0 {
            return Err(format!("转换用户 SID 失败：{}", Error::last_os_error()));
        }
        let len = (0..).take_while(|i| *s.add(*i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        LocalFree(s as *mut c_void);
        Ok(out)
    }
}

/// 让当前线程跟随输入桌面（锁屏封面、密码页可能在不同桌面上）
#[derive(Default)]
struct InputDesktop {
    cur: Option<(HDESK, Vec<u16>)>,
}

impl InputDesktop {
    fn follow(&mut self) -> bool {
        // SAFETY: 句柄成对关闭；SetThreadDesktop 成功后才关旧桌面
        unsafe {
            let d = OpenInputDesktop(0, 0, GENERIC_ALL);
            if d.is_null() {
                return self.cur.is_some();
            }
            let mut name = vec![0u16; 64];
            let mut n = 0;
            GetUserObjectInformationW(d as HANDLE, UOI_NAME, name.as_mut_ptr() as *mut c_void, 128, &mut n);
            if self.cur.as_ref().is_some_and(|c| c.1 == name) {
                CloseDesktop(d);
                return true;
            }
            if SetThreadDesktop(d) == 0 {
                CloseDesktop(d);
                return false;
            }
            if let Some((old, _)) = self.cur.replace((d, name)) {
                CloseDesktop(old);
            }
            true
        }
    }
}

fn serve(mut p: std::fs::File, session: u32) {
    let mut h = [0u8; HELLO_LEN];
    if p.read_exact(&mut h).is_err() {
        return;
    }
    match Hello::decode(&h) {
        Some(Hello::Input) => serve_input(p, session),
        Some(Hello::Video { x, y, w, h, out_w, out_h }) => {
            let mut g = ppdesk_media::win::dxgi::GdiGrabber::new(x, y, w, h, (out_w, out_h));
            let mut desk = InputDesktop::default();
            while ppdesk_lock::session_locked(session) {
                let t = Instant::now();
                let frame = if desk.follow() { g.grab().ok().flatten() } else { None };
                if ppdesk_lock::write_frame(&mut p, frame.as_deref().unwrap_or_default()).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(80).saturating_sub(t.elapsed()));
            }
        }
        None => {}
    }
}

fn serve_input(mut p: std::fs::File, session: u32) {
    let mut desk = InputDesktop::default();
    let mut inj = ppdesk_input::RawInjector::default();
    // 按着没松的键：连接断开时松开，免得卡住
    let mut held: Vec<Op> = vec![];
    let mut b = [0u8; OP_LEN];
    while p.read_exact(&mut b).is_ok() {
        let Some(op) = Op::decode(&b) else { break };
        // 每个事件都再查一次：一解锁就不再注入（见 ppdesk-lock 的安全边界）
        if !ppdesk_lock::session_locked(session) {
            break;
        }
        if op == Op::Sas {
            signal_sas();
            continue;
        }
        if !desk.follow() {
            continue;
        }
        match op {
            Op::Key { vk, ext, down } => {
                let up = Op::Key { vk, ext, down: false };
                held.retain(|h| *h != up);
                if down {
                    held.push(up);
                }
            }
            Op::Button { b, down } => {
                let up = Op::Button { b, down: false };
                held.retain(|h| *h != up);
                if down {
                    held.push(up);
                }
            }
            _ => {}
        }
        inj.inject(op);
    }
    for op in held {
        inj.inject(op);
    }
}

fn signal_sas() {
    // SAFETY: 事件由服务创建，打开后只置位
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, wide(SAS_EVENT).as_ptr());
        if !h.is_null() {
            SetEvent(h);
            CloseHandle(h);
        }
    }
}
