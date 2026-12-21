//! 推给 Dart 的事件（JSON 字符串）：Dart 订阅前产生的先排队
use crate::frb_generated::StreamSink;
use serde_json::Value;
use std::sync::Mutex;

struct Bus {
    sink: Option<StreamSink<String>>,
    queue: Vec<String>,
}

static BUS: Mutex<Bus> = Mutex::new(Bus { sink: None, queue: Vec::new() });

pub fn set_sink(sink: StreamSink<String>) {
    let mut b = BUS.lock().unwrap_or_else(|p| p.into_inner());
    for m in std::mem::take(&mut b.queue) {
        let _ = sink.add(m);
    }
    b.sink = Some(sink);
}

pub fn send(v: Value) {
    let s = v.to_string();
    let mut b = BUS.lock().unwrap_or_else(|p| p.into_inner());
    match &b.sink {
        Some(sink) if sink.add(s.clone()).is_ok() => {}
        _ => {
            if b.queue.len() < 1000 {
                b.queue.push(s);
            }
        }
    }
}
