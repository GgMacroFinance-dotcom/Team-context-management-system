// 正文读进来、写回去要多久：100 条，每条约 1 千字，各种块轮着来。不进 CI 门槛，数记在 docs/editor.md。
//
//   npm run bench
import { performance } from "node:perf_hooks";

import { diffMarkdown } from "../src/diff.ts";
import { toDoc, toMarkdown } from "../src/markdown.ts";

function body(seed: number): string {
  const parts: string[] = [];
  for (let i = 0; i < 12; i++) {
    const k = seed * 100 + i;
    switch (i % 6) {
      case 0:
        parts.push(`### 第 ${k} 节`);
        break;
      case 1:
        parts.push(`团队在周报里用表格，日期写全，**数字注明来源**和口径，\`api_${k}\` 见[说明](https://example.com/${k})。同比按上年同月算，环比按上月算。`);
        break;
      case 2:
        parts.push(`- 列表项 ${k}\n  - 下一级 ${k}\n- [ ] 待办 ${k}\n- [x] 做完 ${k}`);
        break;
      case 3:
        parts.push(`> 引用第 ${k} 句，来源：国家统计局。`);
        break;
      case 4:
        parts.push(`\`\`\`sql\nselect * from t where id = ${k};\n\`\`\``);
        break;
      default:
        parts.push(`1. 第一步 ${k}\n2. 第二步 ${k}`);
    }
  }
  return parts.join("\n\n");
}

const bodies = Array.from({ length: 100 }, (_, i) => body(i));
const chars = bodies.reduce((n, b) => n + [...b].length, 0);
const runs: number[] = [];
for (let r = 0; r < 30; r++) {
  const t = performance.now();
  for (const b of bodies) toMarkdown(toDoc(b));
  runs.push(performance.now() - t);
}
runs.sort((a, b) => a - b);
const pct = (p: number) => runs[Math.min(runs.length - 1, Math.floor(runs.length * p))].toFixed(1);
console.log(`100 条（共 ${chars} 字）读进来再写回去：中位数 ${pct(0.5)} 毫秒，p95 ${pct(0.95)} 毫秒（30 遍，含前几遍的预热）`);

// 提议的差异（E4）：每条改一句、加一段，100 条都比一遍（一页上 100 条都有提议时打开要算这么多）。
const changed = bodies.map((b, i) => `${b.replace("环比按上月算", `环比按上月算，第 ${i} 条改过`)}\n\n新加的一段 ${i}。`);
const diffRuns: number[] = [];
for (let r = 0; r < 30; r++) {
  const t = performance.now();
  for (let i = 0; i < bodies.length; i++) diffMarkdown(bodies[i], changed[i]);
  diffRuns.push(performance.now() - t);
}
diffRuns.sort((a, b) => a - b);
const dpct = (p: number) => diffRuns[Math.min(diffRuns.length - 1, Math.floor(diffRuns.length * p))].toFixed(1);
console.log(`100 条提议和现在的比出差异：中位数 ${dpct(0.5)} 毫秒，p95 ${dpct(0.95)} 毫秒（30 遍）`);
