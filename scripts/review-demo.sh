#!/usr/bin/env bash
# 搭一个演示用的审核页：造一个小上下文仓库、发两个令牌、起 tcms serve、让 agent 提 4 条提议。
# 然后可以自己在浏览器里点，或者用 scripts/review-walk.js 自动点一遍。
#
#   TCMS_DATABASE_URL=postgres://... scripts/review-demo.sh [目录] [端口]
#
# 用 schema tcms_demo（每次先用 psql 删掉重建；环境变量 TCMS_DEMO_SCHEMA 可以换一个），目录默认 ./tcms-demo（每次清空），
# 端口默认 7351。
# Ctrl-C 停服务。演示用的令牌写在目录里的 reviewer.txt、reviewer2.txt、agent.txt。
set -euo pipefail

: "${TCMS_DATABASE_URL:?要先设 TCMS_DATABASE_URL}"
DIR=${1:-./tcms-demo}
PORT=${2:-7351}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TCMS=${TCMS_BIN:-$ROOT/target/debug/tcms}
[ -x "$TCMS" ] || (cd "$ROOT" && cargo build -q -p tcms-cli)

rm -rf "$DIR"
mkdir -p "$DIR/repo"
DIR=$(cd "$DIR" && pwd)
SCHEMA=${TCMS_DEMO_SCHEMA:-tcms_demo}
export TCMS_SCHEMA=$SCHEMA TCMS_REPO=$DIR/repo TCMS_ACTOR=demo TCMS_GIT_EMAIL=review@example.com

# 上下文仓库：一条规则、两条事实（一条过了复核日期）、一条团队的流程（也过了复核日期）。
cd "$DIR/repo"
git init -q
git config user.name demo
git config user.email demo@example.com
mkdir -p org role-macro team-research
printf 'teams:\n  research:\n    roles: [macro]\n' > teams.yaml
printf '## 数字要有来源\n<!-- ctx id=ctx_01JDX4M6Q8AAAAAAAAAAAAAAAA kind=rule -->\n所有数字注明来源。\n' > org/规矩.md
printf '# 数据源\n\n## 宏观数据从哪里取\n<!-- ctx id=ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC kind=fact tags="数据, 口径" -->\nCPI 用国家统计局的数。\n\n## PMI 的口径\n<!-- ctx id=ctx_01JDX4M6Q8BBBBBBBBBBBBBBBB kind=fact review_by=2026-10-01 owner=alice -->\nPMI 指官方制造业 PMI。\n' > role-macro/数据源.md
printf '## 周报用表格\n<!-- ctx id=ctx_01JDX4M6Q8DDDDDDDDDDDDDDDD kind=procedure review_by=2026-11-01 -->\n周报用表格，日期写全。\n' > team-research/周报.md
# 编辑器按块显示用的：几种块都有，最后一条有表格（编辑器第一版表示不了，显示原文）。
cat > role-macro/口径.md <<'MD'
## 同比怎么算
<!-- ctx id=ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE kind=rule -->
同比按**上年同月**算，*不用*环比折算。

### 例外

- 春节月份看 1、2 月合计
- 有调整的序列用调整后的
  - 写明是哪一版

> 来源：国家统计局《统计指标解释》

## 周报前要做的
<!-- ctx id=ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF kind=procedure -->
1. 核对统计局的数
2. 跑一遍 `ip data pull`

- [x] 写进周报
- [ ] 发给组里

```sql
select period, value from cpi order by period desc limit 3;
```

---

见[统计局的说明](https://www.stats.gov.cn)。

## 常用指标
<!-- ctx id=ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG kind=reference -->
| 指标 | 发布日 |
| --- | --- |
| CPI | 每月 9 日 |
MD
# 宏观岗位的记忆 16 条（“可以整理的”用）：三组说的是同一件事（3 条、2 条、2 条），其余互不相近。
# 一次最多归档 16 / 5 向上取整 = 4 条，三组都合并正好 4 条。
memory() { printf '## %s\n<!-- ctx id=ctx_01JDX4M6Q8M0000000000000%s kind=memory -->\n%s\n\n' "$2" "$1" "$3"; }
{
  printf '# 记忆\n\n'
  memory 01 '海关进出口数据在哪下载' '海关总署官网的数据在线查询。'
  memory 02 '海关进出口数据的下载地址' '海关总署网站，统计数据栏目。'
  memory 03 '进出口数据从海关下载' '每月中旬更新。'
  memory 04 '会议纪要发到群里' '会后当天发。'
  memory 05 '会议纪要要发到群里' '发到研究组的群。'
  memory 06 '每周例会改到周二' '上午十点。'
  memory 07 '例会改在周二' '原来是周一。'
  memory 08 '王经理喜欢先看结论' '汇报先写结论再写过程。'
  memory 09 '季度汇报用横版幻灯片' '模板在共享盘。'
  memory 10 '客户名单放在共享盘' '只读，改的话找销售。'
  memory 11 '报销单每月 25 日前交' '过了算下个月。'
  memory 12 '新人入职先开通账号' '找 IT 开通邮箱和数据库。'
  memory 13 '节假日值班表找行政' '每个假期前一周发。'
  memory 14 '图表配色用公司模板' '不要用默认配色。'
  memory 15 '打印机在三楼东侧' '彩色的在四楼。'
  memory 16 '出差住宿标准问行政' '一线城市另算。'
} > role-macro/记忆.md
git add -A
git commit -qm init
cd "$DIR"

command -v psql >/dev/null || { echo "要用 psql 删掉旧的 schema $SCHEMA"; exit 1; }
psql "$TCMS_DATABASE_URL" -qc "DROP SCHEMA IF EXISTS $SCHEMA CASCADE" 2>/dev/null
"$TCMS" reindex >/dev/null
secret() { python3 -c 'import json,sys; print(json.load(sys.stdin)["secret"])'; }
"$TCMS" token add --name "I.P. 宏观" --role macro --json | secret > agent.txt
"$TCMS" token add --reviewer --name "王审核" --json | secret > reviewer.txt
# 第二个审核的人：两个人同时改一条（scripts/collab-walk.js）用。
"$TCMS" token add --reviewer --name "李审核" --json | secret > reviewer2.txt

"$TCMS" serve --listen "127.0.0.1:$PORT" > serve.log 2>&1 &
SERVER=$!
trap 'kill $SERVER 2>/dev/null' EXIT INT TERM
for _ in $(seq 50); do
  curl -sf "http://127.0.0.1:$PORT/healthz" >/dev/null && break
  sleep 0.2
done

# agent 经 HTTP 的 MCP 提 4 条：改一条、新建一条和现有的相近、新建一条、归档一条。
propose() {
  curl -sf "http://127.0.0.1:$PORT/mcp" \
    -H "Authorization: Bearer $(cat agent.txt)" \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"context_propose\",\"arguments\":$1}}" \
    | python3 -c 'import json,sys; r=json.load(sys.stdin)["result"]; print(r["structuredContent"]["proposal_id"], r["structuredContent"]["title"])'
}
propose '{"action":"update","item_id":"ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC","draft":{"body":"CPI、PPI 都用国家统计局的数，周报里注明。"},"reason":"PPI 也是统计局的","evidence":["2026-11 周报第 3 段"]}'
propose '{"action":"create","draft":{"title":"宏观数据该从哪里取","body":"统一走 Finance Macro Data API，接口里有统计局和 FRED。","kind":"fact","tags":["数据"]},"reason":"新接口上线了"}'
propose '{"action":"create","draft":{"title":"CPI 发布日","body":"每月 9 日到 10 日之间，统计局官网公布。\n\n- 遇节假日顺延"},"reason":"大家老问","evidence":["https://www.stats.gov.cn"]}'
propose '{"action":"archive","item_id":"ctx_01JDX4M6Q8DDDDDDDDDDDDDDDD","reason":"周报改成图表了"}'

echo
echo "审核页：http://127.0.0.1:$PORT/review"
echo "审核的人的令牌（登录用）：$(cat reviewer.txt)"
echo "自动点一遍：node scripts/review-walk.js http://127.0.0.1:$PORT $DIR/reviewer.txt $DIR/agent.txt"
echo "Ctrl-C 停服务"
wait $SERVER
