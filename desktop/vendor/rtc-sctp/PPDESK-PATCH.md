# rtc-sctp 0.21.2（ppdesk 补丁）

来源：crates.io `rtc-sctp` 0.21.2（https://github.com/webrtc-rs/rtc，MIT/Apache-2.0），由 `desktop/Cargo.toml` 的 `[patch.crates-io]` 替换。

改动（代码只在 `src/association/timer.rs`）：

1. `TimerConfig::default()` 的 `max_t3_rtx_retrans` 由 5 改为无限（`NO_MAX_RETRANS`）。
   原实现超过 5 次后只记一条 `retransmission failure: T3-rtx (DATA)` 并停掉 T3，不关闭关联，
   未确认的 DATA 再也不重传，可靠有序的数据通道永久卡死（断网十几秒后 ICE 重启连回，控制通道收发不了）。
   字段注释本就写着默认无限，pion/sctp 也是无限。
2. DATA 的 RTO（`RtoManager`）上限另设 `DATA_RTO_MAX` = 3000 毫秒（原为 `RTO_MAX` 60000）：断网期间 RTO 翻倍退避，
   网络恢复后最多等一个 RTO 才重传。SHUTDOWN / RE-CONFIG 等控制定时器的退避上限仍是 `RTO_MAX`。

测试：`timer.rs` 加了 `default_t3_rtx_never_fails`；`timer.rs`、`timer_deadline_test.rs`、`retransmission_review_test.rs`
里按 60 秒上限写死的 RTO 断言改成 3 秒上限（标了「ppdesk 补丁」）。在本目录 `cargo test --lib` 全部通过。

升级 webrtc / rtc 版本时要核对上游是否已修，未修则在新版本上重做这两处改动。
