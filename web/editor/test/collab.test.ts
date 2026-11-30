// 多人同时改（docs/editor.md E5）：播种、从 Yjs 文档转回 Markdown、两份文档互相同步以后一样。
// 连服务端、两个浏览器同时改在 scripts/collab-walk.js 里测。
import assert from "node:assert/strict";
import { test } from "node:test";

import * as Y from "yjs";
import { yXmlFragmentToProseMirrorRootNode, prosemirrorToYXmlFragment } from "y-prosemirror";

import { FRAGMENT, contentMeta, fragmentMarkdown, metaOf, seed } from "../src/collab.ts";
import { normalize, toDoc } from "../src/markdown.ts";
import { schema } from "../src/schema.ts";

const SAMPLES = [
  "",
  "一段。",
  "### 小标题\n\n- 甲\n  - 乙\n- [ ] 待办\n- [x] 做完\n\n1. 一\n2. 二",
  "> 引用 **粗** *斜* ~~删~~ `码` [链接](https://example.com \"说明\")\n\n```sql\nselect 1;\n```\n\n---",
  "| 指标 | 来源 |\n| --- | --- |\n| CPI | 统计局 |",
  "见[同比怎么算](ctx://item/ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE)。\n\n![图](assets/3f2a9c01b7de-图.png)\n\n第一行  \n第二行",
];

test("播种以后转回 Markdown 和原文一样（规范写法）", () => {
  for (const md of SAMPLES) {
    const ydoc = new Y.Doc();
    seed(ydoc, md, { title: "t", tags: [], review_by: "", kind: "fact", owner: "" });
    assert.equal(fragmentMarkdown(ydoc), normalize(md), md);
  }
});

test("属性放在 meta 里（类型、负责人也在）", () => {
  const ydoc = new Y.Doc();
  const meta = { title: "同比怎么算", tags: ["口径", "数据"], review_by: "2027-01-01", kind: "rule", owner: "研究部" };
  seed(ydoc, "x", meta);
  assert.deepEqual(metaOf(ydoc), meta);
  assert.deepEqual(contentMeta(ydoc), meta);
  assert.deepEqual(metaOf(new Y.Doc()), { title: "", tags: [], review_by: "", kind: "", owner: "" });
  // 之前播的种里没有类型、负责人：回答 save 时不带，服务端照旧。
  const old = new Y.Doc();
  old.getMap("meta").set("title", "t");
  assert.deepEqual(contentMeta(old), { title: "t", tags: [], review_by: "" });
});

test("两个人各改一处，互相同步以后两边一样，两处改动都在", () => {
  const a = new Y.Doc();
  seed(a, "第一段。\n\n第二段。", { title: "t", tags: [], review_by: "", kind: "fact", owner: "" });
  const b = new Y.Doc();
  Y.applyUpdate(b, Y.encodeStateAsUpdate(a));
  // 各自在编辑器里改（这里直接改 ProseMirror 文档再写回 Yjs）。
  const edit = (d: Y.Doc, f: (md: string) => string) => {
    const frag = d.getXmlFragment(FRAGMENT);
    const now = yXmlFragmentToProseMirrorRootNode(frag, schema);
    const next = toDoc(f(fragmentMarkdown(d)));
    assert.ok(now);
    d.transact(() => {
      // 和 y-prosemirror 的绑定一样，按差异写回（不是整份替换）。
      prosemirrorToYXmlFragment(next, frag);
    });
  };
  const sa = Y.encodeStateVector(a);
  const sb = Y.encodeStateVector(b);
  edit(a, (md) => md.replace("第一段。", "第一段，甲改的。"));
  edit(b, (md) => md.replace("第二段。", "第二段，乙改的。"));
  Y.applyUpdate(b, Y.encodeStateAsUpdate(a, sb));
  Y.applyUpdate(a, Y.encodeStateAsUpdate(b, sa));
  assert.equal(fragmentMarkdown(a), fragmentMarkdown(b));
  assert.ok(fragmentMarkdown(a).includes("甲改的"), fragmentMarkdown(a));
  assert.ok(fragmentMarkdown(a).includes("乙改的"), fragmentMarkdown(a));
});
