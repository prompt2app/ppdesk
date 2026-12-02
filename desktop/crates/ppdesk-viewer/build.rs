//! 找 libvpx 静态库（SPEC-RS §18.12）：vp8 特性打开时按顺序找
//! 1. 环境变量 PPDESK_LIBVPX_DIR（其下 lib/libvpx.a 或 lib/vpx.lib）；
//! 2. desktop/target/libvpx/<版本>-<目标>/（scripts/build-libvpx.sh 的产物，只含 VP8 解码器）；
//! 3. Windows：VCPKG_ROOT 下 installed/x64-windows-static。
//!
//! 找到就静态链接并打开 cfg `ppdesk_vpx`；找不到只给警告，运行时退成只接受 H.264。
use std::path::{Path, PathBuf};

const VPX_VERSION: &str = "1.17.0";

fn found(dir: &Path) -> bool {
    dir.join("lib").join("libvpx.a").is_file() || dir.join("lib").join("vpx.lib").is_file()
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ppdesk_vpx)");
    // 回环测试经 ppdesk-host → ppdesk-media → screencapturekit 依赖 Swift 运行时；link-arg 不跨包传递，测试二进制也要加 rpath
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-tests=-Wl,-rpath,/usr/lib/swift");
    }
    println!("cargo:rerun-if-env-changed=PPDESK_LIBVPX_DIR");
    println!("cargo:rerun-if-env-changed=VCPKG_ROOT");
    if std::env::var_os("CARGO_FEATURE_VP8").is_none() {
        return;
    }
    let target = std::env::var("TARGET").unwrap_or_default();
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let desktop = manifest.join("..").join("..");
    let mut cands: Vec<PathBuf> = vec![];
    if let Some(d) = std::env::var_os("PPDESK_LIBVPX_DIR").filter(|d| !d.is_empty()) {
        cands.push(PathBuf::from(d));
    }
    cands.push(desktop.join("target").join("libvpx").join(format!("{VPX_VERSION}-{target}")));
    if target.contains("windows") {
        if let Some(r) = std::env::var_os("VCPKG_ROOT") {
            cands.push(PathBuf::from(r).join("installed").join("x64-windows-static"));
        }
    }
    for c in &cands {
        println!("cargo:rerun-if-changed={}", c.join("lib").display());
    }
    let Some(dir) = cands.into_iter().find(|d| found(d)) else {
        println!("cargo:warning=没有找到 libvpx（先运行 desktop/scripts/build-libvpx.sh 或设 PPDESK_LIBVPX_DIR）：原生控制端只接受 H.264");
        return;
    };
    println!("cargo:rustc-link-search=native={}", dir.join("lib").display());
    println!("cargo:rustc-link-lib=static=vpx");
    println!("cargo:rustc-cfg=ppdesk_vpx");
}
