// 测试用的假 view：够输入规则、插件的按键处理和命令用，不要浏览器。
import { EditorState, TextSelection } from "prosemirror-state";
import type { Command, Plugin, Transaction } from "prosemirror-state";

import { editPlugins } from "../src/commands.ts";
import { toDoc, toMarkdown } from "../src/markdown.ts";

/** 一个够输入规则用的假 view。 */
export class FakeView {
  state: EditorState;
  composing = false;
  constructor(state: EditorState) {
    this.state = state;
  }
  // 箭头函数：快捷键插件拿 view.dispatch 单独调，不带 this。
  dispatch = (tr: Transaction) => {
    this.state = this.state.apply(tr);
  };
  /** 一个字一个字地打：输入规则接住了就不再插入。 */
  type(text: string) {
    for (const ch of text) {
      const { from, to } = this.state.selection;
      const handled = this.state.plugins.some((p) =>
        (p.props.handleTextInput as ((...a: unknown[]) => boolean) | undefined)?.call(p, this, from, to, ch, () => this.state.tr),
      );
      if (!handled) this.dispatch(this.state.tr.insertText(ch, from, to));
    }
  }
  /** 按一个键：先给插件的 handleKeyDown，没人接再找快捷键（keymap 插件也是 handleKeyDown）。 */
  key(key: string): boolean {
    const event = { key, preventDefault() {}, stopPropagation() {} } as unknown as KeyboardEvent;
    return this.state.plugins.some((p) =>
      (p.props.handleKeyDown as ((...a: unknown[]) => boolean) | undefined)?.call(p, this, event),
    );
  }
  run(cmd: Command): boolean {
    return cmd(this.state, (tr) => this.dispatch(tr));
  }
  get markdown(): string {
    return toMarkdown(this.state.doc);
  }
}

/** 打开一段正文，光标放在 `|` 的地方（`|` 不算正文）。没有 `|` 时放在最后。 */
export function open(md: string, plugins: Plugin[] = editPlugins()): FakeView {
  // 先带着记号读一遍找光标的位置（U+2063，看不见的字），记号前面的位置和不带记号时一样。
  const marked = toDoc(md.replace("|", "\u2063"));
  const doc = toDoc(md.replace("|", ""));
  let pos = doc.content.size - 1;
  marked.descendants((node, p) => {
    if (node.isText && node.text!.includes("\u2063")) pos = p + node.text!.indexOf("\u2063");
  });
  const state = EditorState.create({ doc, plugins });
  return new FakeView(state.apply(state.tr.setSelection(TextSelection.create(state.doc, pos))));
}

