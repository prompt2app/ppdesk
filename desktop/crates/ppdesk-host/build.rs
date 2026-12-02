fn main() {
    // ppdesk-media 经 screencapturekit 依赖 Swift 运行时；link-arg 不跨包传递，测试二进制也要加 rpath
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
