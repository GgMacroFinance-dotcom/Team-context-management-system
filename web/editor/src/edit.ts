// 在网页上改一条的正文（docs/editor.md E1）：可以输入的 ProseMirror，加上 commands.ts 里的命令和快捷键。
// 保存不在这里做，审核页拿 `markdown()` 发给 `/api/items/{id}/edit`，带上打开时的版本号。

import { EditorState, Plugin } from "prosemirror-state";
import { EditorView } from "prosemirror-view";

import { editPlugins } from "./commands.ts";
import { UnsupportedError, normalize, toDoc, toMarkdown } from "./markdown.ts";
import { schema } from "./schema.ts";

export interface Editing {
  ok: true;
  /** 现在的正文（规范写法）。 */
  markdown(): string;
  /** 和打开时比改了没有。只是写法换成规范写法不算改。 */
  dirty(): boolean;
  focus(): void;
  destroy(): void;
}

export interface CannotEdit {
  ok: false;
  /** 正文里第一版表示不了的写法（表格、图片、HTML）。 */
  unsupported: string[];
}

/** 点待办前面的方框（`li` 本身，不是里面的字）勾上、取消。 */
const taskClick = new Plugin({
  props: {
    handleClickOn(view, _pos, node, nodePos, event, direct) {
      if (!direct || node.type !== schema.nodes.list_item || node.attrs.checked === null) return false;
      if (event.target !== view.nodeDOM(nodePos)) return false;
      view.dispatch(view.state.tr.setNodeAttribute(nodePos, "checked", !node.attrs.checked));
      return true;
    },
  },
});

/** 在 `el` 里打开一条正文来改。`onChange` 在每次改动以后调。 */
export function editBody(
  el: HTMLElement,
  markdown: string,
  onChange: () => void = () => {},
): Editing | CannotEdit {
  let doc;
  try {
    doc = toDoc(markdown);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what };
    throw e;
  }
  const original = normalize(markdown);
  const view: EditorView = new EditorView(el, {
    state: EditorState.create({ doc, plugins: [...editPlugins(), taskClick] }),
    attributes: { class: "tcms-body editing", spellcheck: "false" },
    dispatchTransaction(tr) {
      view.updateState(view.state.apply(tr));
      if (tr.docChanged) onChange();
    },
  });
  return {
    ok: true,
    markdown: () => toMarkdown(view.state.doc),
    dirty: () => toMarkdown(view.state.doc) !== original,
    focus: () => view.focus(),
    destroy: () => view.destroy(),
  };
}
