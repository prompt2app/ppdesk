//! Windows：DXGI Desktop Duplication 抓屏（失败回退 GDI）、Media Foundation H.264 编码（失败回退 openh264，libloading 动态加载）。
pub mod display;
pub mod dxgi;
pub mod mf;
