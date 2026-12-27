# 参与贡献

欢迎提 issue 和 PR。需求、数据模型和接口在 [`docs/spec.md`](docs/spec.md)，技术路线在 [`docs/architecture.md`](docs/architecture.md)，改接口先改 spec，和代码放在同一个 PR。

## 提 issue

- 先搜一下有没有人提过。
- 写清楚你想做什么、实际发生了什么、怎么复现（去掉真实令牌和数据库密码）。
- 安全问题不要开公开的 issue，见 [`SECURITY.md`](SECURITY.md)。

## 提 PR

- 一个 PR 只做一件事，尽量小。描述按 PR 模板写：做了什么、跑了什么检查、哪些还没在真实环境验过。
- 用假服务测的写明是假的，没跑过的不要写“已验证”。
- 注释和文档用中文，标识符用英文。
- 新增热路径要有 `tcms bench` 基准。
- 依赖只用和 MIT 兼容的许可。`reference/` 下的仓库只参考设计，不复制代码。

提交前在本地跑和 CI 一样的检查：

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked          # 数据库测试要 PostgreSQL，连接串放在 TCMS_TEST_DATABASE_URL，没设就跳过；改了 tcms-store 再用 sqlite:<临时目录> 跑一遍

cd web/editor && npm ci && npm run typecheck && npm test && npm run check-build
```

`main` 要经 PR 合并，CI 的 `rust` 和 `editor` 两项都通过才能合并。

## 署名

用 DCO（[Developer Certificate of Origin](https://developercertificate.org/)）确认你有权提交这些内容：每个提交用 `git commit -s` 加上 `Signed-off-by` 一行。不需要签 CLA。

## 行为准则

参与本项目即同意遵守 [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)。

## 许可

提交的内容按本仓库的 [MIT 许可证](LICENSE) 发布。
