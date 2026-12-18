# my-tty (Rust rewrite)

Single-binary web terminal rewritten from Zig to Rust. The server uses **Tokio + Axum + Hyper** for HTTP/WebSocket, drives Linux PTYs directly, and includes a pure-Rust SSH/SFTP client (no system `ssh`, no OpenSSL/libssh2). Frontend assets are reused unchanged from the original project and embedded at compile time (no Node/npm at runtime).

## Platform support

- **Linux**: full support (PTY, automatic cwd tracking, `/proc` process cleanup, xattr/permission preservation, systemd unit).
- **Windows**: terminal via ConPTY, HTTP/WebSocket, local file API, SSH/SFTP and OpenSSH named-pipe agent. Default shell is `%ComSpec%` (`cmd.exe`); pass `--shell` to use PowerShell/pwsh. The local file panel maps `/` to the current drive root and only accepts `/` as separator. Automatic terminal-cwd tracking is unavailable on Windows (no `/proc`); remote SSH cwd tracking still works.

## Stack & layout

- **HTTP/WebSocket**: Axum 0.8, Tokio, Tungstenite; unified CSP and security headers on every response.
- **SSH/SFTP**: russh 0.66 with the `ring` backend (curve25519-sha256, chacha20-poly1305, ed25519/ecdsa/rsa-sha2-256) and russh-sftp 4; in-process `known_hosts` (`|1|` hashed hosts, `@revoked`), `~/.ssh/config`, ProxyJump, key/passphrase/agent auth.
- **PTY**: portable-pty (Unix PTY / Windows ConPTY); Unix builds the login-shell environment from `/etc/passwd` and `/etc/environment`, Windows inherits the system environment and sets `HOME`/`USERPROFILE`/`TERM`.
- **File API**: atomic 0600 temp write, permission/owner/xattr preservation, hardlink/FIFO/device overwrite guards, gzip, streaming tar, UTF-8 validation.
- **Dependency hygiene**: pinned `Cargo.lock`, widely used actively maintained crates; OSV batch check of the current dependency graph (271 packages) reports 0 known vulnerabilities.

```
src/
  main.rs        startup, listener, graceful shutdown, maintenance
  config.rs      defaults < config file < env < CLI
  auth.rs        in-memory sessions, HttpOnly cookie, one-time WS tickets
  listener.rs    TCP connection cap, keepalive, nodelay
  http.rs        routing, Origin/CSRF checks, body guards, static assets
  assets.rs      compile-time embedded assets, content versions, gzip
  ws.rs          WebSocket terminal/SSH prompts, heartbeat, takeover
  terminal.rs    PTY/SSH session manager, 512 KiB ring replay, cwd sync
  pty.rs         Linux PTY and login shell environment
  util.rs        query decoding, content hash, gzip
  fs/            local file API: path / metadata / archive / mod
  ssh/           config / known_hosts / client / routes
web/             embedded frontend assets
deploy/          systemd unit
scripts/ tests/ bench/
```

## Build & run

```sh
cargo build --release --locked
./target/release/my-tty --port 7387 --password 'my-tty-please-change-this'
# open http://127.0.0.1:7387/ and log in

./scripts/build-release.sh    # release + lto + strip -> target/release/my-tty
cargo test --locked           # unit tests
./scripts/smoke.sh            # end-to-end smoke (needs node)
./scripts/browser-test.sh     # browser regression (needs node)
```

Configuration precedence and keys match the original project; see `my-tty.example.json`, `--help`, and `--check-config`. `--version` prints the version. Without `--password` a random 24-hex password is generated and printed to stderr.

## Security model

- Every `/api/*` and `/ws` requires a valid session or a 30-second single-use ticket bound to a login session.
- Password is kept only as a SHA-256 digest and compared in constant time; cookie is `HttpOnly; SameSite=Strict; Path=/`, with `Secure` only when a loopback reverse proxy sets `X-Forwarded-Proto: https`.
- `Origin` is checked on every non-GET/HEAD request and WebSocket upgrade; forwarded headers are trusted only from loopback peers.
- Rejects `TE + Content-Length`, unexpected request bodies, oversized/truncated bodies; 30-second request-header timeout and overall body deadlines; unauthenticated API rejects immediately with 401/close without reading slow bodies.
- File paths reject absolute paths, `..`, NUL, non-UTF-8 and overlong components; writes use same-directory 0600 temp files + atomic replace, preserve metadata, and refuse hardlinked/foreign-owned/FIFO/directory targets.
- SIGTERM/SIGINT stop accepting and reap all PTYs/SSH sessions.
- TLS is out of scope: bind to loopback and terminate TLS at an external reverse proxy.
