// 编辑用的命令、快捷键和 Markdown 快捷输入（docs/editor.md 第 3 节“命令”、E1）。
//
// 这里不碰 DOM，命令在 Node 里就能测（test/commands.test.ts）；挂到页面上在 edit.ts。

import {
  baseKeymap,
  chainCommands,
  exitCode,
  setBlockType,
  toggleMark,
  wrapIn,
} from "prosemirror-commands";
import { history, redo, undo } from "prosemirror-history";
import { redoCommand as yRedo, undoCommand as yUndo } from "y-prosemirror";
import {
  InputRule,
  inputRules,
  textblockTypeInputRule,
  undoInputRule,
  wrappingInputRule,
} from "prosemirror-inputrules";
import { keymap } from "prosemirror-keymap";
import type { MarkType, Node } from "prosemirror-model";
import { liftListItem, sinkListItem, splitListItem } from "prosemirror-schema-list";
import { TextSelection } from "prosemirror-state";
import type { Command, EditorState, Plugin } from "prosemirror-state";

import { moveBlock } from "./blocks.ts";
import { MAX_HEADING, MIN_HEADING, schema } from "./schema.ts";

const { nodes, marks } = schema;

/** 光标所在的列表项（最里面那层），和它的位置。 */
export function listItemAt(state: EditorState): { node: Node; pos: number } | null {
  const { $from } = state.selection;
  for (let d = $from.depth; d > 0; d--) {
    const node = $from.node(d);
    if (node.type === nodes.list_item) return { node, pos: $from.before(d) };
  }
  return null;
}

/** 勾上、取消勾选光标所在的待办。不是待办时不做。 */
export const toggleTask: Command = (state, dispatch) => {
  const item = listItemAt(state);
  if (!item || item.node.attrs.checked === null) return false;
  if (dispatch) {
    dispatch(state.tr.setNodeAttribute(item.pos, "checked", !item.node.attrs.checked));
  }
  return true;
};

/** 把光标所在的列表项变成待办，或者变回普通列表项。 */
export const toggleTaskItem: Command = (state, dispatch) => {
  const item = listItemAt(state);
  if (!item) return false;
  if (dispatch) {
    dispatch(
      state.tr.setNodeAttribute(item.pos, "checked", item.node.attrs.checked === null ? false : null),
    );
  }
  return true;
};

/** 回车：在待办里接着是一条没勾的待办，在普通列表项里接着是普通列表项。 */
export const splitItem: Command = (state, dispatch, view) => {
  const item = listItemAt(state);
  const attrs = item && item.node.attrs.checked !== null ? { checked: false } : { checked: null };
  return splitListItem(nodes.list_item, attrs)(state, dispatch, view);
};

/** 硬换行（Shift-回车）。代码块里用不着，那里回车本来就是换行。 */
const hardBreak: Command = (state, dispatch) => {
  if (dispatch) {
    dispatch(state.tr.replaceSelectionWith(nodes.hard_break.create()).scrollIntoView());
  }
  return true;
};

/** 一段里只打了 `---`（或 `***`、`___`）：换成分隔线，后面接一个空段落，光标放进去。 */
function ruleInput(): InputRule {
  return new InputRule(/^(?:---|\*\*\*|___)$/, (state, m, start) => {
    const $start = state.doc.resolve(start);
    // 段落里光标后面还有字时不换。
    if ($start.parent.type !== nodes.paragraph || $start.parent.content.size !== m[0].length - 1) {
      return null;
    }
    const from = $start.before();
    const tr = state.tr.replaceWith(from, $start.after(), [
      nodes.horizontal_rule.create(),
      nodes.paragraph.create(),
    ]);
    return tr.setSelection(TextSelection.create(tr.doc, from + 2));
  });
}

/** 列表项第一段开头打 `[ ] `、`[x] `：这一项变成待办。 */
function taskInput(): InputRule {
  return new InputRule(/^\[([ xX]?)\]\s$/, (state, m, start, end) => {
    const $start = state.doc.resolve(start);
    if ($start.depth < 2) return null;
    const item = $start.node(-1);
    if (item.type !== nodes.list_item || $start.index(-1) !== 0) return null;
    return state.tr
      .delete(start, end)
      .setNodeAttribute($start.before(-1), "checked", m[1] === "x" || m[1] === "X");
  });
}

/**
 * `**粗**`、`*斜*`、`` `代码` ``、`~~删~~`：打完后面的记号，换成样式。
 * `re` 的第 1 组是带记号的整段，第 2 组是里面的字；整段要在最后（打的那个字就是收尾的记号）。
 */
function markInput(re: RegExp, type: MarkType): InputRule {
  return new InputRule(re, (state, m, _start, end) => {
    const [, span, text] = m;
    // 打的那个字还没进文档，文档里这一段比 span 少一个字。
    const from = end - (span.length - 1);
    return state.tr
      .replaceWith(from, end, schema.text(text, [...state.doc.resolve(from).marks(), type.create()]))
      .removeStoredMark(type);
  });
}

export function buildInputRules(): Plugin {
  return inputRules({
    rules: [
      // 一级、二级标题正文里不能有，打 `# `、`## ` 也给三级。
      textblockTypeInputRule(/^(#{1,6})\s$/, nodes.heading, (m) => ({
        level: Math.min(MAX_HEADING, Math.max(MIN_HEADING, m[1].length)),
      })),
      wrappingInputRule(/^\s*([-+*])\s$/, nodes.bullet_list),
      wrappingInputRule(
        /^(\d+)\.\s$/,
        nodes.ordered_list,
        (m) => ({ order: Number(m[1]) }),
        (m, node) => node.childCount + node.attrs.order === Number(m[1]),
      ),
      wrappingInputRule(/^\s*>\s$/, nodes.blockquote),
      textblockTypeInputRule(/^```([\w+-]*)\s$/, nodes.code_block, (m) => ({ params: m[1] ?? "" })),
      taskInput(),
      ruleInput(),
      markInput(/(?:^|[^*])(\*\*([^*\s](?:[^*]*[^*\s])?)\*\*)$/, marks.strong),
      markInput(/(?:^|[^*])(\*([^*\s](?:[^*]*[^*\s])?)\*)$/, marks.em),
      markInput(/(?:^|[^~])(~~([^~\s](?:[^~]*[^~\s])?)~~)$/, marks.strike),
      markInput(/(?:^|[^`])(`([^`]+)`)$/, marks.code),
    ],
  });
}

/** 编辑一条正文要用的插件：快捷输入、撤销重做、快捷键。
 * `collab` 为真时是多人同时改（collab.ts）：撤销重做用 y-prosemirror 的（只撤自己的），不加 prosemirror-history。 */
export function editPlugins({ collab = false }: { collab?: boolean } = {}): Plugin[] {
  const [u, r] = collab ? [yUndo, yRedo] : [undo, redo];
  const mod: Record<string, Command> = {
    "Mod-z": u,
    "Shift-Mod-z": r,
    "Mod-y": r,
    Backspace: undoInputRule,
    "Mod-b": toggleMark(marks.strong),
    "Mod-i": toggleMark(marks.em),
    "Mod-e": toggleMark(marks.code),
    "Shift-Mod-x": toggleMark(marks.strike),
    Enter: splitItem,
    "Shift-Enter": chainCommands(exitCode, hardBreak),
    "Mod-Enter": chainCommands(exitCode, toggleTask),
    Tab: sinkListItem(nodes.list_item),
    "Shift-Tab": liftListItem(nodes.list_item),
    "Mod-]": sinkListItem(nodes.list_item),
    "Mod-[": liftListItem(nodes.list_item),
    "Shift-Mod-9": toggleTaskItem,
    "Shift-Mod-.": wrapIn(nodes.blockquote),
    "Shift-Ctrl-0": setBlockType(nodes.paragraph),
    "Shift-Ctrl-\\": setBlockType(nodes.code_block),
    "Alt-Shift-ArrowUp": moveBlock(-1),
    "Alt-Shift-ArrowDown": moveBlock(1),
  };
  for (let level = MIN_HEADING; level <= MAX_HEADING; level++) {
    mod[`Shift-Ctrl-${level}`] = setBlockType(nodes.heading, { level });
  }
  return [buildInputRules(), ...(collab ? [] : [history()]), keymap(mod), keymap(baseKeymap)];
}
