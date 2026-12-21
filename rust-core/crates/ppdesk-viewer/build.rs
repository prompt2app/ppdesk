//! 找 libvpx 静态库（SPEC-RS §18.12）：vp8 特性打开时按顺序找
//! 1. 环境变量 PPDESK_LIBVPX_DIR（其下 lib/libvpx.a、lib/vpx.lib 或 lib/vpxmd.lib）；
//! 2. desktop/target/libvpx/<版本>-<目标>/（scripts/build-libvpx.sh 的产物，只含 VP8 解码器）；
//! 3. Windows：VCPKG_ROOT 下 installed/x64-windows-static-md（vcpkg 的 libvpx：静态库 + 动态 CRT，与 Rust 默认的 /MD 一致）。
//!
//! 找到就静态链接并打开 cfg `ppdesk_vpx`；找不到只给警告，运行时退成只接受 H.264。
//! 设了 `PPDESK_REQUIRE_VPX=1`（发版构建 release-rs.yml）时找不到就直接失败，免得发出连不上 Electron 被控端 VP8 画面的安装包。
use std::path::{Path, PathBuf};

const VPX_VERSION: &str = "1.17.0";

/// 库名（链接时用）：libvpx.a / vpx.lib → vpx；vcpkg 某些版本装成 vpxmd.lib
fn found(dir: &Path) -> Option<&'static str> {
    let lib = dir.join("lib");
    if lib.join("libvpx.a").is_file() || lib.join("vpx.lib").is_file() {
        Some("vpx")
    } else if lib.join("vpxmd.lib").is_file() {
        Some("vpxmd")
    } else {
        None
    }
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ppdesk_vpx)");
    // 回环测试、VT 单测经 ppdesk-host / ppdesk-media → screencapturekit 依赖 Swift 运行时；link-arg 不跨包传递，
    // 测试二进制（含 lib 单测）也要加 rpath（本 crate 是 lib，这条只作用于它自己的测试二进制）
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    println!("cargo:rerun-if-env-changed=PPDESK_LIBVPX_DIR");
    println!("cargo:rerun-if-env-changed=VCPKG_ROOT");
    println!("cargo:rerun-if-env-changed=PPDESK_REQUIRE_VPX");
    let require = std::env::var("PPDESK_REQUIRE_VPX").is_ok_and(|v| v == "1");
    if std::env::var_os("CARGO_FEATURE_VP8").is_none() {
        assert!(!require, "PPDESK_REQUIRE_VPX=1 但 ppdesk-viewer 的 vp8 特性没打开");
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
            cands.push(PathBuf::from(r).join("installed").join("x64-windows-static-md"));
        }
    }
    for c in &cands {
        println!("cargo:rerun-if-changed={}", c.join("lib").display());
    }
    let Some((dir, name)) = cands.iter().find_map(|d| found(d).map(|n| (d.clone(), n))) else {
        assert!(!require, "PPDESK_REQUIRE_VPX=1 但没有找到 {target} 的 libvpx，找过：{cands:?}");
        println!("cargo:warning=没有找到 libvpx（先运行 desktop/scripts/build-libvpx.sh 或设 PPDESK_LIBVPX_DIR）：原生控制端只接受 H.264");
        return;
    };
    println!("cargo:rustc-link-search=native={}", dir.join("lib").display());
    println!("cargo:rustc-link-lib=static={name}");
    println!("cargo:rustc-cfg=ppdesk_vpx");
}
