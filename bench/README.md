# 基准

先在测试环境启动 my-tty，并在它的 `~/.ssh/config` 里准备一个能密码登录的别名，然后：

```sh
BASE=http://127.0.0.1:8099 \
MYTTY_PASSWORD=... \
SSH_ALIAS=test-local \
SSH_PASSWORD=... \
./scripts/bench.sh
```

`terminal.mjs` 测 10 MiB 终端输出；`sftp.mjs` 测 2 MiB 上传/下载。输出是 JSON，便于和上一次结果比较。
