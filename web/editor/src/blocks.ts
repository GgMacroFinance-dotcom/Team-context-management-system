// 正文里挪块（docs/editor.md 最后一节）：每块左边一个把手，拖着改块的先后；Alt+Shift+↑↓ 把光标所在的块往上、往下挪。
//
// 只挪正文最外面一层的块（段落、标题、整个列表、引用、代码块、表格、分隔线），列表里的一项用 Tab、Shift+Tab 和
// 剪切粘贴。挪就是一个事务：删掉这一块、插到新位置，撤销一次就回去。一起改时别人正好在这一块里打的字，挪的时候
// 跟着这一块一起被换成挪之前的样子（Yjs 里是删了再加一块新的）。
//
// 触屏上没有“鼠标停在一块上”，也没有浏览器的拖放：点一下某一块（光标进去），把手出在这一块左边；按住把手拖，
// 用 pointer 事件跟着手指走，松手的地方跟鼠标一样算空当。
//
// `moveTopBlock`、`moveBlock` 不碰 DOM，在 Node 里测（test/blocks.test.ts）；把手在 `blockHandles` 里。

import { NodeSelection, Plugin, PluginKey, TextSelection } from "prosemirror-state";
import type { Command, EditorState, Transaction } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";

/** 第 `index` 块前面的位置（`index` 等于块数时是最后）。 */
function gapPos(state: EditorState, index: number): number {
  let pos = 0;
  for (let i = 0; i < index; i++) pos += state.doc.child(i).nodeSize;
  return pos;
}

/** 光标（选区开头）所在的最外层块是第几块。 */
export function topIndex(state: EditorState): number {
  return state.selection.$from.index(0);
}

/**
 * 把第 `from` 块挪到第 `gap` 个空当（0 是最前，块数是最后）。挪不动（原地、越界）时返回 `null`。
 * 挪完光标放进挪过去的那一块开头。
 */
export function moveTopBlock(state: EditorState, from: number, gap: number): Transaction | null {
  const n = state.doc.childCount;
  if (from < 0 || from >= n || gap < 0 || gap > n || gap === from || gap === from + 1) return null;
  const node = state.doc.child(from);
  const start = gapPos(state, from);
  const target = gapPos(state, gap);
  const tr = state.tr.delete(start, start + node.nodeSize);
  const at = tr.mapping.map(target);
  tr.insert(at, node);
  const $in = tr.doc.resolve(Math.min(at + 1, tr.doc.content.size));
  const sel = node.isTextblock || node.childCount ? TextSelection.near($in) : NodeSelection.create(tr.doc, at);
  return tr.setSelection(sel).scrollIntoView();
}

/** 光标所在的块往上（`-1`）或往下（`1`）挪一块。 */
export function moveBlock(dir: -1 | 1): Command {
  return (state, dispatch) => {
    const from = topIndex(state);
    const tr = moveTopBlock(state, from, dir < 0 ? from - 1 : from + 2);
    if (!tr) return false;
    dispatch?.(tr);
    return true;
  };
}

const key = new PluginKey<null>("blockHandles");

/** 鼠标在哪一块上：拿每块的 DOM 比纵坐标，返回第几块（没有块时 `-1`）。 */
function blockAt(view: EditorView, y: number): number {
  let best = -1;
  view.state.doc.forEach((_node, offset, i) => {
    const dom = view.nodeDOM(offset);
    if (!(dom instanceof HTMLElement)) return;
    const r = dom.getBoundingClientRect();
    if (best < 0 || y >= r.top) best = i;
  });
  return best;
}

/** 拖到哪个空当：鼠标在某一块的上半截是它前面，下半截是它后面。 */
function gapAt(view: EditorView, y: number): number {
  let gap = 0;
  view.state.doc.forEach((_node, offset, i) => {
    const dom = view.nodeDOM(offset);
    if (!(dom instanceof HTMLElement)) return;
    const r = dom.getBoundingClientRect();
    if (y >= r.top + r.height / 2) gap = i + 1;
  });
  return gap;
}

/**
 * 把手：鼠标停在一块上时，这一块左边出现一个“⋮⋮”，按住拖到别的块的上半截、下半截放下。拖的时候有一条线标出放在哪。
 * 触屏上点一下某一块，把手出在光标所在的那一块；按住把手拖（pointer 事件，不走浏览器的拖放）。
 * 把手和那条线放在编辑器外面那层（不在可编辑的区域里），位置用 CSSOM 设（审核页的 CSP 不许 style 属性）。
 */
export function blockHandles(): Plugin {
  let dragFrom: number | null = null;
  return new Plugin({
    key,
    view(view) {
      const holder = view.dom.parentElement;
      if (!holder) return {};
      holder.classList.add("block-handles");
      // 用 div：Chromium 里按钮拖不起来。
      const handle = document.createElement("div");
      handle.className = "block-handle";
      handle.setAttribute("role", "button");
      handle.draggable = true;
      handle.textContent = "⋮⋮";
      handle.title = "拖着挪这一块（也可以 Alt+Shift+↑↓）";
      handle.setAttribute("aria-label", "拖着挪这一块");
      handle.hidden = true;
      const line = document.createElement("div");
      line.className = "block-drop-line";
      line.hidden = true;
      holder.append(handle, line);
      let current = -1;
      // 最近一次按下是手指（或笔）：把手跟着光标所在的块，不跟鼠标。
      let touch = false;
      // 正在用手指拖：按下把手的那个 pointer。
      let touchPointer: number | null = null;

      const top = (i: number, where: "top" | "bottom") => {
        const offset = gapPos(view.state, i);
        const dom = view.nodeDOM(offset);
        if (!(dom instanceof HTMLElement)) return null;
        const r = dom.getBoundingClientRect();
        return (where === "top" ? r.top : r.bottom) - holder.getBoundingClientRect().top;
      };
      const show = (i: number) => {
        const y = i >= 0 ? top(i, "top") : null;
        if (y === null) {
          handle.hidden = true;
          current = -1;
          return;
        }
        current = i;
        handle.hidden = false;
        handle.style.top = `${y}px`;
      };
      const showLine = (y: number) => {
        const gap = gapAt(view, y);
        const n = view.state.doc.childCount;
        const at = gap < n ? top(gap, "top") : top(n - 1, "bottom");
        line.hidden = at === null;
        if (at !== null) line.style.top = `${at}px`;
      };
      const onMove = (e: MouseEvent) => {
        if (dragFrom !== null || !view.editable || touch) return;
        show(blockAt(view, e.clientY));
      };
      const onPointerDown = (e: PointerEvent) => {
        touch = e.pointerType !== "mouse";
      };
      const onBlur = () => {
        if (touch && dragFrom === null) handle.hidden = true;
      };
      // 手指按住把手：按下就开始拖（把手只有拖这一个用处，不用等长按）。
      const onHandleDown = (e: PointerEvent) => {
        if (e.pointerType === "mouse" || current < 0 || !view.editable) return;
        e.preventDefault();
        touch = true;
        touchPointer = e.pointerId;
        dragFrom = current;
        handle.setPointerCapture(e.pointerId);
        holder.classList.add("block-dragging");
      };
      const onHandleMove = (e: PointerEvent) => {
        if (e.pointerId !== touchPointer) return;
        e.preventDefault();
        // 拖到窗口上下边上时往那边滚，长的正文也能拖过去。
        const edge = 40;
        if (e.clientY < edge) window.scrollBy(0, -12);
        else if (e.clientY > window.innerHeight - edge) window.scrollBy(0, 12);
        showLine(e.clientY);
      };
      const endTouch = () => {
        touchPointer = null;
        dragFrom = null;
        line.hidden = true;
        holder.classList.remove("block-dragging");
      };
      const onHandleUp = (e: PointerEvent) => {
        if (e.pointerId !== touchPointer || dragFrom === null) return;
        const tr = moveTopBlock(view.state, dragFrom, gapAt(view, e.clientY));
        endTouch();
        if (tr) view.dispatch(tr);
        view.focus();
      };
      const onHandleCancel = (e: PointerEvent) => {
        if (e.pointerId === touchPointer) endTouch();
      };
      const onLeave = (e: MouseEvent) => {
        if (dragFrom === null && !holder.contains(e.relatedTarget as Node | null)) handle.hidden = true;
      };
      const onDragStart = (e: DragEvent) => {
        // 手指拖的时候，有的浏览器长按会再起一次浏览器的拖放：不要。
        if (touchPointer !== null) {
          e.preventDefault();
          return;
        }
        if (current < 0 || !e.dataTransfer) return;
        dragFrom = current;
        const dom = view.nodeDOM(gapPos(view.state, current));
        e.dataTransfer.effectAllowed = "move";
        e.dataTransfer.setData("text/plain", view.state.doc.child(current).textContent);
        if (dom instanceof HTMLElement) e.dataTransfer.setDragImage(dom, 0, 0);
        holder.classList.add("block-dragging");
      };
      const onDragEnd = () => {
        dragFrom = null;
        line.hidden = true;
        holder.classList.remove("block-dragging");
      };
      const onDragOver = (e: DragEvent) => {
        if (dragFrom === null) return;
        e.preventDefault();
        showLine(e.clientY);
      };
      view.dom.addEventListener("mousemove", onMove);
      holder.addEventListener("mouseleave", onLeave);
      handle.addEventListener("dragstart", onDragStart);
      handle.addEventListener("dragend", onDragEnd);
      view.dom.addEventListener("dragover", onDragOver);
      view.dom.addEventListener("pointerdown", onPointerDown, true);
      view.dom.addEventListener("blur", onBlur);
      handle.addEventListener("pointerdown", onHandleDown);
      handle.addEventListener("pointermove", onHandleMove);
      handle.addEventListener("pointerup", onHandleUp);
      handle.addEventListener("pointercancel", onHandleCancel);
      return {
        update() {
          if (dragFrom !== null) return;
          // 触屏：把手跟着光标所在的块。
          if (touch && view.editable && view.hasFocus()) show(topIndex(view.state));
          // 内容变了（别人改的、挪完了）：把手跟着这一块。
          else if (!handle.hidden) show(Math.min(current, view.state.doc.childCount - 1));
        },
        destroy() {
          view.dom.removeEventListener("mousemove", onMove);
          holder.removeEventListener("mouseleave", onLeave);
          view.dom.removeEventListener("dragover", onDragOver);
          view.dom.removeEventListener("pointerdown", onPointerDown, true);
          view.dom.removeEventListener("blur", onBlur);
          handle.remove();
          line.remove();
          holder.classList.remove("block-handles", "block-dragging");
        },
      };
    },
    props: {
      // 放下：是从把手拖来的就挪这一块；别的（拖文字、图片、文件）照 ProseMirror 和别的插件原来的做法。
      handleDrop(view, event) {
        if (dragFrom === null) return false;
        const from = dragFrom;
        dragFrom = null;
        const tr = moveTopBlock(view.state, from, gapAt(view, (event as DragEvent).clientY));
        if (tr) view.dispatch(tr);
        view.focus();
        return true;
      },
    },
  });
}
