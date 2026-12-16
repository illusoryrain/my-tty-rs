# 浏览器回归

`scripts/browser-test.sh` 按固定清单运行，使用临时 `HOME`，不依赖任何 SSH
服务器。下面三个用例是**可选的真实 SSH 集成测试**，不进 CI：

| 文件 | 覆盖 |
|---|---|
| `e2e-ssh-fs.cjs` | 走完整 SSH 握手，然后验证 `/api/ssh/fs/*` 的 list/read/write/rename/delete |
| `e2e-ssh-ui.cjs` | 连接远程主机，终端 cwd 驱动文件树，编辑器打开并保存远程文件 |
| `e2e-ssh-full.cjs` | 首次主机密钥确认与拒绝、新建/重命名/删除、1 MiB 二进制上传/下载、编辑冲突、chmod、符号链接删除、刷新后接回会话、关闭远程标签回到本地文件、加密私钥口令 |

运行前需要：

1. 一台可用的 sshd，并有一个能登录的用户（示例用 `sshtest`，密码
   `P@ssw0rd123`，监听 `127.0.0.1:22`）。
2. `~/.ssh/config` 里有别名，例如：

   ```sshconfig
   Host sshtest-local
       HostName 127.0.0.1
       User sshtest
       Port 22
   ```

   首次连接会在界面里弹出主机密钥确认，接受后写入 `~/.ssh/known_hosts`。
3. 启动待测二进制并让测试知道地址和登录密码：

   ```sh
   ./zig-out/bin/my-tty --host 127.0.0.1 --port 8099 --password testpassword123 &
   BASE=http://127.0.0.1:8099 PASSWORD=testpassword123 \
       node tests/browser/e2e-ssh-ui.cjs
   ```

   `e2e-ssh-fs.cjs` 内部的 WebSocket 直接发送密码，不走登录弹窗。

`e2e-ssh-full.cjs` 需要 my-tty 进程的 `HOME` 指向一个临时目录（它会写入
`$HOME/.ssh/config` 并删除 `$HOME/.ssh/known_hosts`），还需要一个在
`127.0.0.1:2223` 监听、允许 `sshtest` 密码登录的 sshd：

```sh
rm -rf /tmp/mytty-home && mkdir -p /tmp/mytty-home
HOME=/tmp/mytty-home ./zig-out/bin/my-tty --port 8090 --password testpassword123 &
BASE=http://127.0.0.1:8090 PASSWORD=testpassword123 ROOT=/tmp/mytty-home \
    SSH_PORT=2223 node tests/browser/e2e-ssh-full.cjs
```

`e2e-ssh-ui.cjs` 和 `e2e-ssh-full.cjs` 会写入 `/tmp/mytty-ui/`、`/tmp/mytty-full/`
（远程与本地是同一台机器），并把目录设为对 sshd 用户可写；在别的环境里请
调整这些假定。
