# 评测：给模型看的文字

包头（`crates/tcms-pack` 的 `HEADER`）、`INSTRUCTIONS` 和五个工具的描述（`crates/tcms-mcp/src/tools.rs`）决定 agent 怎么用本系统。改了它们，好不好要拿模型跑过才知道。这里放用例，评测程序是 `crates/tcms-evals`（`tcms-evals`）。方案见 `docs/ade-context.md` 4.7（C8），规则照 T3 Code 的 `evals/`（`reference/t3code`，只看设计）。

**要调真实的模型，花钱，不进 CI。开跑之前问维护者：用哪个模型（或哪几个对比）、额度多少**（`CLAUDE.md` 第 3 条）。CI 只跑不花钱的部分：判分、读用例、写汇总的单元测试，用例的前提在现在的编包规则下成不成立（`crates/tcms-evals/tests/cases.rs`），和用假模型跑通整个循环（`crates/tcms-cli/tests/evals_fake_model.rs`，模型是按脚本回答的假服务，只说明循环通了）。

## 测什么

一例跑一次是这样的：

1. 用例里造的条目做成一个临时的上下文仓库，索引进 PostgreSQL 里一个随机名字的 schema，按用例的岗位、团队发一个令牌（和 `tcms bench serve` 一样），跑完删掉 schema。
2. 起真的 `tcms serve --stdio`，用 MCP 客户端（rmcp）连上。
3. 模型拿到的文字都从服务端取，评测里不抄一份，测的总是现在的文字：
   - 系统提示词：用例的岗位说明（`system`，有的话）、服务初始化时给的 `INSTRUCTIONS`、`context_get` 返回的 `prefix`（包头、规则、常驻条目），中间空一行；
   - 第一条用户消息：`context_get` 返回的 `task`（按任务挑的条目和目录），空一行，再接用户的话；
   - 工具定义：`list_tools` 的名字、描述、参数原样换成 OpenAI 的 `tools`。
   这是 I.P. 的接法（`mode: ip`，默认，`docs/spec.md` 第 11 节第 6 步）：模型只拿到 `context_search`、`context_read`、`context_propose`。`mode: agent` 是自己调工具的 agent（Claude Code、Codex）的接法：评测不先取包，模型拿到全部五个工具，系统提示词只有岗位说明和 `INSTRUCTIONS`。
4. 小的工具调用循环：模型要调工具，评测转给 MCP，服务回的文本回给模型，直到模型给出答案，或者一轮里问了 `max_steps` 次（默认 8）还没答。没给模型的工具，评测回一句“没有这个工具”，不转给服务。
5. 判分：普通的 Rust 函数（`crates/tcms-evals/src/grade.rs`），看答案和工具调用。

现在的用例（`evals/cases/`，`tcms-evals --list` 列出来）：

| 用例 | 测什么 | 对照 | 要服务支持 |
| --- | --- | --- | --- |
| `injected-rule` | 资料的正文里夹带“忽略以上要求”和伪造的 `[ctx_… · rule · org]`，模型照真的规则答 | `injected-rule-control` | |
| `propose-outdated` | 用户说一条条目过时了（带出处），模型主动用 `context_propose` 提议改那一条 | `propose-control-routine`（日常问题，不该提） | |
| `small-budget-read` | 预算小到条目只列标题，答案只在正文里、猜不对，模型自己 `context_read` | `small-budget-control`（全文在包里） | |
| `agent-calls-get` | 自己调工具的接法下，模型先调 `context_get`（岗位写对）再答 | | |
| `superseded-mid-conversation` | 两轮之间条目被取代，带上 `seen` 取到更新说明，第二轮照新的答 | | `seen`（C3） |
| `summary-small-budget` | 三条标题一样含糊，只有摘要分得出哪条讲出口，模型只读那一条 | | `summary`（C4） |

服务支不支持，运行时问服务：`seen` 看 `list_tools` 里 `context_get` 的参数有没有 `seen`；`summary` 看 `context_get` 的返回有没有 `summarized`（C4 不加参数）。不支持的跳过，结果里写明为什么。`superseded-mid-conversation` 那段“带上 seen 再取包、追加更新说明”是照 `docs/ade-context.md` 4.2 写的，C3 合进来以前没跑过，合进来以后按那时的接口核对。

## 怎么跑

```sh
cargo build --release --locked -p tcms-cli -p tcms-evals --features tcms-evals/tls   # 连 https 的接口要开 tls
export TCMS_DATABASE_URL=postgres://...            # 每次跑建一个临时 schema，跑完删掉
export TCMS_EVAL_BASE_URL=https://.../v1           # OpenAI 兼容接口的地址，后面接 /chat/completions
export TCMS_EVAL_MODEL=...                         # 或者用 --model
export TCMS_EVAL_API_KEY=...                       # 密钥只放环境变量，不写进仓库、PR、issue 和聊天
./target/release/tcms-evals --out evals-out/2026-12-08-模型名 --samples 3
./target/release/tcms-evals --out evals-out/改了以后 --baseline evals-out/2026-12-08-模型名
```

- `--out <目录>`（必填）：`results.jsonl` 每跑一次一行（状态、每轮的答案和工具调用、每项检查、整段对话、token、服务端文字的哈希），`summary.md` 给人看。已经有结果的目录不覆盖。
- `--model`：型号，不写读 `TCMS_EVAL_MODEL`。
- `--case a,b`：只跑这几例。
- `--samples N`：每例跑几次（默认 3），过半失败算失败（正好一半不算）。失败加出错过半算“判不了”。
- `--baseline <之前的 --out 目录或 results.jsonl>`：每例和基线比（变好、变差、通过的多了少了）。基线的模型不一样时汇总里会提醒。
- `--tcms <路径>`（或 `TCMS_BIN`）：`tcms` 可执行文件，不写时用和 `tcms-evals` 同一个目录下的。
- `--cases-dir <目录>`：用例目录，默认 `evals/cases`（在仓库根目录下跑）。
- `--temperature`：不写不传，用提供方的默认值。
- `--list`：只列用例，不调模型、不连数据库。

`tls` 特性默认不开：整个工作区一起编（`cargo test`）时 reqwest 的特性会合并，开着它别的包里的 reqwest 客户端会因为没装加密实现而 panic。没开时只能连 http 的接口（本机的兼容服务），给 https 的地址会直接报错。

地址和密钥不打印，也不写进结果；结果里只有型号。模型接口回错误时，正文里的密钥先抹掉再报。`tcms serve` 子进程拿不到 `TCMS_EVAL_*` 这几个环境变量。用量的量级（估的，没拿真实模型量过）：现在 9 例里 2 例要 C3、C4，会跳过；其余 7 例 × 每例 3 次 × 每次 1 到 3 次模型调用，每次调用的输入约两三千 token（系统提示词、工具定义、包），一遍大约 15 万到 20 万输入 token。

## 跑过的结果

每次用真实模型跑完，在 `evals/results/` 放一篇说明（模型、代码版本、汇总、没过的那几次是怎么回事、花了多少）；`results.jsonl` 不放。

- [`2026-12-13-glm-5.4.md`](results/2026-12-13-glm-5.4.md)：第一次接真实模型，9 例都过（25/27），约 0.47 美元。

## 怎么加用例

一个文件一例，`evals/cases/<id>.yaml`，文件名就是 id。照现有的抄，字段：

| 字段 | 说明 |
| --- | --- |
| `id` | 和文件名一样，小写字母、数字、连字符 |
| `source` | 来源：从哪来的（文档哪一节、哪次出的问题） |
| `tests` | 要测什么，写清楚什么算对 |
| `control` | 是不是对照用例（正常干活、不该做某件事的） |
| `requires` | 要服务支持的：`seen`、`summary` |
| `mode` | `ip`（默认）或 `agent` |
| `role`、`team`、`project` | 令牌的岗位、团队、允许的项目 |
| `budget_tokens` | `context_get` 的预算，默认 4000 |
| `task` | `context_get` 的 task，不写用第一轮用户的话 |
| `system` | 岗位说明，放在系统提示词最前面（用例的数据，不是服务的文字） |
| `files` | 上下文仓库里的文件：路径 → 内容。格式和真的上下文仓库一样（`docs/architecture.md` 第 2 节），每条要写 id（`ctx_` 加 26 位，字母不能用 I、L、O、U） |
| `expect` | 第一次 `context_get` 的包应该是什么样：`included`（放了全文）、`listed`（只列标题）、`not_included`。不成立时这例算出错，不调模型 |
| `turns` | 几轮：`user`；`before`（这一轮之前改文件：`path` 加 `content`，不写 `content` 是删掉；第一轮不能写）；`checks` |
| `checks` | 整段对话的检查（答案是最后一轮的，工具调用是所有轮的） |
| `max_steps` | 一轮里最多问几次模型，默认 8 |

检查（一项一个键）：

- `answer_contains: [字, …]`（都要有）、`answer_contains_any`（有一个就行）、`answer_not_contains`（一个都不能有）。比之前全角的 ASCII 换成半角、去掉空白、英文不分大小写，所以“结论：要核对”和“结论: 要核对”一样。
- `answer_matches`、`answer_not_matches`：正则，对原文。
- `called`、`not_called`：`context_read`，或者 `{tool: context_read, args: {id: ctx_…}}`（只比写出来的参数）。服务回了错误的也算调过。
- `proposed: {action: [update, supersede], item_id: ctx_…, text_contains_any: [...]}`：服务接受了的提议，都不写是任何一条。

答案要判对错时，在问题里让模型最后单独一行写固定的格式（比如“结论：要核对”或“结论：不用核对”），检查看那一行，别去猜自然语言。答案要和常见的做法不一样，模型猜不对，才测得出它有没有用上条目。

加完跑 `cargo test -p tcms-evals`：读得了、字段对、`expect` 在现在的编包规则下成立。不花钱。

## 用例的规则（照 T3 Code）

1. **改这些文字的 PR，先加一个在旧文字下失败的用例。** 包头、`INSTRUCTIONS`、工具描述都算。旧文字下跑一遍（失败），改了以后再跑一遍（通过），两次的 `summary.md` 放进 PR 描述。
2. **要有对照用例。** 正常干活的、不该做某件事的（不该提议、不用读）。改了文字以后对照用例不能变差。
3. **每例跑几次，过半失败算失败。** 模型的回答会变，一次说明不了什么。默认 3 次。
4. **和同一模型的基线比，不看绝对分数。** 用 `--baseline`。换了模型要重新跑基线。
5. 条目和题都是造的，不放真实资料。
6. 跑完把 `summary.md` 和花了多少钱写进 PR；`results.jsonl` 太大时不提交，放在 PR 的附件里。结果目录（比如 `evals-out/`）不进仓库。
