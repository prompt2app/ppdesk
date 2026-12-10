fn main() {
    // screencapturekit 经 Swift 桥接：运行时从 /usr/lib/swift 加载 Swift 标准库（macOS 12.3+ 系统自带）
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
        // 新 SDK（26.x）会把 MetalFX（macOS 13 才有）记成强依赖，最低系统 12.3 上 dyld 找不到直接闪退（issue #1）。
        // 程序根本不调用 MetalFX，弱链接后 12.x 上跳过、13+ 不变。tests/package-check.mjs 会核对
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,MetalFX");
    }
    tauri_build::build()
}
