//! screencapturekit 通过 Swift 桥接：只装了 Command Line Tools（没有完整 Xcode）时，它的 build.rs 给出的
//! Swift 运行库搜索路径不存在，这里补上 CLT 的路径；并给本包的测试可执行文件加上 /usr/lib/swift 的 rpath。
//! （link-search 会传递给依赖本包的最终链接；rpath 只对本包自己的测试生效，应用壳在 src-tauri/build.rs 里另加。）
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let clt = "/Library/Developer/CommandLineTools/usr/lib/swift/macosx";
        if std::path::Path::new(clt).exists() {
            println!("cargo:rustc-link-search=native={clt}");
        }
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
