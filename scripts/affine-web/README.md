# AFFiNE 网页版的端到端测试架子（乙的 S0）

用官方 AFFiNE 网页版在无头浏览器里点一遍第一版要的流程，中间夹一层代理录下网页版真正发出的请求。现在对着官方 AFFiNE 跑；以后对着我们的服务端跑同一份。说明、结果和录到的请求见 [`docs/affine-server-rust.md`](../../docs/affine-server-rust.md) 第 8 节。

- `start-affine.sh`：Docker 里起官方 AFFiNE（版本钉死），建管理员账号。
- `proxy.js`：录请求的反向代理。
- `flow.js`：流程脚本。要装 Playwright 和 Chromium。

账号的邮箱和密码只从环境变量 `AFFINE_TEST_EMAIL`、`AFFINE_TEST_PASSWORD` 来，不写进仓库。
