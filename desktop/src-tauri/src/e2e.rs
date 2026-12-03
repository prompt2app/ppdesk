//! 互通测试钩子（SPEC-RS §12.2）：只在 `dev-flags` 构建且设置了 `PPDESK_E2E_DIR` 时启用，正式安装包里 [`dir`] 恒为 None。
//!
//! - `<dir>/cmd.jsonl`：测试脚本追加 `{"id":1,"window":"main"|"viewer"|<label>,"js":"<async 函数体>"}`，
//!   这里每 100ms 读一次新行，在对应窗口里执行（`"viewer"` 指最近打开的控制端窗口；带 `"focus":true` 时先把窗口提到前台），
//!   结果经 `e2e_result` 命令追加到 `<dir>/result.jsonl`：`{"id":1,"ok":true,"value":...}` / `{"id":1,"ok":false,"error":"..."}`。
//! - `{"id":2,"blockMainMs":3000}`：让主线程（窗口和事件循环所在的 UI 线程）卡住这么久，模拟远程拖被控端自己窗口标题栏时的模态循环，
//!   验证注入、光标、心跳不依赖主线程（test/e2e/input-block.mjs 的 Rust 版，desktop/tests/robustness.mjs）。
//! - `{"id":3,"window":"viewer","resize":[900,600]}`：把窗口改成这个逻辑尺寸。
//! - `{"id":5,"window":"viewer","onTop":true,"position":[x,y]}`：窗口置顶（不抢焦点）并移到这个逻辑位置
//!   （延迟测量 desktop/tests/latency-rs.mjs：用户在用电脑时测试窗口被别的窗口盖住，Metal 不上屏、rAF 暂停）。
//! - `{"id":4,"window":"viewer","screenPixels":[[x,y],...]}`：读屏幕上该窗口客户区这些点（物理像素）的颜色 `[[r,g,b],...]`
//!   （Windows；读的是合成后的屏幕，用来验证原生画面层确实透过透明 WebView2 显示出来）。
//! - 剪贴板打桩：读 `<dir>/clipboard.txt`（不存在为空），写追加到 `<dir>/clipboard-writes.jsonl`，
//!   测试不碰用户真实的系统剪贴板。
//! - AppState 变化时写 `<dir>/state.json`（在 ppdesk-core 的运行时里）。

use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};

pub fn dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(crate::devflags::e2e_dir).as_ref()
}

fn append_line(name: &str, v: &Value) {
    let Some(d) = dir() else { return };
    let r = std::fs::OpenOptions::new().create(true).append(true).open(d.join(name)).and_then(|mut f| writeln!(f, "{v}"));
    if let Err(e) = r {
        log::warn!("[e2e] 写 {name} 失败 {e}");
    }
}

/// 剪贴板打桩：E2E 模式下返回 Some（读到的内容）
pub fn clipboard_read() -> Option<String> {
    let d = dir()?;
    Some(std::fs::read_to_string(d.join("clipboard.txt")).unwrap_or_default())
}

/// 剪贴板打桩：E2E 模式下记录写入并返回 true
pub fn clipboard_write(text: &str) -> bool {
    if dir().is_none() {
        return false;
    }
    append_line("clipboard-writes.jsonl", &json!(text));
    true
}

#[tauri::command]
pub fn e2e_result(r: Option<Value>) -> Result<(), String> {
    if dir().is_none() {
        return Err("禁止访问".into());
    }
    append_line("result.jsonl", &r.unwrap_or(Value::Null));
    Ok(())
}

/// 启动命令轮询线程（非 E2E 模式什么都不做）
pub fn start(app: AppHandle) {
    let Some(d) = dir() else { return };
    let cmd_file = d.join("cmd.jsonl");
    std::thread::spawn(move || {
        let mut offset = 0u64;
        let mut buf = String::new();
        // 控制端窗口按出现顺序记下来，"viewer" 取最新的那个
        let mut viewers: Vec<String> = vec![];
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let mut labels: Vec<String> = app.webview_windows().into_keys().filter(|l| l.starts_with("viewer-")).collect();
            labels.sort();
            viewers.retain(|l| labels.contains(l));
            for l in labels {
                if !viewers.contains(&l) {
                    viewers.push(l);
                }
            }
            let Ok(mut f) = std::fs::File::open(&cmd_file) else { continue };
            if f.seek(SeekFrom::Start(offset)).is_err() {
                continue;
            }
            let mut chunk = String::new();
            if f.read_to_string(&mut chunk).is_err() {
                continue;
            }
            offset += chunk.len() as u64;
            buf.push_str(&chunk);
            while let Some(pos) = buf.find('\n') {
                let line: String = buf.drain(..=pos).collect();
                let Ok(cmd) = serde_json::from_str::<Value>(line.trim()) else { continue };
                run(&app, &cmd, &viewers);
            }
        }
    });
}

fn run(app: &AppHandle, cmd: &Value, viewers: &[String]) {
    let id = cmd["id"].clone();
    if let Some(ms) = cmd["blockMainMs"].as_u64() {
        let ms = ms.min(10_000);
        let r = app.run_on_main_thread(move || {
            log::info!("[e2e] 主线程阻塞 {ms}ms 开始");
            std::thread::sleep(std::time::Duration::from_millis(ms));
            log::info!("[e2e] 主线程阻塞结束");
        });
        append_line("result.jsonl", &json!({"id": id, "ok": r.is_ok(), "value": ms}));
        return;
    }
    let target = cmd["window"].as_str().unwrap_or("main");
    let label = if target == "viewer" { viewers.last().cloned() } else { Some(target.to_string()) };
    let Some(w) = label.and_then(|l| app.get_webview_window(&l)) else {
        append_line("result.jsonl", &json!({"id": id, "ok": false, "error": format!("窗口不存在：{target}")}));
        return;
    };
    if let Some([w_, h_]) = cmd["resize"].as_array().map(|a| [a.first().and_then(Value::as_f64), a.get(1).and_then(Value::as_f64)]) {
        // 改窗口大小（与用户拖窗口边一样走系统的 resize），验证原生画面层跟着页面布局走
        if let (Some(cw), Some(ch)) = (w_, h_) {
            let r = w.set_size(tauri::LogicalSize::new(cw, ch));
            append_line("result.jsonl", &json!({"id": id, "ok": r.is_ok(), "value": [cw, ch]}));
            return;
        }
    }
    if let Some(on) = cmd["onTop"].as_bool() {
        // 所有桌面（Space）都显示：用户在别的桌面 / 全屏应用里时窗口也可见，不必激活本程序
        let mut ok = w.set_visible_on_all_workspaces(on).is_ok() && w.set_always_on_top(on).is_ok() && w.show().is_ok();
        // mac：再加上全屏应用之上也可见（FullScreenAuxiliary）、状态栏层级、不激活本程序地放到最前
        #[cfg(target_os = "macos")]
        if let Ok(nw) = w.ns_window() {
            let nw = nw as usize;
            let _ = w.run_on_main_thread(move || unsafe { ppdesk_viewer::mac::float_window(nw as *mut std::ffi::c_void, on) });
        }
        if let Some([x, y]) = cmd["position"].as_array().map(|a| [a.first().and_then(Value::as_f64), a.get(1).and_then(Value::as_f64)]) {
            if let (Some(x), Some(y)) = (x, y) {
                ok &= w.set_position(tauri::LogicalPosition::new(x, y)).is_ok();
            }
        }
        append_line("result.jsonl", &json!({"id": id, "ok": ok, "value": on}));
        return;
    }
    if let Some(pts) = cmd["screenPixels"].as_array() {
        let r = screen_pixels(&w, pts);
        append_line(
            "result.jsonl",
            &match r {
                Ok(v) => json!({"id": id, "ok": true, "value": v}),
                Err(e) => json!({"id": id, "ok": false, "error": e}),
            },
        );
        return;
    }
    if cmd["focus"] == json!(true) {
        // WKWebView 窗口被遮挡时 requestAnimationFrame 会暂停（viewer 的鼠标移动、滚轮靠它合并发送），测试前先把窗口提到前台
        let _ = w.show();
        let _ = w.set_focus();
    }
    let js = cmd["js"].as_str().unwrap_or("");
    let script = format!(
        "(async()=>{{let r;try{{const v=await(async()=>{{{js}\n}})();r={{id:{id},ok:true,value:v===undefined?null:v}};}}catch(e){{r={{id:{id},ok:false,error:String(e&&e.stack||e)}};}}window.__TAURI__.core.invoke('e2e_result',{{r}});}})();"
    );
    if let Err(e) = w.eval(&script) {
        append_line("result.jsonl", &json!({"id": id, "ok": false, "error": format!("eval 失败：{e}")}));
    }
}

#[cfg(windows)]
fn screen_pixels(w: &tauri::WebviewWindow, pts: &[Value]) -> Result<Value, String> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
    };
    let hwnd = HWND(w.hwnd().map_err(|e| e.to_string())?.0);
    let mut origin = POINT::default();
    // SAFETY: hwnd 是本进程的窗口
    if !unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool() {
        return Err("ClientToScreen 失败".into());
    }
    let xy: Vec<(i32, i32)> = pts
        .iter()
        .map(|p| {
            let x = p.get(0).and_then(Value::as_f64).unwrap_or(-1.0).round() as i32 + origin.x;
            let y = p.get(1).and_then(Value::as_f64).unwrap_or(-1.0).round() as i32 + origin.y;
            (x, y)
        })
        .collect();
    if xy.is_empty() {
        return Ok(json!([]));
    }
    // 一次 BitBlt 抓下所有点的外接矩形（逐点 GetPixel 在 DWM 下每次都要回读，几十个点会跨好几帧）
    let (x0, y0) = (xy.iter().map(|p| p.0).min().unwrap_or(0), xy.iter().map(|p| p.1).min().unwrap_or(0));
    let (x1, y1) = (xy.iter().map(|p| p.0).max().unwrap_or(0), xy.iter().map(|p| p.1).max().unwrap_or(0));
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    if bw <= 0 || bh <= 0 || bw > 8192 || bh > 8192 {
        return Err(format!("取样范围不对：{bw}×{bh}"));
    }
    let mut buf = vec![0u8; (bw * bh * 4) as usize];
    // SAFETY: 屏幕 DC、内存 DC、位图都在本函数内创建并释放；GetDIBits 写入大小与 bw×bh×4 一致的缓冲
    let ok = unsafe {
        let sdc = GetDC(None);
        let mdc = CreateCompatibleDC(Some(sdc));
        let bmp = CreateCompatibleBitmap(sdc, bw, bh);
        let old = SelectObject(mdc, bmp.into());
        let blt = BitBlt(mdc, 0, 0, bw, bh, Some(sdc), x0, y0, SRCCOPY | CAPTUREBLT).is_ok();
        SelectObject(mdc, old);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bw,
                biHeight: -bh, // 自上而下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = GetDIBits(mdc, bmp, 0, bh as u32, Some(buf.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mdc);
        ReleaseDC(None, sdc);
        blt && rows == bh
    };
    if !ok {
        return Err("抓屏（BitBlt / GetDIBits）失败".into());
    }
    let out: Vec<Value> = xy
        .iter()
        .map(|&(x, y)| {
            let i = (((y - y0) * bw + (x - x0)) * 4) as usize;
            json!([buf[i + 2], buf[i + 1], buf[i]]) // BGRA → RGB
        })
        .collect();
    Ok(Value::Array(out))
}

#[cfg(not(windows))]
fn screen_pixels(_w: &tauri::WebviewWindow, _pts: &[Value]) -> Result<Value, String> {
    Err("screenPixels 只在 Windows 上实现".into())
}
