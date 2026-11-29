// 正文的 Markdown 读进来再写出去（docs/editor.md 的 E0）。
import assert from "node:assert/strict";
import { test } from "node:test";

import { UnsupportedError, normalize, toDoc, toMarkdown, unsupported } from "../src/markdown.ts";

// 照规范写法写的正文：读进来再写出去要一字不差。
const CANONICAL: Record<string, string> = {
  段落: "团队周报用表格，日期写全。\n第二行是软换行，原样留着。\n\n另一段。",
  行内样式: "**数字注明来源**和口径，*斜体*，~~删掉的~~，`api_key`，见[说明](https://example.com/a \"标题\")。",
  硬换行: "第一行\\\n第二行",
  标题: "### 三级\n\n#### 四级\n\n##### 五级\n\n###### 六级",
  无序列表: "- 第一项\n- 第二项\n  - 下一级\n  - 下一级二\n- 第三项",
  有序列表: "1. 一\n2. 二\n3. 三",
  从三开始: "3. 三\n4. 四",
  松散列表: "- 第一项\n\n- 第二项\n\n  第二项的第二段",
  待办: "- [ ] 没做\n- [x] 做完了\n- 普通项",
  引用: "> 引用一段\n>\n> - 引用里的列表\n> - 第二项",
  代码块: "```rust\nfn main() {\n    println!(\"你好\");\n}\n```",
  无语言代码块: "```\n纯文本\n```",
  分隔线: "上面\n\n---\n\n下面",
  表格: "| 指标 | 发布日 |\n| --- | --- |\n| CPI | 每月 9 日 |\n| PMI | 月末 |",
  表格对齐和样式: "| 左 | 中 | 右 | 不写 |\n| :--- | :---: | ---: | --- |\n| **粗** | `a\\|b` | 1.5 | [链接](https://example.com) |",
  表格空格子: "| 一 | 二 |\n| --- | --- |\n| | 有字 |",
  只有表头: "| 一 | 二 |\n| --- | --- |",
  列表里的表格: "- 一项\n\n  | a | b |\n  | --- | --- |\n  | 1 | 2 |",
  图片: "上面一段。\n\n![走势图](../assets/0123456789ab-走势.png)\n\n![](https://example.com/a.png \"外面的图\")",
  行内图片和附件: "见 ![图](../assets/0123456789ab-a.png) 和[季度报告.pdf](../assets/0123456789ab-季度报告.pdf)。",
  混合: "### 口径\n\n同比按上年同月算。\n\n- [ ] 核对统计局的数\n- [x] 写进周报\n\n> 来源：国家统计局\n\n```sql\nselect 1;\n```",
};

// 别的写法：读进来再写出去变成规范写法（右边）。
const NORMALIZED: [string, string, string][] = [
  ["星号列表", "* a\n* b", "- a\n- b"],
  ["加号列表", "+ a\n+ b", "- a\n- b"],
  ["下划线斜体粗体", "_斜_ __粗__", "*斜* **粗**"],
  ["缩进代码块", "    let x = 1;", "```\nlet x = 1;\n```"],
  ["波浪线围栏", "~~~py\nx = 1\n~~~", "```py\nx = 1\n```"],
  ["下划线标题降级", "标题\n----", "### 标题"],
  ["二级标题降成三级", "## 不该在正文里", "### 不该在正文里"],
  ["一级标题降成三级", "# 不该在正文里", "### 不该在正文里"],
  ["星号分隔线", "上\n\n***\n\n下", "上\n\n---\n\n下"],
  ["大写 X 的待办", "- [X] 做完", "- [x] 做完"],
  ["末尾空行", "一段\n\n\n", "一段"],
  ["多余的空行", "一段\n\n\n\n二段", "一段\n\n二段"],
  ["表格不写两边的竖线", "a | b\n--|--\n1 | 2", "| a | b |\n| --- | --- |\n| 1 | 2 |"],
  ["表格的分隔行长短", "| a | b |\n|:-----|------:|\n| 1 | 2 |", "| a | b |\n| :--- | ---: |\n| 1 | 2 |"],
  ["链接地址里的空格", "[a](<x y.pdf>)", "[a](x%20y.pdf)"],
  ["表格少了格子", "| a | b |\n| --- | --- |\n| 1 |", "| a | b |\n| --- | --- |\n| 1 | |"],
];

for (const [name, md] of Object.entries(CANONICAL)) {
  test(`规范写法一字不差：${name}`, () => {
    assert.equal(normalize(md), md);
  });
}

for (const [name, from, to] of NORMALIZED) {
  test(`换成规范写法：${name}`, () => {
    assert.equal(normalize(from), to);
    // 再来一遍不变，意思也不变。
    assert.equal(normalize(to), to);
    assert.ok(toDoc(to).eq(toDoc(from)));
  });
}

test("要转义的字不会变成格式", () => {
  for (const md of ["1\\. 不是列表", "\\- 不是列表", "\\*不是斜体\\*", "\\# 不是标题", "a\\_b\\_c"]) {
    const once = normalize(md);
    assert.equal(normalize(once), once, md);
    assert.equal(toDoc(once).childCount, 1, md);
    assert.equal(toDoc(once).firstChild?.type.name, "paragraph", md);
  }
});

test("待办记在列表项上，正文里不留方括号", () => {
  const doc = toDoc("- [ ] 没做\n- [x] 做完了\n- 普通项");
  const items = doc.firstChild!;
  assert.deepEqual(
    [0, 1, 2].map((i) => items.child(i).attrs.checked),
    [false, true, null],
  );
  assert.equal(items.child(0).textContent, "没做");
});

test("空正文是一个空段落，写回是空的", () => {
  const doc = toDoc("");
  assert.equal(doc.childCount, 1);
  assert.equal(doc.firstChild?.type.name, "paragraph");
  assert.equal(toMarkdown(doc), "");
});

test("HTML 认得出来，不让编辑；表格、图片能编辑", () => {
  assert.deepEqual(unsupported("| a | b |\n| --- | --- |\n| 1 | 2 |"), []);
  assert.deepEqual(unsupported("看图 ![图](a.png)"), []);
  assert.deepEqual(unsupported("<div>块</div>"), ["HTML"]);
  assert.deepEqual(unsupported("行内<b>粗</b>和![图](a.png)"), ["HTML"]);
  assert.deepEqual(unsupported("普通的正文，**粗体**"), []);
  // 代码块里的不算。
  assert.deepEqual(unsupported("```\n<div>| a |</div>\n```"), []);
  assert.throws(() => toDoc("| a |\n| --- |\n| <b>x</b> |"), UnsupportedError);
  assert.equal(normalize("| a |\n| --- |\n| ![图](a.png) |"), "| a |\n| --- |\n| ![图](a.png) |");
});
