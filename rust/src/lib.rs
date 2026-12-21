//! PP远程移动端的 Rust 桥：把 ppdesk-core（信令、会话管理）和 ppdesk-viewer（WebRTC、解码）接给 Flutter。
//! 第一版只做控制端：画面由 openh264 软解，转 RGBA 后交给 Dart 显示。

pub mod api;
mod frb_generated;
mod bus;
mod h264;
mod native;
mod presenter;
mod vault;
