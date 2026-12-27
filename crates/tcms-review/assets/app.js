// 审核页。不用框架，也不拼 HTML 字符串：页面上的文字一律走 textContent，提议里写什么都只是文字。
"use strict";
(() => {
  const KEY = "tcms-review-token";
  const main = document.getElementById("main");
  // 桌面版（编进 OpenIP 里）：没有令牌可填，用地址里的一次性登录码换会话。
  const local = document.body.hasAttribute("data-local");
  let me = null;
  let proposalStatus = "open";
  let dueWithin = 0;
  const itemFilter = { scope: "", kind: "", q: "" };

  const ACTION = { create: "新建", update: "修改", supersede: "取代", archive: "归档", tidy: "整理" };
  const STATUS = { open: "待审核", accepted: "已接受", rejected: "已拒绝" };
  const KIND = {
    rule: "规则", decision: "决定", fact: "事实", term: "术语",
    procedure: "流程", reference: "资料", memory: "记忆",
  };
  const ITEM_STATUS = { active: "生效", superseded: "被取代", archived: "已归档" };

  function token() {
    try { return sessionStorage.getItem(KEY); } catch { return null; }
  }
  function setToken(t) {
    try {
      if (t) sessionStorage.setItem(KEY, t); else sessionStorage.removeItem(KEY);
    } catch { /* 存不了就每次重新登录 */ }
  }

  // 建一个元素。attrs 里 on 开头的是事件；kids 可以是字符串、元素、数组或空。
  function h(tag, attrs, ...kids) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === null || v === undefined || v === false) continue;
      if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
      else if (k === "class") e.className = v;
      else if (k === "value") e.value = v;
      else if (k === "checked") e.checked = !!v;
      else e.setAttribute(k, v === true ? "" : String(v));
    }
    const add = (c) => {
      if (c === null || c === undefined || c === false) return;
      if (Array.isArray(c)) c.forEach(add);
      else e.append(c instanceof Node ? c : document.createTextNode(String(c)));
    };
    kids.forEach(add);
    return e;
  }

  class ApiFail extends Error {
    constructor(status, body) {
      super((body && body.error) || `请求失败（${status}）`);
      this.status = status;
      this.body = body || {};
    }
  }

  async function api(method, path, body) {
    const headers = { Authorization: `Bearer ${token() || ""}` };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    let r;
    try {
      r = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    } catch {
      throw new ApiFail(0, { error: "连不上服务" });
    }
    let data = null;
    try { data = await r.json(); } catch { /* 不是 JSON */ }
    if (r.status === 401) {
      setToken(null);
      me = null;
      showLogin((data && data.error) || "要重新登录");
      throw new ApiFail(401, data);
    }
    // 批准、改单条会和远端打交道，做完（成不成都算）更新页面顶上那一行。
    if (method === "POST") setTimeout(refreshRemote, 0);
    if (!r.ok) throw new ApiFail(r.status, data);
    return data;
  }

  const enc = encodeURIComponent;
  // 编辑器显示的块（只读的 ProseMirror），换页时拆掉。
  let views = [];
  const render = (...nodes) => {
    views.forEach((v) => v && v.destroy());
    views = [];
    main.replaceChildren(...nodes.filter((n) => n));
  };
  const failNote = (e) => h("div", { class: "note err", role: "alert" }, e.message);
  const kindWord = (k) => KIND[k] || k;
  const badge = (text, cls) => h("span", { class: `badge ${cls || ""}` }, text);
  const short = (c) => (c ? c.slice(0, 12) : "");
  // 配了远端时，批准、保存以后说一句推没推上去；先拉下来的新条目补了 id 时也说一句。
  const remoteNote = (r) => {
    if (!r) return "";
    const ids = r.ids ? `；远端新来的 ${r.ids.items.length} 条补了 id` : "";
    if (r.errors && r.errors.length) return `${ids}；没推到远端（${r.errors.join("；")}），提交在服务器上，下次同步时再推`;
    return ids + (r.pushed_new ? "；已推到远端" : "");
  };
  const fields = (pairs) =>
    h("dl", { class: "fields" }, pairs.filter((p) => p && p[1] !== null && p[1] !== undefined && p[1] !== "")
      .map(([k, v]) => [h("dt", {}, k), h("dd", {}, v)]));

  function daysBetween(from, to) {
    const a = Date.parse(`${from}T00:00:00Z`);
    const b = Date.parse(`${to}T00:00:00Z`);
    return Math.round((b - a) / 86400000);
  }

  // ---------- 远端 ----------

  // 页面顶上一行：配了远端时，最近一次同步的结果；合并不了时写明哪些文件、怎么合并。没配远端时不显示。
  const remoteBar = document.getElementById("remote");
  const WHAT = { sync: "同步", push: "收到推送后同步", accept: "批准时同步", edit: "改单条时同步" };

  function ago(ms) {
    const s = Math.max(0, Math.round(ms / 1000));
    if (s < 60) return `${s} 秒前`;
    const m = Math.round(s / 60);
    if (m < 60) return `${m} 分钟前`;
    const hr = Math.round(m / 60);
    if (hr < 48) return `${hr} 小时前`;
    return `${Math.round(hr / 24)} 天前`;
  }

  async function refreshRemote() {
    if (!me) return;
    let s;
    try {
      s = await api("GET", "/api/remote");
    } catch {
      return;
    }
    if (!me || !s.remote) {
      remoteBar.hidden = true;
      return;
    }
    const when = (ms) => ago(s.now_ms - ms);
    const how = [];
    if (s.webhook) how.push("推送后马上同步");
    if (s.sync_secs) how.push(`每 ${s.sync_secs} 秒同步一次`);
    const parts = [`远端 ${s.remote}`, how.length ? how.join("、") : "只在批准、改单条时同步"];
    let cls = "";
    let detail = null;
    const last = s.last;
    if (s.needs_merge) {
      cls = "err";
      parts.push("合并不了，批准和改单条会停下来，合并好以后下次同步就恢复");
      detail = s.needs_merge;
    } else if (last && last.report.errors.length) {
      cls = "warn";
      parts.push(`${WHAT[last.what] || "同步"}没成（${when(last.at_ms)}）`);
      parts.push(s.last_ok_ms ? `上次正常是 ${when(s.last_ok_ms)}` : "启动以后还没成功过");
      detail = `${last.report.errors.join("；")}。提交在服务器上，下次同步时再推。`;
    } else if (last) {
      parts.push(`上次${WHAT[last.what] || "同步"} ${when(last.at_ms)}，正常`);
      if (last.report.ids) parts.push(`远端新来的 ${last.report.ids.items.length} 条补了 id`);
    } else {
      parts.push("启动以后还没同步过");
    }
    remoteBar.className = `remote-bar ${cls}`;
    remoteBar.replaceChildren(h("div", {}, parts.join(" · ")));
    if (detail) remoteBar.append(h("div", { class: "detail" }, detail));
    remoteBar.hidden = false;
  }
  setInterval(refreshRemote, 30000);

  // ---------- 登录 ----------

  function showLogin(msg) {
    document.getElementById("tabs").hidden = true;
    document.getElementById("who").hidden = true;
    remoteBar.hidden = true;
    if (local) {
      return render(h("div", { class: "login panel" },
        h("h1", {}, "要重新打开"),
        msg ? h("div", { class: "note err", role: "alert" }, msg) : null,
        h("p", { class: "muted" }, "请回到 OpenIP，再点一次“审核”。")));
    }
    const input = h("input", { type: "password", id: "token", autocomplete: "off", spellcheck: "false", placeholder: "tcms_…" });
    const form = h("form", {
      class: "stack",
      onsubmit: (ev) => {
        ev.preventDefault();
        const t = input.value.trim();
        if (!t) return;
        setToken(t);
        me = null;
        route();
      },
    },
    h("label", {}, "审核的人的令牌", input),
    h("div", { class: "actions" }, h("button", { type: "submit", class: "primary" }, "登录")));
    render(h("div", { class: "login panel" },
      h("h1", {}, "登录"),
      h("p", { class: "muted small" },
        "用管理员给你的审核令牌登录（tcms token add --reviewer 发的）。令牌只存在这个标签页里，关掉就要重新登录。agent 的令牌在这里不能用。"),
      msg ? h("div", { class: "note err", role: "alert" }, msg) : null,
      form));
    input.focus();
  }

  document.getElementById("logout").addEventListener("click", () => {
    setToken(null);
    me = null;
    showLogin();
  });

  function setTab(tab) {
    document.querySelectorAll("#tabs a").forEach((a) => a.classList.toggle("on", a.dataset.tab === tab));
  }

  async function route() {
    if (!token()) return showLogin();
    if (!me) {
      try {
        me = await api("GET", "/api/me");
      } catch (e) {
        if (e.status !== 401) render(failNote(e));
        return;
      }
      document.getElementById("tabs").hidden = false;
      document.getElementById("who").hidden = false;
      document.getElementById("who-name").textContent = me.name;
      refreshRemote();
    }
    const parts = location.hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
    const tab = parts[0] || "proposals";
    setTab(tab);
    render(h("p", { class: "muted" }, "加载中…"));
    try {
      if (tab === "due") await showDue();
      else if (tab === "items") await (parts[1] ? showItem(parts[1]) : showItems());
      else if (tab === "files" && parts.length > 1) { setTab("items"); await showFile(parts.slice(1).join("/")); }
      else if (tab === "promotions") await showPromotions();
      else if (tab === "tidy") await showTidy();
      else if (tab === "pack") await showPack();
      else if (tab === "proposals") await (parts[1] ? showProposal(parts[1]) : showProposals());
      else location.hash = "#/proposals";
    } catch (e) {
      if (e.status !== 401) render(failNote(e));
    }
  }
  window.addEventListener("hashchange", route);

  // ---------- 提议 ----------

  async function showProposals() {
    const data = await api("GET", `/api/proposals?status=${enc(proposalStatus)}`);
    const select = h("select", {
      id: "status",
      onchange: () => { proposalStatus = select.value; route(); },
    }, ["open", "accepted", "rejected", "all"].map((s) =>
      h("option", { value: s, selected: s === proposalStatus }, s === "all" ? "全部" : STATUS[s])));
    const rows = data.proposals.map((p) => h("li", {},
      h("a", { class: "row", href: `#/proposals/${enc(p.id)}` },
        h("div", { class: "title" }, p.title),
        h("div", { class: "meta" },
          badge(STATUS[p.status] || p.status, p.status),
          h("span", {}, `${ACTION[p.action] || p.action}${p.item_id ? " " + p.item_id : ""}`),
          h("span", {}, `${p.scope} · ${kindWord(p.kind)}`),
          h("span", {}, `${p.proposer_name} 提于 ${p.created_at} UTC`),
          p.conflicts ? h("span", {}, `相近的条目 ${p.conflicts} 条`) : null,
          p.redacted ? h("span", {}, `脱敏 ${p.redacted} 处`) : null))));
    render(
      h("h1", {}, "提议"),
      h("div", { class: "toolbar" }, h("label", {}, "看哪些", select)),
      h("div", { class: "panel" }, rows.length
        ? h("ul", { class: "list" }, rows)
        : h("div", { class: "empty" }, proposalStatus === "open" ? "没有待审核的提议。" : "没有提议。")));
  }

  function diffBlock(lines) {
    if (!lines.length) return h("p", { class: "muted" }, "没有差异。");
    return h("div", { class: "diff", "aria-label": "差异" },
      lines.map((l) => h("div", { class: l.op }, l.line)));
  }

  // flash：刚做完的操作的结果，显示在标题下面（处理完以后“处理”那一块就不在了）。
  async function showProposal(id, flash) {
    const d = await api("GET", `/api/proposals/${enc(id)}`);
    if (d.tidy) return showTidyProposal(d, flash);
    const p = d.proposal;
    const cur = d.current;
    const open = p.status === "open";
    const gone = p.item_id && (!cur || cur.status !== "active");
    const status = h("div", { id: "action-status" });

    const parts = [
      h("div", { class: "crumbs" }, h("a", { href: "#/proposals" }, "← 提议列表")),
      h("h1", {}, p.title),
      h("div", { class: "badges" },
        badge(STATUS[p.status] || p.status, p.status),
        badge(d.promotion ? "晋升" : (ACTION[p.action] || p.action)),
        badge(p.scope),
        badge(kindWord(p.kind))),
      flash ? h("div", { class: "note ok", role: "status" }, flash) : null,
      h("div", { class: "panel" }, fields([
        // 岗位空着的是人在审核页、命令行发起的（晋升）。
        ["提议人", p.proposer_role
          ? `${p.proposer_name}（${p.proposer_token}，岗位 ${p.proposer_role}）`
          : `${p.proposer_name}（${p.proposer_token}，审核的人）`],
        ["晋升", d.promotion ? `从 ${d.promotion.from} 提到 ${d.promotion.to}：批准以后写进 ${d.promotion.to} 的一条新的，${d.promotion.from} 里原来那条变成被取代` : null],
        ["提的时间", `${p.created_at} UTC`],
        ["目标", p.item_id ? h("a", { href: `#/items/${enc(p.item_id)}` }, p.item_id) : null],
        ["理由", p.reason],
        ["证据", p.evidence.length ? h("ul", {}, p.evidence.map((e) => h("li", {}, e))) : null],
        ["脱敏", p.redacted ? `抹掉了 ${p.redacted} 处像密钥的内容` : null],
        ["处理", open ? null : `${STATUS[p.status]}：${p.decided_by || "-"}，${p.decided_at || "-"} UTC${p.decision_note ? "，备注：" + p.decision_note : ""}`],
        // 编辑器里那一页上也能处理（docs/editor.md E4）：要改的那条所在的文件，新建的默认写进的文件。
        ["在页上看", open && (cur ? cur.path : d.default_file) ? h("a", { href: fileHref(cur ? cur.path : d.default_file) }, cur ? cur.path : d.default_file) : null],
        ["写成", p.result_item ? h("a", { href: `#/items/${enc(p.result_item)}` }, p.result_item) : null],
        ["提交", p.result_commit ? h("code", {}, p.result_commit) : null],
      ])),
    ];
    if (open && gone) {
      parts.push(h("div", { class: "note err" },
        cur ? `目标条目现在是“${ITEM_STATUS[cur.status] || cur.status}”，这条提议只能拒绝。` : "目标条目已经不在了，这条提议只能拒绝。"));
    } else if (open && d.stale) {
      parts.push(h("div", { class: "note warn" },
        `这一条在提议之后被人改过：提议时是第 ${p.base_revision} 版，现在是第 ${cur.revision} 版。下面的差异是和现在的比，接受会写成提议的样子；要保留别人的改动，用“改了再接受”给出合并后的正文。`));
    }
    const diffTitle = !open ? "提议的内容（和现在的比）"
      : p.action === "create" ? "批准以后新加这一条"
        : p.action === "archive" ? "批准以后归档这一条" : "批准以后（和现在的比）";
    parts.push(h("h2", {}, diffTitle));
    parts.push(diffBlock(d.diff));

    if (d.conflicts.length) {
      parts.push(h("h2", {}, "相近的条目（可能重复或矛盾）"));
      for (const c of d.conflicts) {
        const now = c.current;
        parts.push(h("details", { class: "conflict" },
          h("summary", {}, `${c.title} · ${c.id} 第 ${c.revision} 版 · 相近 ${c.similarity}%`),
          h("div", { class: "compare" },
            h("div", {}, h("h3", {}, "这条提议"), h("pre", { class: "body" }, p.body || "（归档，没有正文）")),
            h("div", {},
              h("h3", {}, now ? `现在的“${now.title}”（第 ${now.revision} 版，${ITEM_STATUS[now.status] || now.status}）` : "这一条已经不在了"),
              now ? h("pre", { class: "body" }, now.body) : null,
              h("a", { class: "small", href: `#/items/${enc(c.id)}` }, "打开这一条")))));
      }
    }

    // 提议时 agent 手上的（服务记的，不是 agent 说的）。人发起的提议没有这一块（held 是 null）。
    if (d.held) parts.push(h("h2", {}, "提议时 agent 手上的"), heldBlock(d.held));

    if (open) parts.push(h("h2", {}, "处理"), decide(d, gone, status), status);
    render(...parts);
  }

  const HELD_FROM = { context_get: "上下文包里的", context_read: "context_read 读的" };

  // 目标条目和相近的条目：提议时 agent 手上是哪一版、提议时是哪一版、现在是哪一版。手上没有的、手上的不是最新的标出来。
  function heldBlock(held) {
    if (!held.recorded) {
      return h("div", { class: "panel", id: "held" }, h("p", { class: "muted" },
        "没有记录：服务重启过，或者 agent 提议之前没取过上下文包、没读过条目（加这一块以前的提议也没有）。"));
    }
    const rows = held.items.map((l) => {
      const have = l.held == null ? "手上没有"
        : `手上是第 ${l.held} 版（${HELD_FROM[l.from] || l.from}）`;
      const then = l.at_proposal == null ? null : `提议时第 ${l.at_proposal} 版`;
      const now = l.current == null ? "现在不在索引里"
        : `现在第 ${l.current} 版${l.status && l.status !== "active" ? `（${ITEM_STATUS[l.status] || l.status}）` : ""}`;
      const old = l.held != null && ((l.at_proposal != null && l.held !== l.at_proposal) || (l.current != null && l.held !== l.current));
      return h("li", {},
        badge(l.role === "target" ? "目标" : "相近"), " ",
        h("a", { href: `#/items/${enc(l.id)}` }, l.title || l.id), " ",
        h("code", {}, l.id), " ",
        h("span", {}, [have, then, now].filter(Boolean).join("，")), " ",
        l.held == null ? badge("手上没有", "open") : null,
        old ? badge("手上的不是最新的", "open") : null);
    });
    return h("div", { class: "panel", id: "held" },
      h("p", { class: "muted" },
        `服务记的，不是 agent 说的：提议时这个${held.conversation ? `对话（${held.conversation}）` : "令牌"}手上一共 ${held.total} 条。`),
      held.by_token ? h("div", { class: "note warn" }, "没带对话 id，是按令牌记的：同一个令牌同时有几个对话时可能不准。") : null,
      rows.length ? h("ul", { class: "held" }, rows) : h("p", { class: "muted" }, "这条提议没有目标条目，也没有相近的条目。"));
  }

  // 接受、改了再接受、拒绝。
  function decide(d, gone, status) {
    const p = d.proposal;
    const cur = d.current;
    const over = d.stale && !gone
      ? h("input", { type: "checkbox", id: "over" })
      : null;
    const overValue = () => (over && over.checked ? cur.revision : undefined);
    const busy = (on) => box.querySelectorAll("button").forEach((b) => { b.disabled = on; });

    async function send(path, body, okText) {
      if (d.stale && !gone && path.endsWith("/accept") && !over.checked) {
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, `先勾上“我看过现在的第 ${cur.revision} 版”。`));
        return;
      }
      busy(true);
      status.replaceChildren(h("p", { class: "muted" }, "正在处理…"));
      try {
        const r = await api("POST", path, body);
        const where = r.path ? `，写进 ${r.path}，提交 ${short(r.commit)}` : "";
        await showProposal(p.id, `${okText}${where}${r.already_applied ? "（之前已经写进去了，这次只记下接受）" : ""}${remoteNote(r.remote)}。`);
      } catch (e) {
        busy(false);
        if (e.status === 401) return;
        let msg = e.message;
        if (e.body.code === "stale") msg += "（刷新一下页面看现在的内容）";
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, msg));
      }
    }

    // 改了再接受。
    const title = h("input", { type: "text", id: "edit-title", value: p.title });
    const text = p.action === "archive" ? null : h("textarea", { id: "edit-body", value: p.body });
    const file = d.default_file !== null
      ? h("input", { type: "text", id: "edit-file", placeholder: d.default_file })
      : null;
    const note = h("input", { type: "text", id: "accept-note", placeholder: "可以不写" });
    const editForm = h("form", {
      class: "stack", hidden: true, id: "edit-form",
      onsubmit: (ev) => {
        ev.preventDefault();
        const body = { note: note.value, over: overValue() };
        if (title.value !== p.title) body.title = title.value;
        if (text && text.value !== p.body) body.body = text.value;
        if (file && file.value.trim()) body.file = file.value.trim();
        send(`/api/proposals/${enc(p.id)}/accept`, body, "已改好并接受");
      },
    },
    h("label", {}, "标题", title),
    text ? h("label", {}, "正文（Markdown，不能有一级、二级标题）", text) : null,
    file ? h("label", {}, `写进哪个文件（不写时是 ${d.default_file}）`, file) : null,
    h("label", {}, "备注", note),
    h("div", { class: "actions" }, h("button", { type: "submit", class: "primary" }, "保存并接受")));

    // 拒绝。
    const why = h("input", { type: "text", id: "reject-note", placeholder: "比如：重复了、说法不对" });
    const rejectForm = h("form", {
      class: "stack", hidden: true, id: "reject-form",
      onsubmit: (ev) => {
        ev.preventDefault();
        send(`/api/proposals/${enc(p.id)}/reject`, { note: why.value }, "已拒绝");
      },
    },
    h("label", {}, "为什么拒绝（记进审计）", why),
    h("div", { class: "actions" }, h("button", { type: "submit", class: "danger" }, "拒绝这条提议")));

    const toggle = (show, hide) => { show.hidden = !show.hidden; hide.hidden = true; };
    const box = h("div", { class: "panel" },
      over ? h("label", { class: "inline" }, over, ` 我看过现在的第 ${cur.revision} 版，照样接受`) : null,
      h("div", { class: "actions" },
        gone ? null : h("button", {
          type: "button", class: "primary", id: "accept",
          onclick: () => send(`/api/proposals/${enc(p.id)}/accept`, { over: overValue() }, "已接受"),
        }, "接受"),
        gone ? null : h("button", { type: "button", class: "secondary", id: "edit", onclick: () => toggle(editForm, rejectForm) }, "改了再接受"),
        h("button", { type: "button", class: "danger", id: "reject", onclick: () => toggle(rejectForm, editForm) }, "拒绝")),
      gone ? null : editForm,
      rejectForm);
    return box;
  }

  // ---------- 待复核 ----------

  async function showDue() {
    const data = await api("GET", `/api/due?within=${dueWithin}`);
    const select = h("select", {
      id: "within",
      onchange: () => { dueWithin = Number(select.value); route(); },
    }, [[0, "已经到期的"], [30, "30 天内到期的"], [90, "90 天内到期的"]].map(([v, t]) =>
      h("option", { value: v, selected: v === dueWithin }, t)));
    const rows = data.items.map((it) => {
      const late = daysBetween(it.review_by, data.today);
      return h("li", {}, h("a", { class: "row", href: `#/items/${enc(it.id)}` },
        h("div", { class: "title" }, it.title),
        h("div", { class: "meta" },
          badge(late > 0 ? `过期 ${late} 天` : late === 0 ? "今天到期" : `${-late} 天后到期`, late >= 0 ? "open" : ""),
          h("span", {}, `复核日期 ${it.review_by}`),
          h("span", {}, `${it.scope} · ${kindWord(it.kind)}`),
          it.owner ? h("span", {}, `负责人 ${it.owner}`) : null,
          h("span", { class: "mono" }, it.path))));
    });
    render(
      h("h1", {}, "待复核的条目"),
      h("p", { class: "muted small" }, `今天是 ${data.today}（UTC）。打开一条，看过以后改复核日期或内容并保存。`),
      h("div", { class: "toolbar" }, h("label", {}, "看哪些", select)),
      h("div", { class: "panel" }, rows.length
        ? h("ul", { class: "list" }, rows)
        : h("div", { class: "empty" }, "没有到期要复核的条目。")));
  }

  // ---------- 浏览 ----------

  async function showItems() {
    const qs = new URLSearchParams();
    for (const k of ["scope", "kind", "q"]) if (itemFilter[k]) qs.set(k, itemFilter[k]);
    const data = await api("GET", `/api/items?${qs}`);
    const scope = h("select", { id: "scope" },
      h("option", { value: "" }, "全部范围"),
      data.scopes.map((s) => h("option", { value: s.scope, selected: s.scope === itemFilter.scope }, `${s.scope}（${s.count}）`)));
    const kind = h("select", { id: "kind" },
      h("option", { value: "" }, "全部类型"),
      data.kinds.map((k) => h("option", { value: k.kind, selected: k.kind === itemFilter.kind }, `${kindWord(k.kind)}（${k.count}）`)));
    const q = h("input", { type: "search", id: "q", value: itemFilter.q, placeholder: "全文检索" });
    const apply = () => {
      itemFilter.scope = scope.value;
      itemFilter.kind = kind.value;
      itemFilter.q = q.value.trim();
      route();
    };
    scope.addEventListener("change", apply);
    kind.addEventListener("change", apply);
    const rows = data.items.map((it) => h("li", {},
      h("a", { class: "row", href: `#/items/${enc(it.id)}` },
        h("div", { class: "title" }, it.title),
        h("div", { class: "meta" },
          h("span", {}, `${it.scope} · ${kindWord(it.kind)}`),
          h("span", {}, `第 ${it.revision} 版`),
          it.review_by ? h("span", {}, `复核 ${it.review_by}`) : null,
          it.tags.length ? h("span", {}, `标签 ${it.tags.join("、")}`) : null,
          h("span", { class: "mono" }, it.path)))));
    render(
      h("h1", {}, "条目"),
      h("form", { class: "toolbar", onsubmit: (ev) => { ev.preventDefault(); apply(); } },
        scope, kind, q, h("button", { type: "submit", class: "secondary" }, "找")),
      h("p", { class: "muted small" },
        `生效的条目共 ${data.total} 条${data.total > data.limit ? `，只列前 ${data.limit} 条` : ""}${data.commit ? `；索引到提交 ${short(data.commit)}` : ""}。只读的地方直接改上下文仓库里的 Markdown 也行。`),
      h("div", { class: "panel" }, rows.length
        ? h("ul", { class: "list" }, rows)
        : h("div", { class: "empty" }, "没有符合的条目。")),
      newFileForm());
  }

  // 新建一页：填路径，打开一个空的文件页，加第一条时建出文件。
  function newFileForm() {
    const path = h("input", { type: "text", id: "new-file", placeholder: "role-macro/新的一页.md", "aria-label": "新文件的路径" });
    return h("form", { class: "toolbar new-file", onsubmit: (ev) => {
      ev.preventDefault();
      const p = path.value.trim().replace(/^\/+/, "");
      if (p) location.hash = fileHref(p.endsWith(".md") ? p : `${p}.md`);
    } },
    h("label", { for: "new-file" }, "新建一页"), path, h("button", { type: "submit", class: "secondary" }, "打开"),
    h("span", { class: "muted small" }, "第一层目录是范围（比如 org、team-research、role-macro），加第一条时建出文件。"));
  }

  async function showItem(id, flash) {
    const d = await api("GET", `/api/items/${enc(id)}`);
    const it = d.item;
    const status = h("div", { id: "edit-status" });
    // 正文先照原文显示，编辑器加载好了换成块（图片显示出来，提到的条目点得到）。
    const body = h("div", { class: "blocks" }, h("pre", { class: "body" }, it.body || "（空）"));
    if (it.body) {
      loadEditor().then((editor) => {
        if (!body.isConnected) return;
        const holder = h("div", {});
        const s = editor.showBody(holder, it.body, { assets: assetsFor(it.path), mentions: mentionsFor() });
        if (s.ok) {
          views.push(s);
          body.replaceChildren(holder);
        }
      }, () => { /* 编辑器加载不了就看原文 */ });
    }
    const parts = [
      h("div", { class: "crumbs" }, h("a", { href: "#/items" }, "← 条目列表"), " · ", h("a", { href: "#/due" }, "待复核")),
      h("h1", {}, it.title),
      h("div", { class: "badges" }, badge(ITEM_STATUS[it.status] || it.status, it.status === "active" ? "accepted" : "rejected"), badge(it.scope), badge(kindWord(it.kind))),
      flash ? h("div", { class: "note ok", role: "status" }, flash) : null,
      h("div", { class: "panel" }, fields([
        ["id", h("code", {}, it.id)],
        ["版本", `第 ${it.revision} 版`],
        ["文件", [h("code", {}, it.path), " ", h("a", { href: fileHref(it.path) }, "按块看整个文件")]],
        ["提交", h("code", {}, it.commit_id)],
        ["标签", it.tags.length ? it.tags.join("、") : null],
        ["负责人", it.owner],
        ["复核日期", it.review_by],
        ["取代了", it.supersedes ? h("a", { href: `#/items/${enc(it.supersedes)}` }, it.supersedes) : null],
        ["被取代", d.superseded_by.length ? d.superseded_by.map((s, i) => [i ? "、" : "", h("a", { href: `#/items/${enc(s)}` }, s)]) : null],
        ["提到了", mentionList(d.mentions)],
        ["被这些条目提到", mentionList(d.mentioned_by)],
      ])),
      h("h2", {}, "正文"),
      body,
    ];
    if (it.status === "active") parts.push(h("h2", {}, "改这一条"), editItem(it, status), status);
    if (d.promote_to.length) parts.push(h("h2", {}, "提到更大范围"), promoteItem(it, d.promote_to));
    render(...parts);
  }

  // ---------- 整个文件（编辑器，docs/editor.md；E0 只读） ----------

  const fileHref = (path) => `#/files/${path.split("/").map(enc).join("/")}`;

  // 编辑器的 JS（web/editor 打包的）比审核页大得多，打开文件时才加载，只加载一次。
  let editorLib = null;
  function loadEditor() {
    if (!editorLib) {
      editorLib = new Promise((ok, fail) => {
        document.head.append(h("script", {
          src: "/review/editor/editor.js",
          onload: () => (window.tcmsEditor ? ok(window.tcmsEditor) : fail(new Error("编辑器没加载好"))),
          onerror: () => { editorLib = null; fail(new Error("编辑器加载不了")); },
        }));
      });
    }
    return editorLib;
  }

  // 图片、附件（docs/editor.md E3）：放在上下文仓库的 assets/ 下面，带令牌取回来、传上去（<img> 带不了令牌，
  // 编辑器把取回来的变成 blob: 地址显示）。`status` 是写上传进度和出错的地方，不给时只能看不能传。
  const assetUrl = (path) => `/api/assets/${enc(path.replace(/^assets\//, ""))}`;
  async function fetchAsset(path) {
    const r = await fetch(assetUrl(path), { headers: { Authorization: `Bearer ${token() || ""}` } });
    if (!r.ok) throw new Error(`取不到 ${path}（${r.status}）`);
    return r.blob();
  }
  function assetsFor(file, status) {
    const upload = async (f) => {
      const note = (cls, text) => status.replaceChildren(h("div", { class: `note ${cls}`, role: cls === "err" ? "alert" : "status" }, text));
      status.replaceChildren(h("p", { class: "muted" }, `正在上传「${f.name}」…`));
      let r;
      try {
        r = await fetch(`/api/assets?name=${enc(f.name)}`, {
          method: "POST",
          headers: { Authorization: `Bearer ${token() || ""}`, "Content-Type": f.type || "application/octet-stream" },
          body: f,
        });
      } catch {
        note("err", `「${f.name}」没传上：连不上服务`);
        throw new Error("连不上服务");
      }
      let data = null;
      try { data = await r.json(); } catch { /* 不是 JSON */ }
      setTimeout(refreshRemote, 0);
      if (r.status === 401) {
        setToken(null);
        me = null;
        showLogin((data && data.error) || "要重新登录");
        throw new Error("要重新登录");
      }
      if (!r.ok) {
        note("err", `「${f.name}」没传上：${(data && data.error) || `请求失败（${r.status}）`}`);
        throw new Error("没传上");
      }
      note("ok", data.commit
        ? `已上传「${data.name}」（提交 ${short(data.commit)}）。保存这一条以后，正文里才有它。`
        : `「${data.name}」以前传过，直接用那一个。保存这一条以后，正文里才有它。`);
      return data;
    };
    return { file, fetch: fetchAsset, upload: status ? upload : undefined };
  }

  // 提到别的条目（docs/editor.md E3）：打 @ 搜条目（和条目列表的搜索一样），点提到的链接到那一条的条目页。
  function mentionsFor() {
    return {
      search: async (q) => (await api("GET", `/api/items?q=${enc(q)}`)).items.slice(0, 8)
        .map((x) => ({ id: x.id, title: x.title, kind: kindWord(x.kind), scope: x.scope })),
      open: (id) => { location.hash = `#/items/${enc(id)}`; },
    };
  }
  // 条目页上“提到了”“被这些条目提到”：一串链接；提到的那条不生效了时写明。
  const mentionList = (list) => (list && list.length
    ? list.map((m, i) => [i ? "、" : "", h("a", { href: `#/items/${enc(m.id)}` }, m.title || m.id),
      m.title ? "" : h("span", { class: "muted small" }, "（已不生效）")])
    : null);

  // 正在改的那一条（一次只改一条）。
  let editing = null;
  // 正在拖的那一条（文件页里的序号）。
  let dragging = null;

  // 关页面前有没写进去的改动时浏览器问一句（加的新条目、“改了再接受”、一起改时还没传到服务端的）。
  window.addEventListener("beforeunload", (ev) => {
    if (editing && editing.dirty()) ev.preventDefault();
  });
  // 和别人一起改时光标的颜色：按名字挑一个，同一个人在哪都一样。
  const CURSOR_COLORS = ["#2f6fdb", "#d9480f", "#2b8a3e", "#ae3ec9", "#c2255c", "#1098ad", "#e67700", "#5f3dc4"];
  const colorFor = (name) => {
    let x = 0;
    for (const ch of name) x = (x * 31 + ch.codePointAt(0)) >>> 0;
    return CURSOR_COLORS[x % CURSOR_COLORS.length];
  };
  const splitTags = (v) => v.split(/[,，、]/).map((t) => t.trim()).filter(Boolean);

  const filePath = (path) => `/api/files/${path.split("/").map(enc).join("/")}`;

  // `expect`：刚保存的那条和它的新版本号（`{id, revision}`），或者整页保存的提交（`{commit}`）。
  // 索引跟上新提交要一点时间，没跟上时稍等再取。
  async function showFile(path, flash, expect) {
    const editor = await loadEditor();
    // 还没有的文件：显示空的一页，加第一条时建出来。路径不对时照常报错。
    const fetchFile = async () => {
      try {
        return await api("GET", filePath(path));
      } catch (e) {
        if (e.status !== 404) throw e;
        return { path, scope: null, commit: null, text: "", defaults: {}, items: [], warnings: [], missing: true };
      }
    };
    let d = await fetchFile();
    const behind = (d) => {
      if (!expect) return false;
      if (expect.commit) return d.commit !== expect.commit;
      const it = d.items.find((x) => x.id === expect.id);
      return it && (it.revision ?? 0) < expect.revision;
    };
    for (let i = 0; behind(d) && i < 20; i++) {
      await new Promise((ok) => setTimeout(ok, 250));
      d = await fetchFile();
    }
    editing = null;
    const handles = [];
    const pageStatus = h("div", { role: "status" });
    const page = pageOps(d, pageStatus);
    const list = h("div", {});
    const sections = d.items.map((it, i) => fileSection(d, it, editor, handles, i, page, list));
    list.replaceChildren(...sections);
    // 提议新加进这一页的（批准以后写在这个文件的最后）。
    const fresh = (d.proposals || []).filter((p) => !p.item_id).map((p) =>
      h("section", { class: "panel item-section proposal-new", "data-new-proposal": p.id }, proposalBox(d, null, p, editor)));
    page.openNew = (at) => newItem(d, editor, handles, page, list, at);
    const addLast = page.ready
      ? h("div", { class: "actions page-tools" },
        h("button", { type: "button", class: "secondary", onclick: () => page.openNew(d.items.length) }, sections.length ? "在最后加一条" : "加一条"))
      : (d.items.length ? h("p", { class: "muted small" }, "这个文件里有还没 id 的条目，补上 id（tcms assign-ids）以后才能加条目、排顺序、归档。") : null);
    render(
      h("div", { class: "crumbs" }, h("a", { href: "#/items" }, "← 条目列表")),
      h("h1", { class: "mono" }, d.path),
      h("div", { class: "meta" },
        d.scope ? badge(d.scope) : null,
        h("span", {}, `${d.items.length} 条`),
        d.missing ? h("span", {}, "还没有这个文件，加第一条时建出来") : h("span", {}, `提交 ${short(d.commit)}`)),
      flash ? h("div", { class: "note ok", role: "status" }, flash) : null,
      d.warnings.length ? h("div", { class: "note warn" }, d.warnings.map((w) => h("div", {}, `${w.line ? `第 ${w.line} 行：` : ""}${w.message}`))) : null,
      sections.length ? list : h("div", { class: "panel empty" }, d.missing ? "这一页还是空的。" : "这个文件里没有条目。"),
      sections.length ? null : list,
      fresh.length ? h("div", { class: "new-proposals" }, h("h2", {}, "提议新加的"), fresh) : null,
      pageStatus, addLast);
    views = handles;
  }

  // 整页的改动（POST /api/files/{path}，docs/editor.md E2）：加一条、上移下移、归档，每次是一个提交。
  // 文件里每一条都带打开时的版本号；有人先改了、或者文件里多了别人刚加的条目，整页停下，什么都不改。
  function pageOps(d, pageStatus) {
    const ready = d.items.every((x) => x.id && x.revision !== null && x.revision !== undefined);
    const listed = () => d.items.map((x) => ({ id: x.id, base_revision: x.revision }));
    const titleOf = (id) => {
      const x = d.items.find((y) => y.id === id);
      return x ? `「${x.title}」` : id;
    };
    function fail(e) {
      const code = e.body && e.body.code;
      const why = {
        stale: () => `别人先改了${titleOf(e.body.item)}（现在是第 ${e.body.current ?? "?"} 版），这次没有保存。`,
        target_gone: () => `${titleOf(e.body.item)}已经不在了（归档或被取代了），这次没有保存。`,
        file_changed: () => "这个文件在你打开以后多了条目（别人刚加的），这次没有保存。",
      }[code];
      if (!why) return h("div", { class: "note err", role: "alert" }, e.message);
      return h("div", { class: "note err", role: "alert" }, `${why()}重新打开看看现在的样子再改。`,
        h("div", { class: "actions" },
          h("button", { type: "button", class: "secondary", onclick: () => showFile(d.path) }, "重新打开")));
    }
    // 出错时写在 `where`（那一条下面，或者页面下面）。成功了整页重新打开。
    async function save(body, done, where) {
      const out = where || pageStatus;
      out.replaceChildren(h("p", { class: "muted" }, "正在保存…"));
      try {
        const r = await api("POST", filePath(d.path), body);
        editing = null;
        await showFile(d.path, `${done}：提交 ${short(r.commit)}${remoteNote(r.remote)}。`, { commit: r.commit });
        return r;
      } catch (e) {
        if (e.status !== 401) out.replaceChildren(fail(e));
        return null;
      }
    }
    return {
      ready,
      move(i, delta, where) {
        const items = listed();
        const j = i + delta;
        [items[i], items[j]] = [items[j], items[i]];
        return save({ items }, `已把「${d.items[i].title}」${delta < 0 ? "上移" : "下移"}`, where);
      },
      // 把第 `from` 条挪到第 `to` 条的位置（都从 0 数，`to` 是挪完以后的位置）。
      reorder(from, to, where) {
        const items = listed();
        const [x] = items.splice(from, 1);
        items.splice(to, 0, x);
        return save({ items }, `已把「${d.items[from].title}」挪到第 ${to + 1} 条`, where);
      },
      archive(i, where) {
        const items = listed();
        const [gone] = items.splice(i, 1);
        return save({ items, archive: [gone] }, `已归档「${d.items[i].title}」`, where);
      },
      // 插在第 `at` 条前面（从 0 数）。
      add(at, item, where) {
        const items = listed();
        items.splice(at, 0, item);
        return save({ items }, `已加上「${item.title}」`, where);
      },
    };
  }

  // 一次只改一处：改着一条或加着一条时，别的按钮先不能点。
  const lockOthers = (keep) => document.querySelectorAll(".item-section .actions button, .page-tools button").forEach((b) => {
    if (!keep.contains(b)) b.disabled = true;
  });
  const unlockAll = () => document.querySelectorAll(".item-section .actions button, .page-tools button").forEach((b) => {
    if (!b.hasAttribute("data-fixed")) b.disabled = false;
  });

  // 边栏里挑类型的下拉框。
  const kindSelect = (value) => {
    const kinds = Object.keys(KIND);
    const el = h("select", { class: "prop-kind", "aria-label": "类型" },
      kinds.map((k) => h("option", { value: k }, `${KIND[k]}（${k}）`)));
    el.value = kinds.includes(value) ? value : "fact";
    return el;
  };
  const ownerInput = (value) => h("input", { type: "text", class: "prop-owner", value: value || "", placeholder: "人的名字或团队，可以空着", "aria-label": "负责人" });

  // 新加一条：插在第 `at` 条前面。类型、标签、负责人默认用文件开头写的。
  function newItem(d, editor, handles, page, list, at) {
    if (editing) return;
    const kind = kindSelect(d.defaults.kind);
    const owner = ownerInput(d.defaults.owner);
    const title = h("input", { type: "text", class: "prop-title", value: "", "aria-label": "标题", placeholder: "新条目的标题" });
    const tags = h("input", { type: "text", class: "prop-tags", value: (d.defaults.tags || []).join("、"), placeholder: "用顿号或逗号隔开", "aria-label": "标签" });
    const review = h("input", { type: "date", class: "prop-review", value: d.defaults.review_by || "", "aria-label": "复核日期" });
    const holder = h("div", { class: "blocks" });
    const status = h("div", { role: "status" });
    const ed = editor.editBody(holder, "", { assets: assetsFor(d.path, status), mentions: mentionsFor() });
    handles.push(ed);
    let form = null;
    const close = () => {
      ed.destroy();
      form.remove();
      editing = null;
      unlockAll();
    };
    const save = h("button", { type: "button", class: "primary", onclick: async () => {
      const t = title.value.trim();
      if (!t) {
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, "标题不能空着。"));
        return;
      }
      save.disabled = true;
      const item = { kind: kind.value, title: t, body: ed.markdown(), tags: splitTags(tags.value) };
      if (review.value) item.review_by = review.value;
      if (owner.value.trim() !== (d.defaults.owner || "")) item.owner = owner.value.trim();
      if (!await page.add(at, item, status)) save.disabled = false;
    } }, "保存");
    const cancel = h("button", { type: "button", class: "secondary", onclick: close }, "放弃");
    form = h("section", { class: "panel item-section new-item" },
      h("h2", {}, at >= d.items.length ? "在最后加一条" : `加在「${d.items[at].title}」前面`),
      h("div", { class: "edit-grid" },
        holder,
        h("div", { class: "props" },
          h("label", {}, "标题", title),
          h("label", {}, "类型", kind),
          h("label", {}, "标签", tags),
          h("label", {}, "负责人", owner),
          h("label", {}, "复核日期（空着表示不用复核）", review))),
      h("div", { class: "actions" }, save, cancel),
      status);
    list.insertBefore(form, list.children[at] || null);
    editing = { dirty: () => !!title.value.trim() || ed.dirty(), destroy: () => ed.destroy() };
    lockOthers(form);
    title.focus();
  }

  // 这一页上待审核的一条提议（docs/editor.md E4）：在要改的那一条下面标出差异（新建的单独一块，全是加的），
  // 就地接受、改了再接受、拒绝。走的是审核页同样的接口（/api/proposals/{id}/accept、reject），结果和审计都一样。
  function proposalBox(d, it, p, editor) {
    const holder = h("div", { class: "blocks" });
    const status = h("div", { role: "status" });
    const actions = h("div", { class: "actions" });
    const gone = p.item_id && !it;
    const over = p.stale ? h("input", { type: "checkbox", class: "proposal-over" }) : null;
    const overValue = () => (over && over.checked ? p.current_revision : undefined);
    const who = p.proposer_role ? `${p.proposer_name}（岗位 ${p.proposer_role}）` : `${p.proposer_name}（审核的人）`;
    const what = p.promotion ? "晋升" : (ACTION[p.action] || p.action);

    // 标题、标签、复核日期改了的，一行一行写出来；正文的差异显示成块。
    const props = [];
    const change = (label, from, to) => {
      if (from === to) return;
      props.push(h("div", { class: "prop-change" }, `${label}：`,
        from ? h("del", { class: "diff-removed" }, from) : null, from && to ? " → " : null,
        to ? h("ins", { class: "diff-added" }, to) : null));
    };
    if (p.action === "create") {
      change("标题", "", p.title);
      change("类型", "", kindWord(p.kind));
      change("标签", "", p.tags.join("、"));
      change("复核", "", p.review_by || "");
    } else if (it && p.action !== "archive") {
      change("标题", it.title, p.title);
      change("标签", it.tags.join("、"), p.tags.join("、"));
      change("复核", it.review_by || "", p.review_by || "");
    }

    let shown = null;
    function showChanges() {
      if (shown) shown.destroy();
      const before = it ? it.body : "";
      const after = p.action === "archive" ? "" : p.body;
      shown = editor.showDiff(holder, before, after, { assets: assetsFor(d.path), mentions: mentionsFor() });
      if (!shown.ok) {
        holder.replaceChildren(h("div", { class: "note warn" }, `提议的正文里有${shown.unsupported.join("、")}，编辑器表示不了，下面是原文。`),
          h("pre", { class: "body" }, after || "（空）"));
      } else if (shown.same && p.action !== "archive") {
        holder.replaceChildren(h("p", { class: "muted small" }, "正文没有改。"));
      }
    }

    async function send(path, payload, okText) {
      if (p.stale && path.endsWith("/accept") && !over.checked) {
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, `先勾上“我看过现在的第 ${p.current_revision} 版”。`));
        return false;
      }
      actions.querySelectorAll("button").forEach((b) => { b.disabled = true; });
      status.replaceChildren(h("p", { class: "muted" }, "正在处理…"));
      try {
        const r = await api("POST", path, payload);
        editing = null;
        const where = r.path ? `，写进 ${r.path}，提交 ${short(r.commit)}` : "";
        await showFile(d.path, `${okText}「${p.title}」${where}${remoteNote(r.remote)}。`, r.commit ? { commit: r.commit } : undefined);
        return true;
      } catch (e) {
        actions.querySelectorAll("button").forEach((b) => { b.disabled = false; });
        if (e.status === 401) return false;
        let msg = e.message;
        if (e.body.code === "stale") msg += "（重新打开这一页看现在的内容）";
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, msg));
        return false;
      }
    }
    const accept = () => send(`/api/proposals/${enc(p.id)}/accept`, { over: overValue() }, "已接受");

    // 改了再接受：提议的正文放进编辑器里改，标题在旁边。
    function startEdit() {
      if (editing) {
        status.replaceChildren(h("div", { class: "note warn", role: "alert" }, "一次改一处：先改完或放弃正在改的那条。"));
        return;
      }
      const title = h("input", { type: "text", class: "prop-title", value: p.title, "aria-label": "标题" });
      const note = h("input", { type: "text", class: "accept-note", placeholder: "可以不写", "aria-label": "备注" });
      const box = h("div", { class: "blocks" });
      const ed = editor.editBody(box, p.body, { assets: assetsFor(d.path, status), mentions: mentionsFor() });
      if (!ed.ok) {
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, `提议的正文里有${ed.unsupported.join("、")}，编辑器表示不了，到审核页里改。`));
        return;
      }
      if (shown) { shown.destroy(); shown = null; }
      editing = { dirty: () => ed.dirty() || title.value !== p.title, destroy: () => ed.destroy() };
      holder.replaceChildren(h("div", { class: "edit-grid" }, box,
        h("div", { class: "props" }, h("label", {}, "标题", title), h("label", {}, "备注（记进审计）", note))));
      const save = h("button", { type: "button", class: "primary", onclick: async () => {
        const t = title.value.trim();
        if (!t) {
          status.replaceChildren(h("div", { class: "note err", role: "alert" }, "标题不能空着。"));
          return;
        }
        const payload = { over: overValue(), note: note.value };
        if (t !== p.title) payload.title = t;
        if (ed.dirty()) payload.body = ed.markdown();
        if (!await send(`/api/proposals/${enc(p.id)}/accept`, payload, "已改好并接受")) save.disabled = false;
      } }, "保存并接受");
      const cancel = h("button", { type: "button", class: "secondary", onclick: () => {
        ed.destroy();
        editing = null;
        status.replaceChildren();
        showChanges();
        buttons();
        unlockAll();
      } }, "放弃");
      actions.replaceChildren(save, cancel);
      status.replaceChildren(h("p", { class: "muted small" }, "改的是提议的正文；保存会接受这条提议，写成上下文仓库里的一个提交。"));
      lockOthers(actions);
      ed.focus();
    }

    function startReject() {
      const why = h("input", { type: "text", class: "reject-note", placeholder: "比如：重复了、说法不对", "aria-label": "为什么拒绝" });
      status.replaceChildren(h("form", { class: "stack", onsubmit: (ev) => {
        ev.preventDefault();
        send(`/api/proposals/${enc(p.id)}/reject`, { note: why.value }, "已拒绝");
      } },
      h("label", {}, "为什么拒绝（记进审计）", why),
      h("div", { class: "actions" }, h("button", { type: "submit", class: "danger" }, "拒绝这条提议"))));
      why.focus();
    }

    function buttons() {
      actions.replaceChildren(
        gone ? null : h("button", { type: "button", class: "primary", onclick: accept }, p.action === "archive" ? "接受（归档）" : "接受"),
        gone || p.action === "archive" ? null : h("button", { type: "button", class: "secondary", onclick: startEdit }, "改了再接受"),
        h("button", { type: "button", class: "danger", onclick: startReject }, "拒绝"),
        h("a", { class: "small", href: `#/proposals/${enc(p.id)}` }, "在审核页看"));
    }

    showChanges();
    buttons();
    const head = p.action === "create" ? `提议新加一条：${p.title}`
      : p.action === "archive" ? "提议归档这一条"
        : p.promotion ? `提议把这一条晋升到 ${p.promotion.to}` : `${what}提议`;
    return h("div", { class: "proposal", "data-proposal": p.id },
      h("h3", {}, head),
      h("div", { class: "meta" },
        h("span", {}, who), h("span", {}, `${p.created_at} UTC`),
        p.conflicts ? h("span", {}, `有 ${p.conflicts} 条相近的条目，到审核页对照`) : null),
      p.reason ? h("p", { class: "small" }, `理由：${p.reason}`) : null,
      p.promotion ? h("div", { class: "note" }, `批准以后写进 ${p.promotion.to} 的一条新的，这一条变成被取代。`) : null,
      p.stale ? h("div", { class: "note warn" },
        `这一条在提议之后被人改过：提议时是第 ${p.base_revision} 版，现在是第 ${p.current_revision} 版。下面是和现在的比，接受会写成提议的样子；要保留别人的改动，用“改了再接受”。`,
        h("label", { class: "inline" }, over, ` 我看过现在的第 ${p.current_revision} 版，照样接受`)) : null,
      props.length ? h("div", { class: "prop-changes" }, props) : null,
      holder, actions, status);
  }

  // 文件里的一条：平时只读显示；点“改这一条”进这一条的房间和别人一起改，旁边是标题、标签、复核日期。
  // 不用点保存，停手几秒服务端写成一个提交（docs/editor.md E5）。
  function fileSection(d, it, editor, handles, i, page) {
    const body = h("div", { class: "blocks" });
    const status = h("div", { role: "status" });
    const actions = h("div", { class: "actions" });
    const setHandle = (x) => {
      if (handles[i]) handles[i].destroy();
      handles[i] = x;
    };
    const editable = it.id && it.revision !== null && it.revision !== undefined;
    const last = i === d.items.length - 1;
    // 上移、下移、在下面加一条、归档：整页保存，马上做成一个提交。归档要点两次。
    const tools = () => {
      if (!page.ready) return [];
      let armed = null;
      const archive = h("button", { type: "button", class: "danger", onclick: () => {
        if (!armed) {
          archive.textContent = "再点一次确认归档";
          armed = setTimeout(() => { archive.textContent = "归档"; armed = null; }, 4000);
          return;
        }
        clearTimeout(armed);
        archive.disabled = true;
        page.archive(i, status).then((r) => { if (!r) archive.disabled = false; });
      } }, "归档");
      const move = (delta, label, fixed) => h("button", {
        type: "button", class: "secondary", disabled: fixed, "data-fixed": fixed,
        onclick: () => page.move(i, delta, status),
      }, label);
      return [
        move(-1, "上移", i === 0),
        move(1, "下移", last),
        h("button", { type: "button", class: "secondary", onclick: () => page.openNew(i + 1) }, "在下面加一条"),
        archive,
      ];
    };

    function readOnly() {
      editing = null;
      body.replaceChildren();
      status.replaceChildren();
      const s = editor.showBody(body, it.body, { assets: assetsFor(d.path), mentions: mentionsFor() });
      if (!s.ok) {
        setHandle(null);
        body.replaceChildren(
          h("div", { class: "note warn" }, `这一条有${s.unsupported.join("、")}，编辑器第一版还表示不了，下面是原文；要改到条目页里改 Markdown。`),
          h("pre", { class: "body" }, it.body || "（空）"));
        actions.replaceChildren(...tools());
        return;
      }
      setHandle(s);
      actions.replaceChildren(editable
        ? h("button", { type: "button", class: "secondary", onclick: startCollab }, "改这一条")
        : null, ...tools());
      unlockAll();
    }

    // 和别人一起改（docs/editor.md E5）：进这一条的房间，别人的改动、光标马上看得到；不用点保存，
    // 停手几秒服务端写成一个提交（提交者是最后改的人）。“改完了”是马上写、写好了回到只读。
    // 不存草稿：没写进去的在服务端的房间里（也存进 PG），下一个进来的人接着改。
    function startCollab() {
      if (editing) {
        status.replaceChildren(h("div", { class: "note warn", role: "alert" }, "一次改一处：先改完或放弃正在改的那条。"));
        return;
      }
      const title = h("input", { type: "text", class: "prop-title", value: it.title, "aria-label": "标题" });
      const tags = h("input", { type: "text", class: "prop-tags", value: it.tags.join("、"), placeholder: "用顿号或逗号隔开", "aria-label": "标签" });
      const review = h("input", { type: "date", class: "prop-review", value: it.review_by || "", "aria-label": "复核日期" });
      const kind = kindSelect(it.kind);
      const owner = ownerInput(it.owner);
      const state = h("span", { class: "muted small collab-state", role: "status" }, "正在连上…");
      const people = h("span", { class: "muted small collab-people" });
      const holder = h("div", { class: "blocks" });
      const scheme = location.protocol === "https:" ? "wss" : "ws";
      let last = null;
      let leaving = null;
      const c = editor.collabBody(holder, {
        url: `${scheme}://${location.host}/collab/${enc(it.id)}`,
        token: token() || "",
        user: { name: me.name, color: colorFor(me.name) },
        assets: assetsFor(d.path, status),
        mentions: mentionsFor(),
        onStatus: (st) => {
          last = st;
          showState(st);
          if (leaving && ["saved", "stale", "error", "closed"].includes(st.state)) leaving();
        },
        onMeta: (m) => {
          title.value = m.title;
          tags.value = m.tags.join("、");
          review.value = m.review_by;
          // 之前播的种里没有类型、负责人：照这一条现在的显示。
          if (m.kind) kind.value = m.kind;
          owner.value = m.kind ? m.owner : it.owner || "";
        },
        onPeople: (names) => {
          const others = [...new Set(names)];
          people.textContent = others.length ? `${others.join("、")} 也在改` : "现在只有你在改";
        },
        // 重连以后换成了现在的版本，手里改的没接上：列出来让人复制。
        onLost: (md) => status.append(h("div", { class: "note warn lost-note", role: "status" },
          "换成了现在的版本，这里之前改的没接上。下面是之前这里的正文，要的话复制下来：",
          h("pre", { class: "body" }, md || "（空）"))),
      });
      title.addEventListener("input", () => c.setMeta({ title: title.value.trim() }));
      tags.addEventListener("input", () => c.setMeta({ tags: splitTags(tags.value) }));
      review.addEventListener("input", () => c.setMeta({ review_by: review.value }));
      kind.addEventListener("change", () => c.setMeta({ kind: kind.value }));
      owner.addEventListener("input", () => c.setMeta({ owner: owner.value.trim() }));
      setHandle(c);
      editing = { dirty: () => c.pending(), destroy: () => c.destroy() };
      body.replaceChildren(h("div", { class: "edit-grid" },
        holder,
        h("div", { class: "props" },
          h("label", {}, "标题", title),
          h("label", {}, "类型", kind),
          h("label", {}, "标签", tags),
          h("label", {}, "负责人", owner),
          h("label", {}, "复核日期（空着表示不用复核）", review))));
      const done = h("button", { type: "button", class: "primary", onclick: finish }, "改完了");
      actions.replaceChildren(done, state, people);
      const help = h("p", { class: "muted small" },
        "和别人一起改：打的字、光标别人马上看得到；不用点保存，停手几秒就写成上下文仓库里的一个提交（提交者是最后改的人）。点“改完了”马上写，写好了回到只读。Ctrl/⌘-Z 只撤销你自己改的。断线了照样能打字，连上以后接着同步。");
      status.replaceChildren(help);
      lockOthers(actions);

      function showState(st) {
        const note = (cls, ...text) => status.replaceChildren(h("div", { class: `note ${cls}`, role: cls.startsWith("err") ? "alert" : "status" }, ...text));
        const reopen = () => h("div", { class: "actions" },
          h("button", { type: "button", class: "secondary", onclick: () => { c.destroy(); editing = null; showFile(d.path); } }, "重新打开"));
        switch (st.state) {
          case "connecting": state.textContent = "正在连上…"; break;
          case "waiting": state.textContent = `等${st.editors.length ? ` ${st.editors.join("、")} ` : "别人"}把内容准备好…`; break;
          case "live":
            state.textContent = `第 ${st.revision} 版，改了会自动写进去`;
            // 停下、断线的提示换回说明（换成现在的版本时列出来的旧正文留着）。
            if (status.querySelector(".collab-note")) status.replaceChildren(help, ...status.querySelectorAll(".lost-note"));
            c.focus();
            break;
          case "saved":
            state.textContent = st.commit
              ? `已写进去：第 ${st.revision} 版，提交 ${short(st.commit)}（${st.by}）`
              : "写进去的和现在的一样，没有新的提交";
            break;
          case "reconnecting":
            state.textContent = "连接断了，正在重连…";
            note("warn collab-note", "和服务的连接断了，正在重连。照样能打字，连上以后接着同步、写进去。");
            break;
          case "stale":
            state.textContent = "先不写进去";
            showOutside(st);
            break;
          case "error":
            state.textContent = "没写进去，过一会儿再试";
            note("err collab-note", `写提交出了错：${st.message}`);
            break;
          case "closed":
            state.textContent = "连不上了";
            if (st.code === 4001) { setToken(null); me = null; showLogin(st.reason || "要重新登录"); return; }
            note("err collab-note", st.code === 4004
              ? "这一条没有了（归档了，或者不生效了），这里改的写不进去。下面是这里的正文，要的话复制下来。"
              : `和服务的连接断了${st.reason ? `（${st.reason}）` : ""}，不再重连。下面是这里的正文，要的话复制下来。`,
            h("pre", { class: "body" }, c.markdown() || "（空）"), reopen());
            break;
        }
      }

      // 房间外面先改了：这里改的先不写，接着能改。列出现在的版本和这里的不同，让人选覆盖还是丢掉。
      async function showOutside(st) {
        const note = (...text) => status.replaceChildren(h("div", { class: "note err collab-note", role: "alert" }, ...text));
        if (st.gone || st.current === null) {
          note("这一条在房间外面归档了（或者不生效了），这里改的写不进去。下面是这里的正文，要的话复制下来。",
            h("pre", { class: "body" }, c.markdown() || "（空）"),
            h("div", { class: "actions" }, h("button", { type: "button", class: "secondary", onclick: () => { c.destroy(); editing = null; showFile(d.path); } }, "关掉")));
          return;
        }
        const diff = h("div", { class: "blocks outside-diff" }, h("p", { class: "muted small" }, "正在取现在的版本…"));
        const overwrite = h("button", { type: "button", class: "primary", onclick: () => { overwrite.disabled = true; c.overwrite(st.current); } }, "用这里的覆盖");
        const discard = h("button", { type: "button", class: "secondary", onclick: () => { discard.disabled = true; c.discard(); } }, "丢掉这里改的，从现在的版本开始");
        note(`房间外面先改了这一条（现在是第 ${st.current} 版），这里改的先不写进去，可以接着改。下面是现在的版本和这里的不同：绿的是这里有、现在的版本没有的，红的是现在的版本有、这里没有的。把要留的合进来以后点“用这里的覆盖”（我看过第 ${st.current} 版）；或者丢掉这里改的。`,
          diff, h("div", { class: "actions" }, overwrite, discard));
        try {
          const now = (await api("GET", `/api/items/${enc(it.id)}`)).item;
          diff.replaceChildren();
          const shown = editor.showDiff(diff, now.body, c.markdown(), { assets: assetsFor(d.path), mentions: mentionsFor() });
          if (!shown.ok) diff.replaceChildren(h("pre", { class: "body" }, now.body || "（空）"));
          else if (shown.same) diff.replaceChildren(h("p", { class: "muted small" }, "正文一样（可能只改了标题、类型、标签、负责人、复核日期）。"));
        } catch (e) {
          diff.replaceChildren(h("p", { class: "muted small" }, `取不到现在的版本：${e.message}`));
        }
      }

      // 改完了：让服务端马上写；没有要写的就直接走，等写好（或者停下、出错、断开）了回到只读。
      function finish() {
        done.disabled = true;
        const go = () => {
          leaving = null;
          const st = last;
          c.destroy();
          editing = null;
          const flash = st && st.state === "saved" && st.commit
            ? `已写进去「${title.value.trim() || it.title}」：第 ${st.revision} 版，提交 ${short(st.commit)}。` : undefined;
          showFile(d.path, flash, flash ? { id: it.id, revision: st.revision } : undefined);
        };
        if (last && last.state === "reconnecting" && c.pending()) {
          done.disabled = false;
          status.replaceChildren(help, h("div", { class: "note warn", role: "alert" }, "还没连上，改的还没写进去。连上以后再点“改完了”。"));
          return;
        }
        if (!last || last.state !== "live" && last.state !== "saved" || !c.pending()) return go();
        state.textContent = "正在写进去…";
        leaving = go;
        c.flush();
        setTimeout(() => { if (leaving) go(); }, 15000);
      }
    }

    readOnly();
    const offers = (d.proposals || []).filter((p) => it.id && p.item_id === it.id);
    const sectionEl = h("section", { class: "panel item-section", "data-item": it.id || "" },
      h("h2", { class: "item-head" },
        dragHandle(),
        it.id ? h("a", { href: `#/items/${enc(it.id)}` }, it.title) : it.title),
      h("div", { class: "meta" },
        badge(kindWord(it.kind)),
        h("span", {}, it.id ? `第 ${it.revision ?? "?"} 版` : "还没有 id（tcms assign-ids），先不能改"),
        it.tags.length ? h("span", {}, it.tags.join("、")) : null,
        it.owner ? h("span", {}, `负责人 ${it.owner}`) : null,
        it.review_by ? h("span", {}, `复核 ${it.review_by}`) : null,
        offers.length ? badge(`${offers.length} 条提议待审核`, "open") : null,
        it.collab ? badge(it.collab.editors.length ? `${it.collab.editors.join("、")} 正在一起改` : "一起改的还没写进去", "open collab-badge") : null),
      body, actions, status,
      offers.map((p) => proposalBox(d, it, p, editor)));
    dropTarget();
    return sectionEl;

    // 拖动排序：按住标题左边的把手拖到别的条目上，落在那一条的上半截是放在它前面，下半截是放在它后面。
    // 改着一条、加着一条时不能拖。键盘用“上移”“下移”。
    function dragHandle() {
      if (!page.ready || d.items.length < 2) return null;
      return h("span", {
        class: "drag-handle", draggable: "true", title: "拖动排序", "aria-hidden": "true",
        ondragstart: (ev) => {
          if (editing) return ev.preventDefault();
          dragging = i;
          ev.dataTransfer.effectAllowed = "move";
          ev.dataTransfer.setData("text/plain", it.title);
          sectionEl.classList.add("dragging");
        },
        ondragend: () => {
          dragging = null;
          document.querySelectorAll(".item-section").forEach((el) => el.classList.remove("dragging", "drop-before", "drop-after"));
        },
      }, "⋮⋮");
    }
    function dropTarget() {
      const after = (ev) => {
        const r = sectionEl.getBoundingClientRect();
        return ev.clientY > r.top + r.height / 2;
      };
      sectionEl.addEventListener("dragover", (ev) => {
        if (dragging === null || dragging === i) return;
        ev.preventDefault();
        ev.dataTransfer.dropEffect = "move";
        const a = after(ev);
        sectionEl.classList.toggle("drop-after", a);
        sectionEl.classList.toggle("drop-before", !a);
      });
      sectionEl.addEventListener("dragleave", () => sectionEl.classList.remove("drop-before", "drop-after"));
      sectionEl.addEventListener("drop", (ev) => {
        if (dragging === null || dragging === i) return;
        ev.preventDefault();
        const from = dragging;
        let to = after(ev) ? i + 1 : i;
        if (from < to) to -= 1;
        sectionEl.classList.remove("drop-before", "drop-after");
        if (to !== from) page.reorder(from, to, status);
      });
    }
  }



  const scopeWord = (s) => (s === "org" ? "全公司（org）" : s.startsWith("team:") ? `团队 ${s.slice(5)}（${s}）` : s);

  // 晋升：做成一条提议（换了范围的取代），进待审核的列表，要再批准一次才生效。
  function promoteItem(it, targets) {
    return promoteForm({
      items: [it], targets, reason: "", suffix: "",
      hint: `批准以后在新的范围里写一条一样的，取代 ${it.scope} 里的这一条；能看到新范围的 agent 都会用上它。`,
    });
  }

  // 晋升的表单。几条里挑一条（系统找的候选）时多一个“提哪一条”。`suffix` 让一页上的几个表单 id 不重复。
  function promoteForm({ items, targets, reason: initial, suffix, hint }) {
    const which = items.length > 1
      ? h("select", { id: `promote-item${suffix}` }, items.map((it) => h("option", { value: it.id }, `${it.scope}：${it.title}`)))
      : null;
    const to = h("select", { id: `promote-to${suffix}` }, targets.map((t) => h("option", { value: t }, scopeWord(t))));
    const reason = h("textarea", { id: `promote-reason${suffix}`, class: "reason", rows: 3, placeholder: "比如：几个岗位都要用到" });
    reason.value = initial;
    const go = h("button", { type: "submit", class: "secondary" }, "做成一条晋升提议");
    const note = h("div", {});
    return h("form", {
      class: "stack panel", id: `promote-form${suffix}`,
      onsubmit: async (ev) => {
        ev.preventDefault();
        if (!reason.value.trim()) {
          note.replaceChildren(h("div", { class: "note warn", role: "alert" }, "写一句为什么要提到更大的范围。"));
          return;
        }
        const id = which ? which.value : items[0].id;
        go.disabled = true;
        note.replaceChildren(h("p", { class: "muted" }, "正在提…"));
        try {
          const r = await api("POST", `/api/items/${enc(id)}/promote`, { to: to.value, reason: reason.value });
          history.pushState(null, "", `#/proposals/${enc(r.proposal_id)}`);
          setTab("proposals");
          await showProposal(r.proposal_id, r.duplicate
            ? "一样的晋升已经有一条在等审核，这就是那一条。"
            : "已做成一条晋升提议，批准以后才生效。");
        } catch (e) {
          go.disabled = false;
          if (e.status === 401) return;
          note.replaceChildren(h("div", { class: "note err", role: "alert" }, e.message));
        }
      },
    },
    which ? h("label", {}, "提哪一条", which) : null,
    h("label", {}, "提到", to),
    h("label", {}, "理由（审核的人会看到）", reason),
    h("div", { class: "actions" }, go),
    note,
    h("p", { class: "muted small" }, hint));
  }

  // ---------- 整理提议 ----------

  const ARCHIVE_WHY = { stale: "过时", done: "做完了", wrong: "写错了" };
  // 步骤里的一条：链到条目页，带提议时的版本号。
  const opItem = (it) => h("span", {},
    h("a", { href: `#/items/${enc(it.id)}` }, it.title || it.id),
    h("span", { class: "muted small" }, `（${it.id}，第 ${it.revision} 版）`));
  const joined = (nodes) => nodes.flatMap((n, i) => (i ? ["、", n] : [n]));
  const stepText = (op) => (op.op === "merge"
    ? ["合并：留 ", opItem(op.keep), "，并进去的归档：", ...joined(op.merge.map(opItem))]
    : [`归档（${ARCHIVE_WHY[op.reason] || op.reason}）：`, opItem(op)]);

  // 整理提议：一步一行。待审核时打开就标出哪几步会因为版本号对不上被跳过（勾不上），能做的默认勾上，可以勾掉几步再批准。
  function showTidyProposal(d, flash) {
    const p = d.proposal;
    const open = p.status === "open";
    const steps = d.tidy.steps;
    const status = h("div", { id: "action-status" });
    const parts = [
      h("div", { class: "crumbs" }, h("a", { href: "#/proposals" }, "← 提议列表")),
      h("h1", {}, p.title),
      h("div", { class: "badges" },
        badge(STATUS[p.status] || p.status, p.status), badge("整理"), badge(p.scope), badge(kindWord(p.kind))),
      flash ? h("div", { class: "note ok", role: "status" }, flash) : null,
      h("div", { class: "panel" }, fields([
        ["提议人", p.proposer_role
          ? `${p.proposer_name}（${p.proposer_token}，岗位 ${p.proposer_role}）`
          : `${p.proposer_name}（${p.proposer_token}，审核的人）`],
        ["提的时间", `${p.created_at} UTC`],
        ["范围", p.scope],
        ["理由", p.reason],
        ["脱敏", p.redacted ? `抹掉了 ${p.redacted} 处像密钥的内容` : null],
        ["处理", open ? null : `${STATUS[p.status]}：${p.decided_by || "-"}，${p.decided_at || "-"} UTC${p.decision_note ? "，备注：" + p.decision_note : ""}`],
        ["提交", p.result_commit ? h("code", {}, p.result_commit) : null],
      ])),
      h("p", { class: "muted small" }, open
        ? "只动这个范围里的记忆：合并时留下的那条原样不动，其余归档；归档就是从文件里删掉那一条，git 里留着历史，要撤销就 revert 那个提交。批准时逐步查版本号，对不上的那步跳过（下面已经标出来），其余照做，做成一个提交，提交信息一步一行。"
        : "做了哪几步、跳过哪几步和为什么，写在提交信息里。"),
      h("h2", {}, `步骤（${steps.length} 步）`),
    ];
    const boxes = [];
    const go = open ? h("button", { type: "button", class: "primary", id: "tidy-accept" }) : null;
    const refresh = () => {
      const n = boxes.filter((b) => b.checked).length;
      go.textContent = `接受勾上的 ${n} 步`;
      go.disabled = n === 0;
    };
    parts.push(h("ol", { class: "tidy-steps" }, steps.map((s) => {
      const box = open
        ? h("input", { type: "checkbox", class: "step-on", "data-step": s.step, checked: s.done, disabled: !s.done, onchange: refresh })
        : null;
      if (box) boxes.push(box);
      return h("li", { class: "tidy-step", "data-step": s.step },
        h("label", {}, box, h("span", {}, stepText(s.op))),
        open && s.reason ? h("div", { class: "note warn skip-reason" }, `会跳过：${s.reason}`) : null);
    })));
    if (!open) return render(...parts);

    const busy = (on) => box.querySelectorAll("button").forEach((b) => { b.disabled = on; });
    async function send(path, body, ok) {
      busy(true);
      status.replaceChildren(h("p", { class: "muted" }, "正在处理…"));
      try {
        const r = await api("POST", path, body);
        await showProposal(p.id, ok(r));
      } catch (e) {
        busy(false);
        refresh();
        if (e.status === 401) return;
        status.replaceChildren(h("div", { class: "note err", role: "alert" }, e.message));
      }
    }
    go.addEventListener("click", () => {
      // 只报人勾掉的；会跳过的那几步批准时自己跳过，原因照实写。
      const skip = boxes.filter((b) => !b.checked && !b.disabled).map((b) => Number(b.dataset.step));
      send(`/api/proposals/${enc(p.id)}/accept`, { skip }, (r) =>
        `已接受：${r.tidy_summary}，提交 ${short(r.commit)}${r.already_applied ? "（之前已经做过了，这次只记下接受）" : ""}${remoteNote(r.remote)}。`);
    });
    const why = h("input", { type: "text", id: "reject-note", placeholder: "比如：这几条说的不是一回事" });
    const rejectForm = h("form", {
      class: "stack", hidden: true, id: "reject-form",
      onsubmit: (ev) => {
        ev.preventDefault();
        send(`/api/proposals/${enc(p.id)}/reject`, { note: why.value }, () => "已拒绝。");
      },
    },
    h("label", {}, "为什么拒绝（记进审计）", why),
    h("div", { class: "actions" }, h("button", { type: "submit", class: "danger" }, "拒绝这条提议")));
    const box = h("div", { class: "panel" },
      h("div", { class: "actions" },
        go,
        h("button", { type: "button", class: "danger", id: "reject", onclick: () => { rejectForm.hidden = !rejectForm.hidden; } }, "拒绝")),
      rejectForm);
    refresh();
    parts.push(h("h2", {}, "处理"), box, status);
    render(...parts);
  }

  // ---------- 可以整理的 ----------

  // 系统找的整理候选：同一个范围里相近的记忆。每组挑一条留下（或者这组先不动），一个范围做成一条整理提议，批准以后才生效。
  async function showTidy() {
    const data = await api("GET", "/api/tidy");
    const sections = data.scopes.map((s, si) => {
      const picks = [];
      const groups = s.groups.map((g, gi) => {
        const name = `keep-${si}-${gi}`;
        const meta = (it) => h("span", { class: "meta" }, `${it.id} · 第 ${it.revision} 版 · ${it.path}`);
        if (g.pending) {
          return h("div", { class: "panel tidy-group", "data-group": gi },
            g.items.map((it) => h("div", { class: "tidy-item" },
              h("a", { class: "title", href: `#/items/${enc(it.id)}` }, it.title), meta(it))),
            h("p", { class: "muted small" }, "这一组已经在一条整理提议里等审核：",
              h("a", { href: `#/proposals/${enc(g.pending)}` }, g.pending)));
        }
        const radios = g.items.map((it) => h("input", { type: "radio", name, value: it.id, checked: it.id === g.keep }));
        const none = h("input", { type: "radio", name, value: "" });
        picks.push({ g, radios: [...radios, none] });
        return h("div", { class: "panel tidy-group", "data-group": gi },
          g.items.map((it, i) => h("label", { class: "tidy-item" }, radios[i],
            h("span", {},
              h("span", { class: "title" }, it.title), " ",
              h("a", { class: "small", href: `#/items/${enc(it.id)}` }, "打开"),
              meta(it),
              it.excerpt ? h("span", { class: "excerpt" }, it.excerpt) : null))),
          h("label", { class: "tidy-item tidy-none muted" }, none, h("span", {}, "这组先不动")));
      });
      let form = null;
      if (picks.length) {
        const reason = h("textarea", { id: `tidy-reason-${si}`, class: "reason", rows: 3 });
        reason.value = "这几组说的是同一件事，每组留一条，其余并进去。";
        const go = h("button", { type: "submit", class: "secondary tidy-submit" }, "做成一条整理提议");
        const note = h("div", {});
        const warn = (m) => note.replaceChildren(h("div", { class: "note warn", role: "alert" }, m));
        form = h("form", {
          class: "stack panel", id: `tidy-form-${si}`,
          onsubmit: async (ev) => {
            ev.preventDefault();
            const ref = (it) => ({ id: it.id, revision: it.revision });
            const steps = [];
            for (const { g, radios } of picks) {
              const keep = radios.find((r) => r.checked);
              if (!keep || !keep.value) continue;
              steps.push({
                op: "merge",
                keep: ref(g.items.find((it) => it.id === keep.value)),
                merge: g.items.filter((it) => it.id !== keep.value).map(ref),
              });
            }
            if (!steps.length) return warn("每组都选了“这组先不动”，没有要整理的。");
            if (!reason.value.trim()) return warn("写一句为什么要整理。");
            go.disabled = true;
            note.replaceChildren(h("p", { class: "muted" }, "正在提…"));
            try {
              const r = await api("POST", "/api/tidy", { scope: s.scope, reason: reason.value, steps });
              history.pushState(null, "", `#/proposals/${enc(r.proposal_id)}`);
              setTab("proposals");
              await showProposal(r.proposal_id, r.duplicate
                ? "一样的整理已经有一条在等审核，这就是那一条。"
                : "已做成一条整理提议，批准以后才生效。");
            } catch (e) {
              go.disabled = false;
              if (e.status === 401) return;
              note.replaceChildren(h("div", { class: "note err", role: "alert" }, e.message));
            }
          },
        },
        h("label", {}, "理由（审核的人会看到）", reason),
        h("div", { class: "actions" }, go),
        note,
        h("p", { class: "muted small" },
          `每组留下的那条原样不动，其余归档（提交信息和提议里写并进了哪条）。一次最多归档 ${s.max_archive} 条，多了会挡下，选几组“先不动”分几次提。做成提议以后要再批准一次才生效。`));
      }
      return h("section", { class: "tidy-scope", "data-scope": s.scope },
        h("h2", {}, `${s.scope}：${s.memories} 条记忆，一次最多归档 ${s.max_archive} 条`),
        groups, form);
    });
    render(
      h("h1", {}, "可以整理的记忆"),
      h("p", { class: "muted small" },
        `系统在同一个范围的记忆（memory）里找出说同一件事的几条：标题的词重合一半以上，或标签相近。每组建议留最近改过的那条，你可以换。人写的条目（规则、决定、事实等）不在这里整理，直接改。共 ${data.total} 组${data.total > data.limit ? `，只列前 ${data.limit} 组` : ""}${data.commit ? `；索引到提交 ${short(data.commit)}` : ""}。`),
      ...(sections.length ? sections : [h("div", { class: "panel" }, h("div", { class: "empty" }, "现在没有可以整理的记忆。"))]));
  }

  // ---------- 可以晋升的 ----------

  // 系统找的候选：几个岗位（或团队、项目）都写了的相近条目。挑一条做成晋升提议，批准以后才生效。
  async function showPromotions() {
    const data = await api("GET", "/api/promotions");
    const cards = data.candidates.map((c, n) => {
      const scopes = [...new Set(c.items.map((it) => it.scope))];
      const pending = c.items.find((it) => it.pending);
      const rows = c.items.map((it) => h("li", {},
        h("a", { class: "row", href: `#/items/${enc(it.id)}` },
          h("div", { class: "title" }, it.title),
          h("div", { class: "meta" },
            h("span", {}, `${it.scope} · ${kindWord(c.kind)}`),
            h("span", {}, `第 ${it.revision} 版`),
            it.pending ? badge("晋升提议在等审核", "open") : null))));
      return h("section", { class: "candidate" },
        h("h2", {}, `${scopes.join("、")} 都写了，建议提到${scopeWord(c.to)}`),
        h("div", { class: "panel" }, h("ul", { class: "list" }, rows)),
        pending
          ? h("p", { class: "muted small" }, "已经有一条晋升提议在等审核：",
            h("a", { href: `#/proposals/${enc(pending.pending)}` }, pending.pending))
          : promoteForm({
            items: c.items, targets: [c.to], suffix: `-${n}`,
            reason: `${scopes.join("、")} 都写了相近的${kindWord(c.kind)}，提到 ${c.to} 以后大家用同一条。`,
            hint: `批准以后在 ${c.to} 里写一条一样的，取代挑的那一条；另外几条留在原来的范围里，要收掉的话直接改上下文仓库里的 Markdown。`,
          }));
    });
    // 用得多的：一条一块，和上面一样挑了就做成晋升提议。
    const used = data.used.map((c, n) => {
      const it = c.item;
      const suffix = `-u${n}`;
      const roles = c.roles.join("、");
      return h("section", { class: "candidate" },
        h("h2", {}, `${it.scope} 里用得多，建议提到${scopeWord(c.to)}`),
        h("div", { class: "panel" }, h("ul", { class: "list" }, h("li", {},
          h("a", { class: "row", href: `#/items/${enc(it.id)}` },
            h("div", { class: "title" }, it.title),
            h("div", { class: "meta" },
              h("span", {}, `${it.scope} · ${kindWord(c.kind)}`),
              h("span", {}, `第 ${it.revision} 版`),
              h("span", {}, `${data.use_window_days} 天里用了 ${c.uses} 次（${c.days} 天），岗位 ${roles}`),
              it.pending ? badge("晋升提议在等审核", "open") : null))))),
        it.pending
          ? h("p", { class: "muted small" }, "已经有一条晋升提议在等审核：",
            h("a", { href: `#/proposals/${enc(it.pending)}` }, it.pending))
          : promoteForm({
            items: [it], targets: [c.to], suffix,
            reason: `过去 ${data.use_window_days} 天 ${roles} 用了 ${c.uses} 次，提到 ${c.to} 以后那里的岗位都能用上。`,
            hint: `批准以后在 ${c.to} 里写一条一样的，取代 ${it.scope} 里的这一条。只是用得多，别的岗位用不用得上要你判断。`,
          }));
    });
    const empty = h("div", { class: "panel" }, h("div", { class: "empty" }, "现在没有可以晋升的条目。"));
    render(
      h("h1", {}, "可以晋升的条目"),
      h("p", { class: "muted small" },
        `系统找出几个岗位（或团队、项目）都写了的相近条目：同一类型，标题的词重合一半以上或标签相近。几个岗位在同一个团队里时建议提到团队，不然提到全公司；要提到的范围里已经有相近的就不再列。共 ${data.total} 组${data.total > data.limit ? `，只列前 ${data.limit} 组` : ""}${data.commit ? `；索引到提交 ${short(data.commit)}` : ""}。`),
      ...(cards.length ? cards : [used.length ? h("p", { class: "muted" }, "现在没有几个范围都写了的相近条目。") : empty]),
      used.length ? h("h1", { class: "section" }, "用得多的条目") : null,
      used.length ? h("p", { class: "muted small" },
        `岗位、团队、项目里的条目，最近 ${data.use_window_days} 天被 agent 用了至少 ${data.min_uses} 次、在至少 ${data.min_use_days} 天里用过（按任务挑中放了全文、或者读了全文都算一次）。共 ${data.used_total} 条${data.used_total > data.limit ? `，只列前 ${data.limit} 条` : ""}。`) : null,
      ...used);
  }

  // ---------- 按岗位看包（docs/ade-context.md 4.8） ----------

  // 选岗位、团队、项目，写任务和预算，看编出来的包和每一条为什么在。团队选“按 teams.yaml”时不传，服务去查。
  const TEAM_AUTO = "*";
  const packForm = { role: "", team: TEAM_AUTO, project: "", task: "", budget: "", ran: false };
  const PLACEMENT = {
    prefix: ["固定前缀", "accepted"], full: ["全文", "accepted"], summary: ["摘要", "open"],
    title: ["只列标题", ""], omitted: ["没列出", "rejected"],
  };

  async function showPack() {
    const opts = await api("GET", "/api/pack-options");
    if (!packForm.role && opts.roles.length) packForm.role = opts.roles[0].role;
    if (!packForm.budget) packForm.budget = String(opts.budget.default);
    const autoTeam = (role) => {
      const r = opts.roles.find((x) => x.role === role);
      return r && r.team ? `按 teams.yaml（${r.team}）` : "按 teams.yaml（没写，不带团队）";
    };
    const role = h("select", { id: "pack-role" }, opts.roles.map((r) =>
      h("option", { value: r.role, selected: r.role === packForm.role },
        `${r.role}${r.over ? "（前缀太长）" : ""}`)));
    const team = h("select", { id: "pack-team" },
      h("option", { value: TEAM_AUTO }, autoTeam(packForm.role)),
      h("option", { value: "" }, "不带团队"),
      opts.teams.map((t) => h("option", { value: t }, t)));
    team.value = packForm.team;
    role.addEventListener("change", () => { team.options[0].textContent = autoTeam(role.value); });
    const project = h("select", { id: "pack-project" },
      h("option", { value: "" }, "不带项目"),
      opts.projects.map((p) => h("option", { value: p }, p)));
    project.value = packForm.project;
    const task = h("textarea", { id: "pack-task", class: "reason", rows: 3, placeholder: "这次在做什么，比如：写这周的宏观周报" });
    task.value = packForm.task;
    const budget = h("input", { type: "number", id: "pack-budget", min: opts.budget.min, max: opts.budget.max, value: packForm.budget });
    const form = h("form", {
      class: "stack panel", id: "pack-form",
      onsubmit: (ev) => {
        ev.preventDefault();
        Object.assign(packForm, {
          role: role.value, team: team.value, project: project.value,
          task: task.value, budget: budget.value.trim(), ran: true,
        });
        route();
      },
    },
    h("div", { class: "toolbar" },
      h("label", {}, "岗位", role), h("label", {}, "团队", team), h("label", {}, "项目", project),
      h("label", {}, "预算（token）", budget)),
    h("label", {}, "任务", task),
    h("div", { class: "actions" }, h("button", { type: "submit", class: "primary" }, "编包")));

    // 前缀体检：每个岗位（带 teams.yaml 里的团队、不带项目）的固定前缀有多长。
    const over = opts.roles.filter((r) => r.over);
    const health = over.length
      ? h("div", { class: "note warn", role: "status", id: "prefix-health" },
        `固定前缀超过 ${opts.prefix_limit} token 的岗位：`,
        over.map((r, i) => [i ? "、" : "", `${r.role}（约 ${r.prefix_tokens}）`]),
        "。编一个包看最长的是哪几条。")
      : null;
    const parts = [
      h("h1", {}, "按岗位看包"),
      h("p", { class: "muted small" },
        `和 agent 调 context_get 一样编一个包（用服务现在手上的条目），看每一条为什么在、在哪一级，每个范围占了多少 token。只是看，不算 agent 用到了条目。${opts.commit ? `索引到提交 ${short(opts.commit)}。` : ""}`),
      health,
      opts.roles.length ? form : h("div", { class: "panel" }, h("div", { class: "empty" }, "还没有岗位：teams.yaml 里没写，也没有岗位范围的条目。")),
    ];
    if (packForm.ran && packForm.role) {
      const qs = new URLSearchParams({ role: packForm.role, task: packForm.task, budget: packForm.budget });
      if (packForm.team !== TEAM_AUTO) qs.set("team", packForm.team);
      if (packForm.project) qs.set("project", packForm.project);
      try {
        parts.push(packResult(await api("GET", `/api/pack?${qs}`)));
      } catch (e) {
        if (e.status === 401) return;
        parts.push(failNote(e));
      }
    }
    render(...parts);
  }

  function packResult(d) {
    const p = d.pack;
    const ex = d.explain;
    const r = d.request;
    const groups = ["prefix", "full", "summary", "title", "omitted"].map((pl) => {
      const list = ex.entries.filter((e) => e.placement === pl);
      if (!list.length) return null;
      const total = pl === "omitted" ? d.omitted_total : list.length;
      return h("section", { class: "pack-group", "data-placement": pl },
        h("h2", {}, `${PLACEMENT[pl][0]}（${total} 条${total > list.length ? `，只列前 ${list.length} 条` : ""}）`),
        h("div", { class: "panel" }, h("ul", { class: "list" }, list.map((e) => h("li", {},
          h("a", { class: "row", href: `#/items/${enc(e.id)}` },
            h("div", { class: "title" }, e.title),
            h("div", { class: "meta" },
              badge(PLACEMENT[pl][0], PLACEMENT[pl][1]),
              h("span", {}, `${e.scope} · ${kindWord(e.kind)} · 第 ${e.revision} 版`),
              e.tokens ? h("span", {}, `约 ${e.tokens} token`) : null),
            h("div", { class: "why" }, e.why)))))));
    });
    const scopes = h("table", { class: "scopes" },
      h("thead", {}, h("tr", {}, ["范围", "前缀 token", "按任务挑的 token", "前缀", "全文", "摘要", "只列标题", "没列出"].map((t) => h("th", {}, t)))),
      h("tbody", {},
        ex.scopes.map((s) => h("tr", {}, [s.scope, s.prefix_tokens, s.task_tokens, s.prefix, s.full, s.summary, s.title, s.omitted].map((v) => h("td", {}, v)))),
        h("tr", {}, h("td", {}, "包头、小标题、最后一行"), h("td", { colspan: 7 }, `约 ${ex.other_tokens}`))));
    const check = ex.prefix_check;
    return h("div", { id: "pack-result" },
      h("p", { class: "small", id: "pack-summary" },
        `${r.role}${r.team ? ` · 团队 ${r.team}` : " · 不带团队"}${r.project ? ` · 项目 ${r.project}` : ""} · 预算 ${r.budget} · 今天 ${r.today}（UTC）。` +
        `固定前缀约 ${p.prefix_tokens} token，按任务挑的部分约 ${p.task_tokens} token；全文 ${p.included.length} 条（其中前缀 ${p.included.filter((i) => i.section === "prefix").length} 条），` +
        `目录 ${p.listed.length} 条（带摘要 ${p.summarized.length} 条），没列出 ${p.omitted} 条。`),
      d.notes.map((n) => h("div", { class: "note warn", role: "status" }, n)),
      p.warnings.map((n) => h("div", { class: "note warn", role: "status" }, n)),
      check ? h("div", { class: "note err", role: "alert", id: "prefix-check" },
        h("div", {}, `前缀体检：固定前缀约 ${check.tokens} token，超过了 ${check.limit}（常用预算 8000 的一半）。前缀总是整段给出，比预算还大时按任务挑的部分是空的。最长的几条：`),
        h("ul", {}, check.longest.map((e) => h("li", {},
          h("a", { href: `#/items/${enc(e.id)}` }, e.title), ` · ${e.scope} · ${kindWord(e.kind)} · 约 ${e.tokens} token`)))) : null,
      ex.terms.length
        ? h("p", { class: "muted small" }, `任务切出的词（${ex.terms.length} 个）：${ex.terms.join("、")}`)
        : h("p", { class: "muted small" }, "任务里没有能检索的词，没有条目命中。"),
      groups,
      h("h2", {}, "每个范围占了多少"),
      h("div", { class: "panel scroll" }, scopes),
      h("h2", {}, "编出来的包"),
      h("details", { class: "conflict", id: "pack-prefix" }, h("summary", {}, `固定前缀（放进系统提示词，约 ${p.prefix_tokens} token）`), h("pre", { class: "body" }, p.prefix)),
      h("details", { class: "conflict", id: "pack-task-text" }, h("summary", {}, `按任务挑的部分（放在对话开头，约 ${p.task_tokens} token）`), h("pre", { class: "body" }, p.task || "（空）")));
  }

  // 改单条的纯文本：标题、标签、复核日期、正文。类型、范围不在这里改。
  function editItem(it, status) {
    const title = h("input", { type: "text", id: "item-title", value: it.title });
    const tags = h("input", { type: "text", id: "item-tags", value: it.tags.join("、"), placeholder: "用顿号或逗号隔开" });
    const review = h("input", { type: "date", id: "item-review", value: it.review_by || "" });
    const kind = kindSelect(it.kind);
    kind.id = "item-kind";
    const owner = ownerInput(it.owner);
    owner.id = "item-owner";
    const body = h("textarea", { id: "item-body", value: it.body });
    const save = h("button", { type: "submit", class: "primary" }, "保存");
    const form = h("form", {
      class: "stack panel", id: "item-form",
      onsubmit: async (ev) => {
        ev.preventDefault();
        const change = { base_revision: it.revision };
        if (title.value !== it.title) change.title = title.value;
        if (body.value !== it.body) change.body = body.value;
        const newTags = tags.value.split(/[,，、]/).map((t) => t.trim()).filter(Boolean);
        if (newTags.join("\u0000") !== it.tags.join("\u0000")) change.tags = newTags;
        if (review.value !== (it.review_by || "")) change.review_by = review.value;
        if (kind.value !== it.kind) change.kind = kind.value;
        if (owner.value.trim() !== (it.owner || "")) change.owner = owner.value.trim();
        if (Object.keys(change).length === 1) {
          status.replaceChildren(h("div", { class: "note warn", role: "alert" }, "没有改动。"));
          return;
        }
        save.disabled = true;
        status.replaceChildren(h("p", { class: "muted" }, "正在保存…"));
        try {
          const r = await api("POST", `/api/items/${enc(it.id)}/edit`, change);
          await showItem(it.id, `已保存：第 ${r.revision} 版，写进 ${r.path}，提交 ${short(r.commit)}${remoteNote(r.remote)}。`);
        } catch (e) {
          save.disabled = false;
          if (e.status === 401) return;
          status.replaceChildren(h("div", { class: "note err", role: "alert" },
            e.body.code === "stale" ? `${e.message}（刷新一下页面看现在的内容）` : e.message));
        }
      },
    },
    h("label", {}, "标题", title),
    h("label", {}, "类型", kind),
    h("label", {}, "标签", tags),
    h("label", {}, "负责人", owner),
    h("label", {}, "复核日期（清空表示不用复核）", review),
    h("label", {}, "正文（Markdown，不能有一级、二级标题）", body),
    h("div", { class: "actions" }, save),
    h("p", { class: "muted small" }, "保存会直接做成上下文仓库里的一个提交，提交者是你。"));
    return form;
  }

  // 地址里带着登录码时先换会话。码只能用一次，先从地址栏和历史里去掉。
  async function start() {
    const code = local && location.hash.startsWith("#login=") ? location.hash.slice("#login=".length) : "";
    if (code) {
      history.replaceState(null, "", location.pathname);
      setToken(null);
      try {
        setToken((await api("POST", "/api/login", { code })).token);
      } catch (e) {
        if (e.status !== 401) render(failNote(e));
        return;
      }
    }
    route();
  }

  start();
})();
