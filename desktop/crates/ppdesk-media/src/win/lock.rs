//! 锁屏期间的画面（见 ppdesk-lock）：普通抓屏外面包一层，会话锁屏且锁屏代理在时改用代理给的画面，解锁后切回来。
//! 没装锁屏服务时管道连不上，行为与原来完全相同。

use crate::{scaled_size, CaptureParams, CaptureStream, DisplayInfo, Frame, FrameData, FrameSink};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(200);

pub struct LockAware {
    /// 普通抓屏；锁屏时开始的会话可能一开始建不起来，解锁后再建
    inner: Arc<Mutex<Option<Box<dyn CaptureStream>>>>,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    size: (u32, u32),
    failed: Arc<Mutex<Option<String>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl CaptureStream for LockAware {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn ended(&self) -> Option<String> {
        lock(&self.inner).as_ref().and_then(|c| c.ended())
    }

    fn failed(&self) -> Option<String> {
        lock(&self.failed).clone().or_else(|| lock(&self.inner).as_ref().and_then(|c| c.failed()))
    }

    fn path(&self) -> String {
        if self.active.load(Ordering::SeqCst) {
            return "锁屏代理".into();
        }
        lock(&self.inner).as_ref().map(|c| c.path()).unwrap_or_default()
    }
}

impl Drop for LockAware {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(display: &DisplayInfo, params: CaptureParams, sink: FrameSink) -> Result<Box<dyn CaptureStream>, String> {
    let size = scaled_size(display.width, display.height, params.max_width);
    let active = Arc::new(AtomicBool::new(false));
    // 普通抓屏的最后一帧：解锁后画面若没再变化，普通抓屏不会出新帧，要靠它把锁屏画面换下来
    let last: Arc<Mutex<Option<Frame>>> = Arc::default();
    let gated: FrameSink = {
        let (active, last, sink) = (active.clone(), last.clone(), sink.clone());
        Arc::new(move |f: Frame| {
            *lock(&last) = Some(f.clone());
            if !active.load(Ordering::SeqCst) {
                sink(f);
            }
        })
    };
    let hello = ppdesk_lock::Hello::Video {
        x: display.bounds.x as i32,
        y: display.bounds.y as i32,
        w: display.width,
        h: display.height,
        out_w: size.0,
        out_h: size.1,
    };
    let first = match super::dxgi::start(display, params, gated.clone()) {
        Ok(c) => Some(c),
        // 锁屏时普通抓屏建不起来是正常的：代理在就先用代理
        Err(e) if ppdesk_lock::locked() && ppdesk_lock::connect(hello).is_ok() => {
            log::info!("[capture] 对方已锁屏，普通抓屏暂不可用（{e}），先用锁屏代理");
            None
        }
        Err(e) => return Err(e),
    };
    let inner = Arc::new(Mutex::new(first));
    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(Mutex::new(None));
    let thread = {
        let (inner, stop, active, failed, d) = (inner.clone(), stop.clone(), active.clone(), failed.clone(), display.clone());
        std::thread::Builder::new()
            .name("ppdesk-lockcap".into())
            .spawn(move || {
                let r = crate::catch_panic("锁屏画面线程", || {
                    let mut misses = 0;
                    while !stop.load(Ordering::SeqCst) {
                        if ppdesk_lock::locked() {
                            if let Ok(mut p) = ppdesk_lock::connect(hello) {
                                log::info!("[capture] 已锁屏，画面改用锁屏代理");
                                if let Err(e) = pump(&mut p, size, &stop, &active, &sink) {
                                    log::info!("[capture] 锁屏代理画面结束：{e}");
                                }
                                active.store(false, Ordering::SeqCst);
                                if let Some(mut f) = lock(&last).clone() {
                                    f.ts = Instant::now();
                                    sink(f);
                                }
                            }
                        } else if lock(&inner).is_none() {
                            match super::dxgi::start(&d, params, gated.clone()) {
                                Ok(c) => *lock(&inner) = Some(c),
                                Err(e) => {
                                    misses += 1;
                                    if misses > 25 {
                                        *lock(&failed) = Some(format!("解锁后仍无法抓屏：{e}"));
                                        return;
                                    }
                                }
                            }
                        }
                        std::thread::sleep(POLL);
                    }
                });
                if let Err(e) = r {
                    active.store(false, Ordering::SeqCst);
                    log::warn!("[capture] 锁屏画面不可用（{e}），普通抓屏不受影响");
                }
            })
            .map_err(|e| format!("启动锁屏画面线程失败：{e}"))?
    };
    Ok(Box::new(LockAware { inner, stop, active, thread: Some(thread), size, failed }))
}

/// 一直读到解锁（代理退出，管道断开）或停止；代理至少每 100ms 发一次心跳，不会长时间卡在读上
fn pump(p: &mut std::fs::File, size: (u32, u32), stop: &AtomicBool, active: &AtomicBool, sink: &FrameSink) -> Result<(), String> {
    let expect = size.0 as usize * size.1 as usize * 3 / 2;
    while !stop.load(Ordering::SeqCst) {
        let mut buf = vec![];
        if ppdesk_lock::read_frame(p, expect, &mut buf)? {
            active.store(true, Ordering::SeqCst);
            sink(Frame { width: size.0, height: size.1, ts: Instant::now(), data: FrameData::Nv12(Arc::new(buf)) });
        }
    }
    Ok(())
}
