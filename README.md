# my-tty（Rust 重写版）

单二进制 Web 终端：**Rust + Tokio + Axum + Hyper** 提供 HTTP/WebSocket，服务端直接驱动 Linux PTY 与内置纯 Rust SSH 客户端；前端沿用原项目的原生 ES module 与 xterm.js DOM 渲染器，资源在编译期内嵌，运行时不依赖 Node/npm、不依赖系统 `ssh`、不依赖 OpenSSL/libssh2。

## 平台支持

- **Linux**：完整支持（PTY、cwd 自动跟随、/proc 进程清理、xattr/权限保持、systemd 单元）。
- **Windows**：支持通过 ConPTY 运行终端、HTTP/WebSocket、本地文件 API、SSH/SFTP、SSH named-pipe agent。默认 shell 为 `%ComSpec%`（通常是 `cmd.exe`），可用 `--shell "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"` 或 `pwsh.exe` 路径指定；本地文件面板以当前盘符根目录为 `/`，路径分隔符只接受 `/`。由于 Windows 没有 `/proc`，终端 `cd` 自动同步文件树（cwd 跟随）在 Windows 上不启用；SSH 远程会话的 cwd 同步不受影响。

## 技术栈与项目结构

- **HTTP/WebSocket**：`axum 0.8` / `tokio` / `tungstenite`；HTTP 响应统一带 CSP、`X-Content-Type-Options` 等安全头。
- **SSH / SFTP**：`russh 0.66`（`ring` 密码后端，curve25519-sha256、chacha20-poly1305、ed25519/ecdsa/rsa-sha2-256）与 `russh-sftp 4`。内置 `known_hosts`（含 `|1|` 哈希主机名、`@revoked`）、`~/.ssh/config` 与 ProxyJump。
- **PTY**：`portable-pty`（Unix PTY / Windows ConPTY）；Unix 登录 shell 环境按 `/etc/passwd` 与 `/etc/environment` 构造，Windows 继承系统环境并设置 `HOME`/`USERPROFILE`/`TERM`。
- **文件 API**：原子临时文件写入（0600）、保留 mode/owner/xattr、拒绝硬链接/FIFO/设备节点覆盖；gzip 压缩、tar 流式归档、UTF-8 校验。
- **依赖安全**：仅使用活跃维护的 crates；`Cargo.lock` 固定版本，OSV 批量查询当前 271 个依赖无已知漏洞（0 vulnerable）。

```text
src/
  main.rs          启动、监听器、优雅退出、维护任务
  config.rs        默认值 < 配置文件 < 环境变量 < 命令行
  auth.rs          内存登录会话、HttpOnly Cookie、一次性 WS 票据
  listener.rs      并发 TCP 连接上限、keepalive、nodelay
  http.rs          路由分发、Origin/CSRF 检查、请求体边界、静态资源
  assets.rs        编译期内嵌前端、内容版本号、gzip 预压缩
  ws.rs            WebSocket 终端/远程 SSH 弹窗、心跳、接管
  terminal.rs      PTY/SSH 会话管理、512 KiB 环形回放、cwd 同步
  pty.rs           Linux PTY 与登录 shell 环境
  util.rs          查询串解码、内容哈希、gzip
  fs/              本地文件 API：path / metadata / archive / mod
  ssh/             config / known_hosts / client / routes
web/               前端资源（xterm.js、字体、CSS、JS）
deploy/            systemd 单元
scripts/           构建、冒烟、浏览器测试脚本
tests/ bench/      回归测试与基准
```

## 构建与运行

```sh
cargo build --release --locked
./target/release/my-tty --port 7387 --password 'my-tty-please-change-this'
# 打开 http://127.0.0.1:7387/ ，在登录框输入密码

./scripts/build-release.sh          # release + lto + strip，输出 target/release/my-tty
cargo test --locked                 # 单元测试
./scripts/smoke.sh                  # 端到端：登录、文件、WebSocket+PTY、会话恢复（需要 node）
./scripts/browser-test.sh           # 浏览器回归（需要 node 与 tests/browser 依赖）
```

`--check-config` 只校验配置后退出；`--version` 打印版本。未提供 `--password` 时随机生成 24 位十六进制密码并打印到 stderr。

## 配置

优先级：**默认值 < 配置文件 < 环境变量 < 命令行**。默认读取 `./my-tty.json`（不存在则跳过）；字段、环境变量 `MYTTY_*` 与旧别名 `max_connections` / `max_sessions` / `--max-connections` / `--max-sessions` 与原项目保持一致。示例见 `my-tty.example.json`；`--help` 列出全部选项。

## 安全模型

- 除登录接口外，所有 `/api/*` 与 `/ws` 都要求有效会话或一次性票据（30 秒、用后即废、绑定登录会话）。
- 密码只保存 SHA-256 摘要并用常量时间比较；Cookie `HttpOnly; SameSite=Strict; Path=/`，仅在回环反向代理声明 `X-Forwarded-Proto: https` 时加 `Secure`。
- 每次非 GET/HEAD 请求与 WebSocket 升级都校验 `Origin`，`X-Forwarded-Host` / `X-Forwarded-Proto` 只在回环对端时信任。
- 拒绝 `TE + Content-Length`、未消费请求体、超限/截断 body；请求头 30 秒超时、读取 body 有总时限；未认证 API 立即 401/close，不读取慢速 body。
- 文件路径拒绝绝对路径、`..`、NUL、非 UTF-8 与超长组件；写入使用同目录 0600 临时文件 + 原子替换，覆盖前恢复原元数据，拒绝硬链接/非当前用户文件/fifo/目录。
- 退出信号（SIGTERM/SIGINT）停止接受新连接并回收全部 shell/SSH 会话。
- TLS 不在本程序范围内：默认只监听 `127.0.0.1`，公网访问请置于反向代理之后。

## 与原项目

前端资源、HTTP API、WebSocket 协议消息（`ready` / `gap` / `cwd` / `exit` / `error`、4001 接管码、心跳 `ping`/`pong`）、SSH 交互帧（`hostkey`、`authprompt`）保持兼容，可直接复用原浏览器测试与脚本。许可证见 `LICENSE`，第三方声明见 `THIRD_PARTY_NOTICES.md`。
