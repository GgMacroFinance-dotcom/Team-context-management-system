// 提议在编辑器里显示成差异（docs/editor.md E4）：把现在的正文和提议的正文都读成块，合成一份只读的文档，
// 删掉的标红划线、加上的标绿。
//
// - 先按顶层的块比（最长公共子序列），一样的块照常显示。
// - 一段删掉、一段加上，而且两边是同一种块（同样的属性）时配成一对：
//   - 段落、标题、代码这种有字的块，按字比，合成一块，删掉的字和加上的字都在里面；
//   - 列表、列表项、引用、表格往里面一层接着比（表格只到行，一行里改了哪格整行算删了再加）；
//   - 别的整块算删了再加。
// - 太大的（两边的块数或字数乘起来太多）不细比，整块算删了再加，免得卡住页面。
//
// 只算位置，不碰 DOM，在 Node 里测（test/diff.test.ts）；`showDiff`（main.ts）拿结果加装饰显示。

import { Fragment, type Node } from "prosemirror-model";

import { toDoc } from "./markdown.ts";

export type Change = "added" | "removed";

/** 合起来的文档里的一段：`from`、`to` 是文档里的位置。`block` 为真时是整块（节点装饰），否则是一段字（行内装饰）。 */
export interface Mark {
  from: number;
  to: number;
  change: Change;
  block: boolean;
}

export interface Diffed {
  doc: Node;
  marks: Mark[];
  /** 两边一样。 */
  same: boolean;
}

/** 往里面一层接着比的块。 */
const NESTED = new Set(["bullet_list", "ordered_list", "list_item", "blockquote", "table"]);
/** 块数乘起来超过这个就不细比。 */
const MAX_BLOCK_CELLS = 250_000;
/** 一对有字的块，字数乘起来超过这个就整块算删了再加。 */
const MAX_TEXT_CELLS = 1_000_000;

/** 比两份 Markdown 正文。表示不了的写法照 `toDoc` 抛 `UnsupportedError`。 */
export function diffMarkdown(before: string, after: string): Diffed {
  return diffDocs(read(before), read(after));
}

/** 空的正文没有块（`toDoc` 会给一个空段落，比的时候会多出一块空的）。 */
function read(md: string): Node {
  const doc = toDoc(md);
  return md.trim() ? doc : doc.type.create(doc.attrs, Fragment.empty);
}

export function diffDocs(before: Node, after: Node): Diffed {
  const marks: Mark[] = [];
  // 文档的内容从位置 0 开始。
  const content = mergeChildren(before.content, after.content, 0, marks);
  return { doc: after.type.create(after.attrs, content), marks, same: marks.length === 0 };
}

type Op<T> = { op: "same"; a: T; b: T } | { op: "removed"; a: T } | { op: "added"; b: T };

/** 最长公共子序列，按 `key` 比。太大时返回 null。 */
function lcs<T>(a: T[], b: T[], key: (x: T) => string, max: number): Op<T>[] | null {
  const n = a.length;
  const m = b.length;
  // 两头一样的先拿掉，中间的才要表。
  let start = 0;
  while (start < n && start < m && key(a[start]) === key(b[start])) start++;
  let endA = n;
  let endB = m;
  while (endA > start && endB > start && key(a[endA - 1]) === key(b[endB - 1])) {
    endA--;
    endB--;
  }
  const ops: Op<T>[] = [];
  for (let i = 0; i < start; i++) ops.push({ op: "same", a: a[i], b: b[i] });
  const ra = endA - start;
  const rb = endB - start;
  if (ra * rb > max) return null;
  const ka = a.slice(start, endA).map(key);
  const kb = b.slice(start, endB).map(key);
  // len[i][j]：ka[i..]、kb[j..] 的最长公共子序列有多长。
  const w = rb + 1;
  const len = new Uint32Array((ra + 1) * w);
  for (let i = ra - 1; i >= 0; i--) {
    for (let j = rb - 1; j >= 0; j--) {
      len[i * w + j] = ka[i] === kb[j] ? len[(i + 1) * w + j + 1] + 1 : Math.max(len[(i + 1) * w + j], len[i * w + j + 1]);
    }
  }
  let i = 0;
  let j = 0;
  // 一样长时先删后加，删的、加的各自连成一片。
  while (i < ra || j < rb) {
    if (i < ra && j < rb && ka[i] === kb[j]) {
      ops.push({ op: "same", a: a[start + i], b: b[start + j] });
      i++;
      j++;
    } else if (j >= rb || (i < ra && len[(i + 1) * w + j] >= len[i * w + j + 1])) {
      ops.push({ op: "removed", a: a[start + i++] });
    } else {
      ops.push({ op: "added", b: b[start + j++] });
    }
  }
  for (let k = 0; k < n - endA; k++) ops.push({ op: "same", a: a[endA + k], b: b[endB + k] });
  return ops;
}

const children = (f: Fragment): Node[] => {
  const out: Node[] = [];
  f.forEach((n) => out.push(n));
  return out;
};
const nodeKey = (n: Node) => JSON.stringify(n.toJSON());
const sameAttrs = (a: Node, b: Node) => a.type === b.type && JSON.stringify(a.attrs) === JSON.stringify(b.attrs);

/** 比两串子块，合成一串；`at` 是合起来以后第一个子块的位置。 */
function mergeChildren(before: Fragment, after: Fragment, at: number, marks: Mark[]): Node[] {
  const a = children(before);
  const b = children(after);
  const ops = lcs(a, b, nodeKey, MAX_BLOCK_CELLS) ?? [
    ...a.map((x) => ({ op: "removed" as const, a: x })),
    ...b.map((x) => ({ op: "added" as const, b: x })),
  ];
  const out: Node[] = [];
  let pos = at;
  const push = (n: Node, change?: Change) => {
    if (change) marks.push({ from: pos, to: pos + n.nodeSize, change, block: true });
    out.push(n);
    pos += n.nodeSize;
  };
  for (let k = 0; k < ops.length; ) {
    const op = ops[k];
    if (op.op === "same") {
      push(op.b);
      k++;
      continue;
    }
    // 连着的一片删、加。
    const gone: Node[] = [];
    const come: Node[] = [];
    while (k < ops.length && ops[k].op !== "same") {
      const o = ops[k++];
      if (o.op === "removed") gone.push(o.a);
      else if (o.op === "added") come.push(o.b);
    }
    // 同一种块按顺序配成一对，配不上的整块删、整块加。
    let gi = 0;
    let ci = 0;
    while (gi < gone.length || ci < come.length) {
      const g = gone[gi];
      const c = come[ci];
      if (g && c && sameAttrs(g, c) && (g.isTextblock || NESTED.has(g.type.name))) {
        const merged = g.isTextblock ? mergeText(g, c, pos + 1, marks) : mergeNested(g, c, pos + 1, marks);
        if (merged) {
          push(merged);
        } else {
          push(g, "removed");
          push(c, "added");
        }
        gi++;
        ci++;
      } else if (g && (!c || gone.length - gi >= come.length - ci)) {
        push(g, "removed");
        gi++;
      } else {
        push(c, "added");
        ci++;
      }
    }
  }
  return out;
}

function mergeNested(a: Node, b: Node, at: number, marks: Mark[]): Node | null {
  const content = mergeChildren(a.content, b.content, at, marks);
  return b.copy(Fragment.from(content));
}

/** 有字的块里的一个位置：字是一个字（UTF-16 的一个单位），图片、换行这种行内的节点也占一个。带上样式一起比。 */
function tokens(n: Node): string[] {
  const out: string[] = [];
  n.forEach((child) => {
    const marks = child.marks.map((m) => `${m.type.name}${JSON.stringify(m.attrs)}`).join("|");
    if (child.isText) {
      const t = child.text ?? "";
      for (let i = 0; i < t.length; i++) out.push(`${t[i]}\u0000${marks}`);
    } else {
      out.push(`\u0001${JSON.stringify(child.toJSON())}`);
    }
  });
  return out;
}

/** 一对有字的块按字比，合成一块：一样的、加上的字取自新的，删掉的取自旧的（放在加上的前面）。
 * `at` 是块里第一个字的位置。一个字都对不上时返回 null（整块删了再加更好看）。 */
function mergeText(a: Node, b: Node, at: number, marks: Mark[]): Node | null {
  const groups = charGroups(tokens(a), tokens(b));
  if (!groups || !groups.some((g) => g.same)) return null;
  let content = Fragment.empty;
  let pos = at;
  const put = (piece: Fragment, change?: Change) => {
    if (!piece.size) return;
    if (change) marks.push({ from: pos, to: pos + piece.size, change, block: false });
    content = content.append(piece);
    pos += piece.size;
  };
  for (const g of groups) {
    if (g.same) {
      put(b.content.cut(g.b[0], g.b[1]));
    } else {
      put(a.content.cut(g.a[0], g.a[1]), "removed");
      put(b.content.cut(g.b[0], g.b[1]), "added");
    }
  }
  return b.copy(content);
}

/** 一段：两边一样的，或者旧的 `a` 那几个字换成了新的 `b` 那几个字（有一边可以是空的）。 */
interface Group {
  same: boolean;
  a: [number, number];
  b: [number, number];
}

/** 两段改动中间只隔着这么几个一样的字时并进改动里（不然“CPI 用”改成“CPI、PPI 都用”会碎成好几截）。 */
const SHORT_SAME = 2;

/** 按字比两串，分成一样的和改了的几段。 */
function charGroups(ta: string[], tb: string[]): Group[] | null {
  type Tok = { s: "a" | "b"; i: number };
  const ops = lcs<Tok>(
    ta.map((_, i) => ({ s: "a", i })),
    tb.map((_, i) => ({ s: "b", i })),
    (x) => (x.s === "a" ? ta[x.i] : tb[x.i]),
    MAX_TEXT_CELLS,
  );
  if (!ops) return null;
  let groups: Group[] = [];
  let ai = 0;
  let bi = 0;
  for (const o of ops) {
    const same = o.op === "same";
    let last = groups[groups.length - 1];
    if (!last || last.same !== same) {
      last = { same, a: [ai, ai], b: [bi, bi] };
      groups.push(last);
    }
    if (o.op !== "added") last.a[1] = ++ai;
    if (o.op !== "removed") last.b[1] = ++bi;
  }
  // 夹在两段改动中间、很短的一样的字并进改动里，再把挨着的改动并起来。
  groups = groups.map((g, k) =>
    g.same && k > 0 && k < groups.length - 1 && g.b[1] - g.b[0] <= SHORT_SAME ? { ...g, same: false } : g,
  );
  const out: Group[] = [];
  for (const g of groups) {
    const last = out[out.length - 1];
    if (last && last.same === g.same) {
      last.a[1] = g.a[1];
      last.b[1] = g.b[1];
    } else {
      out.push({ same: g.same, a: [...g.a], b: [...g.b] });
    }
  }
  return out;
}
