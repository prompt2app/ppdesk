# PP远程 SSH 支持通道（M1）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 给 PP远程 被控端内置一个固定密钥、只认配对电脑的 SSH 服务，支持在远程会话里「一键配对（临时/永久）」，让支持方直接 `ssh` 进客户的 Windows / macOS 机器改配置。

**Architecture:** 新 crate `ppdesk-sshd`（russh + portable-pty）实现 SSH 服务端与信任/审计存储；Tauri 层（`src-tauri/src/ssh.rs`）管理服务生命周期与命令；配对请求复用现有 WebRTC ctrl 数据通道，被控端弹界面确认框，成功后把端点与主机密钥回给支持端；支持端 App 生成固定密钥对并展示可直接执行的 ssh 命令。

**Tech Stack:** Rust 2021（workspace，rust-version 1.85）、russh 0.66.1、portable-pty 0.9.0、Tauri 2、serde_json、tokio。

**Spec:** `docs/superpowers/specs/2026-12-11-ppdesk-ssh-support-channel-design.md`

## Global Constraints

- 工作区版本 0.2.11 不动（发版时再 bump）；license AGPL-3.0-only；edition 2021；rust-version 1.85
- 新依赖锁死：`russh = "=0.66.1"`、`portable-pty = "=0.9.0"`（加进 `desktop/Cargo.toml` 的 `[workspace.dependencies]`）
- **安全不变量**（每个任务都受其约束）：
  - 只接受用户名 `ppdesk`；只认 trust 列表里的 ed25519 公钥；禁用密码、键盘交互
  - 关闭 TCP 转发（`direct-tcpip` 直接拒绝）、SFTP 子系统、agent 转发
  - 认证失败 5 次/分钟封禁来源 IP 10 分钟
  - 撤销信任：新连接拒绝 + 该密钥已有会话立刻断开
  - **信任列表为空时不监听端口**（有信任才开始监听，删光即停止），端口号保持不变
  - 配对请求到来前先把主窗口带到前台
- 文件都在 `<userData>/ssh/`：`config.json`（`{enabled, port}`）、`host_ed25519`、`trust.json`、`audit.jsonl`；支持端另用 `support_ed25519`、`known_hosts`
- 密钥/信任/审计文件权限 0600（Unix），所有写入用 tmp + rename 原子写
- 日志只记指纹尾号（如 `SHA256:…abcd`），绝不写完整公钥/私钥
- 所有用户可见文案用中文；品牌显示名用 `crate::brand::DISPLAY_NAME`（「PP远程」）
- 测试：`cargo test -p ppdesk-sshd` 全过；改到 `ppdesk-host` / 工作区的任务另跑 `cargo test -p ppdesk-host`

## Review Focus（最可能出问题、必须被测试钉住的）

1. **未配对/过期/错误用户名/密码登录必须被拒**——包括用户名对但密钥不对、用户名不对但密钥对。→ Task 5 的认证测试
2. **端口重启后漂移或被占用**——支持端存的端口失效就连不上。→ Task 4 的 pick_port 测试
3. **交互式 shell 的编码与尺寸**——Windows ConPTY 中文乱码、resize 不生效。→ Task 6 的 PTY 测试
4. **撤销后旧会话仍能操作**——用户以为断了其实还连着。→ Task 7 的断连测试
5. **审计缺失或文件权限过宽**——出了事查不到、文件被同机其他用户读到。→ Task 3 的权限/写入测试

---

### Task 1: 新建 `ppdesk-sshd` crate，实现信任存储

**Files:**
- Create: `desktop/crates/ppdesk-sshd/Cargo.toml`
- Create: `desktop/crates/ppdesk-sshd/src/lib.rs`
- Create: `desktop/crates/ppdesk-sshd/src/trust.rs`
- Modify: `desktop/Cargo.toml`（workspace members + workspace.dependencies）
- Test: `desktop/crates/ppdesk-sshd/src/trust.rs` 内 `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `pub struct TrustEntry { pub name: String, pub public_key: String, pub added_at_ms: u64, pub last_used_at_ms: u64, pub expires_at_ms: u64 }`（`expires_at_ms == 0` 表示永久）
  - `pub struct TrustStore`
  - `TrustStore::open(path: &Path) -> Result<TrustStore, String>`
  - `TrustStore::list(&self) -> Vec<TrustEntry>`（过滤已过期）
  - `TrustStore::add(&mut self, name: &str, key: &str, expires_at_ms: u64) -> Result<TrustEntry, String>`（key 支持完整的 `ssh-ed25519 AAAA... 备注` 或裸 base64；按公钥去重，重复视为更新名字/有效期）
  - `TrustStore::remove(&mut self, key_or_fingerprint: &str) -> Result<bool, String>`
  - `TrustStore::set_expiry(&mut self, key_or_fingerprint: &str, expires_at_ms: u64) -> Result<bool, String>`
  - `TrustStore::authorized(&mut self, key: &russh::keys::PublicKey) -> Option<TrustEntry>`（命中则更新 `last_used_at_ms` 并落盘；过期不命中）
  - `pub fn fingerprint(pk: &russh::keys::PublicKey) -> String`（`SHA256:<base64无填充>`，OpenSSH 风格）

- [ ] **Step 1: 写失败的测试**

在 `trust.rs` 底部写（断言按 spec 的字段与语义）：
```rust
#[test] fn add_parses_openssh_key_and_lists_it();
#[test] fn add_rejects_garbage_key();
#[test] fn duplicate_key_updates_name_not_count();
#[test] fn remove_by_fingerprint_works();
#[test] fn expired_entry_is_not_authorized_and_not_listed();
#[test] fn file_mode_is_0600_on_unix(); // #[cfg(unix)]
```
（每个测试用 `tempfile::tempdir()`；断言具体值，如 `assert_eq!(store.list().len(), 1)`。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd trust -v`
Expected: 编译失败（TrustStore 不存在）

- [ ] **Step 3: 建 crate 并实现**

`desktop/Cargo.toml` 加 member `crates/ppdesk-sshd`、workspace deps `ppdesk-sshd`、`russh = "=0.66.1"`、`portable-pty = "=0.9.0"`。`Cargo.toml` 里 `[lib]` 默认。`trust.rs` 用 `russh::keys::PublicKey::from_openssh` 校验，`serde_json` 存 `Vec<TrustEntry>`，原子写 + 0600（`std::os::unix::fs::PermissionsExt`，非 Unix 跳过）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd trust -v`
Expected: 6 个测试 PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/Cargo.toml desktop/crates/ppdesk-sshd
git commit -m "feat(sshd): 新建 ppdesk-sshd crate，实现信任存储（配对公钥、临时/永久、0600 原子写）"
```

---

### Task 2: 固定主机密钥

**Files:**
- Create: `desktop/crates/ppdesk-sshd/src/hostkey.rs`
- Modify: `desktop/crates/ppdesk-sshd/src/lib.rs`
- Test: 同文件 `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `pub fn load_or_create_host_key(path: &Path) -> Result<russh::keys::PrivateKey, String>`（ed25519，OpenSSH 格式落盘；已存在则读回，绝不覆盖）
  - `pub fn host_public_openssh(key: &russh::keys::PrivateKey) -> Result<String, String>`（`ssh-ed25519 AAAA...`，配对结果里回给支持端）
  - `pub fn host_fingerprint(key: &russh::keys::PrivateKey) -> String`

- [ ] **Step 1: 写失败的测试**
```rust
#[test] fn creates_file_then_reloads_same_key(); // 两次调用指纹相同
#[test] fn file_mode_is_0600_on_unix();         // #[cfg(unix)]
#[test] fn never_overwrites_existing_file();    // 先写一个已知文件，再调用，内容不变
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd hostkey -v`
Expected: FAIL（函数不存在）

- [ ] **Step 3: 实现**

`russh::keys::PrivateKey::random(&mut rand, Algorithm::Ed25519)` 生成；`to_openssh(LineEnding::LF)` 写文件（0600，tmp+rename）；读回用 `PrivateKey::from_openssh`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd hostkey -v`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/crates/ppdesk-sshd/src/hostkey.rs desktop/crates/ppdesk-sshd/src/lib.rs
git commit -m "feat(sshd): 固定主机密钥（ed25519，首次生成后持久，0600）"
```

---

### Task 3: 审计日志

**Files:**
- Create: `desktop/crates/ppdesk-sshd/src/audit.rs`
- Modify: `desktop/crates/ppdesk-sshd/src/lib.rs`
- Test: 同文件 `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `pub struct AuditEntry { pub ts_ms: u64, pub event: String, pub name: String, pub fingerprint: String, pub remote: String, pub command: Option<String>, pub duration_ms: Option<u64> }`（`event` ∈ `"open" | "close" | "exec"`）
  - `pub struct AuditLog`
  - `AuditLog::new(path: PathBuf) -> AuditLog`
  - `AuditLog::append(&self, e: &AuditEntry)`
  - `AuditLog::recent(&self, limit: usize) -> Vec<serde_json::Value>`（新的在前）
  - 超过 5MB 时只保留最后 2000 行重写

- [ ] **Step 1: 写失败的测试**
```rust
#[test] fn append_and_recent_newest_first();
#[test] fn recent_respects_limit();
#[test] fn file_mode_is_0600_on_unix(); // #[cfg(unix)]
#[test] fn large_file_is_trimmed_to_last_2000_lines();
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd audit -v`
Expected: FAIL

- [ ] **Step 3: 实现**

JSONL 追加；`command` 写入前去掉控制字符并截断 400 字符；写失败只记 `log::warn`，绝不 panic。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd audit -v`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/crates/ppdesk-sshd/src/audit.rs desktop/crates/ppdesk-sshd/src/lib.rs
git commit -m "feat(sshd): 审计日志（open/close/exec，JSONL，0600，超限裁剪）"
```

---

### Task 4: 端口选择与局域网地址

**Files:**
- Create: `desktop/crates/ppdesk-sshd/src/net.rs`
- Modify: `desktop/crates/ppdesk-sshd/src/lib.rs`
- Test: 同文件 `#[cfg(test)]`

**Interfaces:**
- Produces:
  - `pub struct SshConfig { pub enabled: bool, pub port: u16 }`（serde，`config.json`）
  - `pub fn load_config(path: &Path) -> SshConfig`（缺省 `enabled: true, port: 0`）
  - `pub fn save_config(path: &Path, cfg: &SshConfig) -> Result<(), String>`
  - `pub fn pick_port(config_path: &Path) -> u16`（配置里的端口可用则沿用；否则在 41000–41999 里随机找一个可绑定的，写回配置）
  - `pub fn local_ipv4s() -> Vec<std::net::Ipv4Addr>`（排除 loopback、link-local、198.18.0.0/15、未启用网卡）

- [ ] **Step 1: 写失败的测试**
```rust
#[test] fn keeps_saved_port_when_free();
#[test] fn picks_new_port_when_saved_port_is_taken(); // 先 bind 一个端口，占住
#[test] fn config_roundtrip_defaults_enabled_true();
#[test] fn local_ipv4s_excludes_proxy_and_loopback(); // 单元测试过滤函数 filter_ipv4(Ipv4Addr) -> bool
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd net -v`
Expected: FAIL

- [ ] **Step 3: 实现**

端口可用性用 `TcpListener::bind(("0.0.0.0", port))` 尝试后 drop；随机用 `getrandom`（工作区已有）。`local_ipv4s` 用 `if-addrs` 或轮询接口；为可测性拆出 `pub(crate) fn keep_ipv4(ip: Ipv4Addr) -> bool`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd net -v`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/crates/ppdesk-sshd/src/net.rs desktop/crates/ppdesk-sshd/src/lib.rs
git commit -m "feat(sshd): 固定端口选择（41000-41999 持久化）与局域网地址枚举"
```

---

### Task 5: SSH 服务核心——认证与 exec

**Files:**
- Create: `desktop/crates/ppdesk-sshd/src/server.rs`
- Modify: `desktop/crates/ppdesk-sshd/src/lib.rs`（`pub use`）
- Test: `desktop/crates/ppdesk-sshd/tests/server_auth.rs`

**Interfaces:**
- Produces:
  - `pub struct SshPaths { pub trust: PathBuf, pub audit: PathBuf, pub host_key: PathBuf }`
  - `pub struct ServerHandle { pub port: u16 }`，方法 `pub async fn shutdown(&self)`、`pub fn disconnect_key(&self, fingerprint: &str)`
  - `pub async fn start(bind: std::net::SocketAddr, paths: SshPaths) -> Result<ServerHandle, String>`
  - russh `Handler` 实现（同文件私有）：`auth_publickey` 校验用户名 `ppdesk` + `TrustStore::authorized`；`auth_password` 一律 `Auth::Reject`；`channel_open_direct_tcpip` 与 `subsystem_request`（sftp）直接拒绝；`exec_request` 用 portable-pty 非交互执行并回传 stdout/exit code
- Test 里用 russh client：`russh::client::connect` + `authenticate_publickey` + `channel_open_session` + `exec`

- [ ] **Step 1: 写失败的集成测试**
```rust
// tests/server_auth.rs（用 tokio::test；start 绑定 127.0.0.1:0 随机端口，避免影响局域网/CI）
#[tokio::test] async fn authorized_key_can_exec_echo_and_get_output_and_exit_zero();
#[tokio::test] async fn unknown_key_is_rejected();
#[tokio::test] async fn wrong_username_is_rejected_even_with_authorized_key();
#[tokio::test] async fn password_auth_is_rejected();
#[tokio::test] async fn direct_tcpip_channel_is_rejected();
#[tokio::test] async fn sftp_subsystem_request_is_rejected();
#[tokio::test] async fn exec_writes_an_audit_exec_entry();
```
断言示例：`assert_eq!(stdout, "hi\n")`、`assert!(matches!(res, Err(_)))`、审计文件里能 grep 到 `"event":"exec"`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd --test server_auth -v`
Expected: 编译失败

- [ ] **Step 3: 实现**

`russh::server::Server` 的 `new_client` 返回 Handler（持有 `Arc<Mutex<TrustStore>>`、`AuditLog`、连接信息）；`Config { keys: vec![host_key], auth_rejection_time, ..Default::default() }`；`run_on_address(config, bind).await` 放进 `tokio::spawn`；`ServerHandle` 持有 shutdown 信号与 session 注册表（Task 7 完善）。exec 用 `portable_pty::native_pty_system().openpty`，Windows 跑 `powershell.exe -NoProfile -Command <cmd>`，macOS 跑 `sh -lc <cmd>`，读输出到关闭，发送 exit-status。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd --test server_auth -v`
Expected: 7 个测试 PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/crates/ppdesk-sshd
git commit -m "feat(sshd): SSH 服务核心——只认配对公钥的认证 + exec（无 TCP 转发/密码）"
```

---

### Task 6: 交互式 shell（PTY）

**Files:**
- Modify: `desktop/crates/ppdesk-sshd/src/server.rs`
- Test: `desktop/crates/ppdesk-sshd/tests/server_shell.rs`

**Interfaces:**
- Consumes: Task 5 的 `start` / Handler 结构
- Produces: `pty_request` + `shell_request` 打开交互式 shell（macOS：`$SHELL` 或 `/bin/zsh -l`；Windows：`powershell.exe -NoLogo`）；`window_change_request` 调 `PtySize` 更新；`data` 写入 PTY，PTY 输出经 `session.data` 发回

- [ ] **Step 1: 写失败的集成测试**
```rust
#[tokio::test] async fn interactive_shell_echoes_utf8_and_handles_resize();
// 客户端：open session → request_pty(term="xterm-256color", 120x40) → request_shell
//        → data("echo 中文测试\r") → 读 channel，等到包含 "中文测试"（超时 10s）
//        → window_change(100x30) 不报错 → send "exit\r"
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd --test server_shell -v`
Expected: FAIL（pty/shell 未实现或超时）

- [ ] **Step 3: 实现**

每个 shell channel 一个 tokio 任务：`BidiPipe`。PTY reader → `session.data(channel, bytes)`；channel data → `writer.write_all`。`window_change_request` → `master.resize(PtySize)`。收到 `channel_close` 或写入失败时结束并回收任务。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd --test server_shell -v`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/crates/ppdesk-sshd
git commit -m "feat(sshd): 交互式 shell（macOS zsh / Windows PowerShell ConPTY，支持 resize）"
```

---

### Task 7: 认证限速与撤销断连

**Files:**
- Modify: `desktop/crates/ppdesk-sshd/src/server.rs`
- Test: `desktop/crates/ppdesk-sshd/tests/server_security.rs`

**Interfaces:**
- Produces:
  - `pub(crate) struct AuthLimiter`：`record_failure(ip)` / `is_blocked(ip)`（5 次/60s → 封禁 600s）
  - `ServerHandle::disconnect_key(&self, fingerprint: &str)`（Task 5 占位，这里补全）：关闭该指纹下所有已建立的 channel

- [ ] **Step 1: 写失败的测试**
```rust
#[tokio::test] async fn five_failed_auths_block_even_valid_key_temporarily();
#[tokio::test] async fn disconnect_key_closes_active_session();
// 交互式会话建立后调用 handle.disconnect_key(fp)，2s 内读 channel 返回 EOF/错误
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-sshd --test server_security -v`
Expected: FAIL

- [ ] **Step 3: 实现**

Handler 持有共享 `AuthLimiter`（按连接来源 IP）；认证失败先 `record_failure` 再 Reject；被 blocked 时直接 Reject。会话注册表 `HashMap<String /*fingerprint*/, Vec<ChannelId + Session 句柄>>`；`disconnect_key` 逐个 `session.close(channel)`。撤销后忘记指纹时按密钥重算指纹再删。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ppdesk-sshd --test server_security -v`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/crates/ppdesk-sshd
git commit -m "feat(sshd): 认证限速封禁 + 撤销信任立即断开现有会话"
```

---

### Task 8: Tauri 集成——服务生命周期、命令、会话内配对

**Files:**
- Create: `desktop/src-tauri/src/ssh.rs`
- Modify: `desktop/src-tauri/Cargo.toml`（依赖 `ppdesk-sshd`）
- Modify: `desktop/src-tauri/src/main.rs`（`.manage(ssh::SshManager::default())` + 启动时按配置拉起服务）
- Modify: `desktop/src-tauri/src/commands.rs`（新命令 + `handler()` 列表）
- Modify: `desktop/src-tauri/src/host.rs`（`Env` 增加 `AppHandle`，实现 `ask_ssh_pair`）
- Modify: `desktop/crates/ppdesk-host/src/lib.rs`（`HostEnv` 新方法 + `SshPairDecision`）
- Modify: `desktop/crates/ppdesk-host/src/session.rs`（`on_ctrl_message` 处理 `"ssh-pair"`）
- Test: `desktop/crates/ppdesk-host/tests/`（用现有 loopback 测试的 HEnv 验证无 UI 时回 `ok:false`）

**Interfaces:**
- Produces（生命周期规则）：服务只在「`enabled == true` 且 trust 列表非空」时监听；添加第一条信任 → 开始监听；删光信任或关闭开关 → 停止监听并断开全部会话；端口保持不变
- Produces（commands，角色 `App`，除 `viewer_ssh_key` 为 `Viewer`）：
  - `app_ssh_info` → `{ enabled, running, port, addrs: [string], fingerprint, publicKey, trust: [{name, fingerprint, publicKey, addedAt, lastUsedAt, expiresAt}], error?: string }`
  - `app_ssh_set_enabled { v: bool }`（写 `config.json`；开→启动服务，关→停止并断开全部会话）
  - `app_ssh_add_trust { name, key, permanent: bool }`
  - `app_ssh_remove_trust { fingerprint }`（删除并 `disconnect_key`）
  - `app_ssh_set_trust { fingerprint, permanent: bool }`
  - `app_ssh_audit { limit }` → `[{ts, event, name, fingerprint, remote, command?, durationMs?}]`
  - `app_ssh_pair_result { id, decision }`（`"deny" | "temp" | "always"`）
  - `app_ssh_fix_firewall`（Windows：提权加规则；非 Windows 返回 `"不需要"`）
  - `viewer_ssh_key` → `{ publicKey, keyPath, name, localAddrs }`（支持端固定密钥对：`<userData>/ssh/support_ed25519`，首次生成；name 用设备名；`localAddrs` 是本机 IPv4 列表，用于同网段优先）
  - `viewer_ssh_pin { addrs: [string], port: u16, hostPublic: string }`（把返回的端点写入支持端 `<userData>/ssh/known_hosts`，供 ssh 校验主机密钥）
- `HostEnv` 新方法（带默认实现，测试环境不特判）：
  - `fn ask_ssh_pair(&self, conn_id: &str, name: &str, public_key: &str) -> Option<tokio::sync::oneshot::Receiver<SshPairAnswer>>`（默认 `None`）
  - `pub struct SshPairAnswer { pub decision: SshPairDecision, pub endpoints: serde_json::Value }`
- ctrl 协议（与 M2 兼容）：控制端发 `{"t":"ssh-pair","name":..,"key":..}`；被控端回 `{"t":"ssh-pair-result","ok":bool,"port":u16,"addrs":[...],"hostPublic":"ssh-ed25519 ...","fingerprint":"SHA256:..."}` 或 `{"t":"ssh-pair-result","ok":false}`

- [ ] **Step 1: 写失败的测试**

在 `ppdesk-host` 现有 loopback 测试里加：控制端向 host 发 `{"t":"ssh-pair",...}`，HEnv 未实现 `ask_ssh_pair`（默认 None）时，host 回 `ssh-pair-result {"ok":false}`。Run 确认失败。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ppdesk-host` 
Expected: 新增测试 FAIL（无 ssh-pair 处理）

- [ ] **Step 3: 实现 `ssh.rs` 管理器与启动**

`SshManager { inner: Mutex<Inner> }`，Inner 持有 `ServerHandle`、`SshConfig`、`pending: HashMap<String, oneshot::Sender<SshPairAnswer>>`；启动时读 `config.json`（默认开），**只在 trust 非空时** `pick_port` 后 `tauri::async_runtime::spawn(ppdesk_sshd::start(("0.0.0.0", port), paths))`；`add_trust` / `pair_result(允许)` 后按需启动监听；`remove_trust` 删光或 `set_enabled(false)` 时 `handle.shutdown()` 并断开会话，端口不变；`main.rs` 在 `core_setup.start(...)` 后调用 `ssh::start_at_boot(&handle)`。

- [ ] **Step 4: 实现命令**

`commands.rs` 按 Interfaces 增加 `app_ssh_*` 与 `viewer_ssh_*`（含 `viewer_ssh_pin` 写 known_hosts，原子写 0600），并加入 `handler()` 列表；`app_ssh_pair_result` 查 pending，非 deny 时写 trust、拼 endpoints 后回 sender。

- [ ] **Step 5: 实现会话内配对**

`HostEnv::ask_ssh_pair` 默认返回 `None`；Tauri `Env` 实现：**先 `crate::ui::show_main(app)` 把主窗口带到前台**，生成 `id`，`emit_to(MAIN, "ssh:pair-request", {id,name,fingerprint,peerId})`（`peerId` 取会话的 `peer_id`），把 sender 存进 pending，返回 receiver。`ppdesk-host` 的 `on_ctrl_message` 处理 `"ssh-pair"`：`env.ask_ssh_pair(...)`，`tokio::time::timeout(60s, rx)`，超时或未实现时回 `{"t":"ssh-pair-result","ok":false,"reason":"timeout"|"unsupported"}`，成功回端点/主机公钥（见 Interfaces）。

- [ ] **Step 6: 跑测试确认通过**

Run: `cargo test -p ppdesk-host && cargo test -p ppdesk-sshd`
Expected: 全 PASS

- [ ] **Step 7: 提交**

```bash
git add desktop/src-tauri desktop/crates/ppdesk-host
git commit -m "feat(ssh): Tauri 集成——服务生命周期、信任命令、会话内配对（临时/永久）"
```

---

### Task 9: 界面——设置页、配对弹窗、支持端命令

**Files:**
- Modify: `desktop/ui/bridge/ppdesk-bridge.js`（app api 增 `ssh*`；viewer api 增 `sshSupportKey`）
- Modify: `src/renderer/app/app.js`（设置行 + `sshDialog()` + 配对请求弹窗）
- Modify: `src/renderer/app/app.css`（列表/弹窗样式）
- Modify: `src/renderer/viewer/viewer.html`（menu-more 增「SSH 支持」）
- Modify: `src/renderer/viewer/viewer.js`（发 `ssh-pair`；处理 `ssh-pair-result`，弹出命令 + 复制）
- Test: `desktop/tests/ui-check.mjs` 抓关键断言（不做视觉像素比对）

**Interfaces:**
- Consumes: Task 8 的 commands 与 `ssh:pair-request` 事件
- Produces:
  - 支持端菜单项 `data-action="ssh"`；`ssh-pair-result` 成功后弹窗显示完整命令：
    `ssh -i "<keyPath>" -p <port> -o UserKnownHostsFile="<known_hosts>" -o StrictHostKeyChecking=yes ppdesk@<ip>`
    （渲染端把返回的每个 addr 写入 `<userData>/ssh/known_hosts` 对应条目——通过 command `viewer_ssh_pin { addrs, port, hostPublic }`）
  - 被控端配对弹窗：标题「SSH 配对请求」，正文「<name>（设备 <peerId>）请求通过 SSH 连接这台电脑」，加粗写明「**允许后，对方可以随时通过 SSH 登录这台电脑，不再需要验证码**」，显示指纹；按钮「拒绝 / 仅本次（24 小时）/ 始终允许」；默认拒绝，60 秒自动关闭
  - 支持端失败提示：`ok:false` 且 `reason` 为 `timeout`/`unsupported` 时显示「对方版本过旧，请先升级 PP远程」；其它 reason 显示对应原因

- [ ] **Step 1: 写失败的 UI 检查**

`ui-check.mjs` 增加：打开设置 → 存在「远程支持（SSH）」行；点开 → 有开关、端口、地址、指纹、信任列表空提示。Run 确认失败。

- [ ] **Step 2: 跑检查确认失败**

Run: `node desktop/tests/ui-check.mjs`（按脚本提示执行到 SSH 检查）
Expected: FAIL（元素不存在）

- [ ] **Step 3: 加 bridge 方法**

`ppdesk-bridge.js`：app api 增 `sshInfo/sshSetEnabled/sshAddTrust/sshRemoveTrust/sshSetTrust/sshAudit/sshPairResult/onSshPairRequest`（映射 Task 8 的 command 与 `ssh:pair-request` 事件）；viewer api 增 `sshSupportKey/sshPin`。

- [ ] **Step 4: 加设置页与配对弹窗**

`app.js`：设置里加「远程支持（SSH）」行 → `sshDialog()`（开关走 `sshSetEnabled`；列表渲染 `sshInfo.trust`，含「临时·剩余 X 小时」与转永久；添加表单调 `sshAddTrust`；删除调 `sshRemoveTrust`；审计弹窗调 `sshAudit`）；订阅 `onSshPairRequest` 显示三按钮弹窗并调 `sshPairResult`。

- [ ] **Step 5: 加支持端菜单与结果弹窗**

`viewer.html` menu-more 加「SSH 支持」；`viewer.js` 的 `bindCtrl` 加 `case 'ssh-pair-result'`：成功时先调 `sshPin` 写 known_hosts；**选地址**：返回的 addrs 里优先用与本机 `localAddrs` 前 3 段相同（同网段）的那条，没有就用第一条；再弹窗显示完整 ssh 命令（含 `-i`、`-p`、`UserKnownHostsFile`、`StrictHostKeyChecking=yes`）与复制按钮；失败提示原因（timeout/unsupported → 「对方版本过旧，请先升级 PP远程」）。

- [ ] **Step 6: 跑检查确认通过**

Run: `node desktop/tests/ui-check.mjs`（按脚本提示执行到 SSH 检查）
Expected: PASS

- [ ] **Step 7: 提交**

```bash
git add desktop/ui/bridge src/renderer desktop/tests/ui-check.mjs
git commit -m "feat(ssh): 界面化——设置页管理、配对确认（临时/永久）、支持端一键命令"
```

---

### Task 10: Windows 防火墙、文档与真机验收

**Files:**
- Modify: `desktop/src-tauri/src/ssh.rs`（`app_ssh_fix_firewall` 实现）
- Modify: `docs/field-notes.md`（新增 SSH 支持通道的运维说明）
- Test: 手工验收清单（见下）

**Interfaces:**
- Consumes: Task 8 的 `app_ssh_info.port`
- Produces: `app_ssh_fix_firewall` 在 Windows 上以提权方式执行
  `netsh advfirewall firewall add rule name="PP远程 SSH" dir=in action=allow program="<exe>" protocol=TCP localport=<port>`

- [ ] **Step 1: 实现防火墙命令**

PowerShell `Start-Process -Verb RunAs netsh -ArgumentList ...`；失败返回可读错误。

- [ ] **Step 2: 写文档**

`docs/field-notes.md` 增一节：文件位置、端口规则、如何撤销、常见问题（防火墙、本地网络权限、日志位置）。

- [ ] **Step 3: 真机验收（Mac ↔ win188）**
  - [ ] 两台都升级到含本功能的构建；客户机 SSH 默认开启，设置页显示端口/地址/指纹
  - [ ] Mac 远程控制 win188（临时码）→ 查看窗口菜单「SSH 支持」→ win188 弹窗选「仅本次」→ Mac 得到命令
  - [ ] 在 Mac 终端执行命令 → 进入 PowerShell → 跑 `$PSVersionTable` 正常
  - [ ] win188 设置页信任列表显示「临时·剩余 24 小时」；Mac 再连一次直接成功（免配对）
  - [ ] 在 win188 删除信任 → 新连接立刻失败；已开的终端被断开
  - [ ] 信任列表删光 → 端口不再监听（新连接被拒）；重新添加后恢复监听
  - [ ] 关掉开关或退出 App → SSH 断开；重新打开恢复
  - [ ] 配对请求到来时主窗口自动到前台（先最小化 win188 的窗口再试）
  - [ ] 换一台 Mac（不同密钥）尝试连接 → 拒绝
  - [ ] 审计列表能看到 open/close/exec 记录
  - [ ] 反向：win188 作为支持端连 Mac，进 zsh 跑 `sw_vers` 正常

- [ ] **Step 4: 提交**

```bash
git add desktop/src-tauri/src/ssh.rs docs/field-notes.md
git commit -m "feat(ssh): Windows 防火墙一键放行；补充运维文档与真机验收记录"
```

---

## 不在本计划内（M2/M3）

- WebRTC 数据通道（打洞/TURN）承载 SSH、一次性码配对、`ppdesk` CLI、`~/.ssh/config` 生成
- 信令服务器隧道、sftp/scp、file/tunnel scope、MCP
- 设备列表里的「SSH 可用」标记（与 CLI 一起做）
- UPnP 自动端口映射、IPv6 直连、NAT 类型诊断展示
