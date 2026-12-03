//! 信令连接排障：`cargo run -p ppdesk-signal --example probe -- [wss://desk.prompt2app.dev] [次数]`
//! 分别直连、经系统代理各连 N 次（只握手不注册），打印每次走的路、耗时或错误原因链。
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().unwrap_or_else(|| "wss://desk.prompt2app.dev".into());
    let n: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    for use_proxy in [false, true] {
        for i in 0..n {
            match ppdesk_signal::probe(&url, use_proxy).await {
                Ok(s) => println!("#{i} {}：成功 {s}", if use_proxy { "系统代理" } else { "直连" }),
                Err(e) => println!("#{i} {}：失败 {e}", if use_proxy { "系统代理" } else { "直连" }),
            }
        }
    }
}
