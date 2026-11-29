// 打进审核页的入口（docs/editor.md 第 4 节）：esbuild 把它和依赖打成 crates/tcms-review/assets/editor/editor.js，
// 网页上是全局的 `tcmsEditor`：`showBody` 只读显示一条正文，`editBody` 打开来改（E1）。
// 图片、附件（E3）：两个都可以给 `Assets`（这一条在哪个文件、怎么带令牌取和传），见 assets.ts。
// 提到别的条目（E3）：两个都可以给 `Mentions`（怎么搜条目、怎么打开一条），见 mention.ts。

import { EditorState } from "prosemirror-state";
import { EditorView } from "prosemirror-view";

import { type Assets, assetsPlugin } from "./assets.ts";
import { type Mentions, mentionPlugin } from "./mention.ts";
import { UnsupportedError, toDoc } from "./markdown.ts";

export interface Shown {
  /** 显示成块了没有。 */
  ok: boolean;
  /** 显示不了时，正文里还表示不了的写法（HTML）。 */
  unsupported: string[];
  destroy(): void;
}

export interface ShowOptions {
  /** 取图片、附件用的（审核页给，带令牌）。不给时图片只写出地址。 */
  assets?: Assets;
  /** 点提到别的条目的链接时打开那一条。 */
  mentions?: Mentions;
}

/** 在 `el` 里把一条的正文显示成只读的块。表示不了的正文不碰 `el`，返回 `ok: false`。 */
export function showBody(el: HTMLElement, markdown: string, options: ShowOptions = {}): Shown {
  let doc;
  try {
    doc = toDoc(markdown);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what, destroy() {} };
    throw e;
  }
  const view = new EditorView(el, {
    state: EditorState.create({ doc, plugins: [assetsPlugin(options.assets ?? null), mentionPlugin(options.mentions ?? null)] }),
    editable: () => false,
    attributes: { class: "tcms-body" },
  });
  return { ok: true, unsupported: [], destroy: () => view.destroy() };
}

export { editBody } from "./edit.ts";
export type { CannotEdit, EditOptions, Editing } from "./edit.ts";
export type { Assets, Uploaded } from "./assets.ts";
export type { MentionItem, Mentions } from "./mention.ts";
