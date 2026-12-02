fn main() {
    // screencapturekit 经 Swift 桥接：运行时从 /usr/lib/swift 加载 Swift 标准库（macOS 12.3+ 系统自带）
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    tauri_build::build()
}
