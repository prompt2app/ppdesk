# webrtc / rtc 0.21.2（ppdesk 补丁）

来源：crates.io `webrtc` 0.21.2、`rtc` 0.21.2（https://github.com/webrtc-rs，MIT/Apache-2.0），由 `desktop/Cargo.toml` 的 `[patch.crates-io]` 替换。
只保留 `src`、`Cargo.toml`、许可证和 README；`Cargo.toml` 里的 `[[example]]` / `[[test]]` / `[[bench]]` 已删掉。

问题：ICE 重启时要不要「丢弃旧的本地候选并重新绑定 UDP 套接字」由 `SettingEngine::discard_local_candidates_during_ice_restart`
决定，建连时定死。不开的话，本机切换网络（换 Wi-Fi、手机热点）后套接字还绑在已失效的地址上（os error 49），重启也连不回；
开了的话，被控端为了从中转升级到直连做的探测重启也会丢掉所有套接字和 TURN 分配，画面中断。

改动：

1. `rtc/src/peer_connection/mod.rs`：`RTCPeerConnection::set_discard_local_candidates_during_ice_restart(&mut self, bool)`。
2. `webrtc/src/peer_connection/mod.rs`：`PeerConnectionInner::discard_local_candidates_during_ice_restart` 由 `bool` 改为 `AtomicBool`；
   `PeerConnection` trait 加 `set_rebind_on_ice_restart(on)`，同时切换 core 和本层的开关，在 `restart_ice` / `create_offer` /
   `set_remote_description` 之前调用即可只影响这次重启。

升级 webrtc / rtc 版本时要核对上游是否已支持，未支持则在新版本上重做。

3. `webrtc/src/peer_connection/driver.rs` `expand_wildcard`：枚举网卡时跳过 198.18.0.0/15（代理软件 TUN 的假地址，对端连不到）。
