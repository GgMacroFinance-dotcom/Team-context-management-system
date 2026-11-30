// 在浏览器里把编辑器点一遍（docs/editor.md E1 的验收）：打开整个文件、改一条（进这一条的房间，“改完了”写成提交）、
// 用 Markdown 快捷输入加块、勾待办、撤销；没改就“改完了”不提交；房间外面先改了时停下、列出不同；粘贴网页、代码编辑器里的 Markdown、
// 纯文本，复制出来是 Markdown；表格（加行、跳格、对齐）；斜杠菜单、编辑时改标题、类型、标签、负责人；改到一半点到别处，回来接着改；
// 正文里拖把手挪块、列表里拖一项、拖进拖出列表（鼠标、手指）、Alt+Shift+↑ 挪块；整页：上移下移、加一条、归档，别人先改了时整页停下。两个人一起改见 scripts/collab-walk.js。
// 对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。要装 Playwright 和 Chromium：
//
//   node scripts/editor-walk.js http://127.0.0.1:7351 tcms-demo [截图目录]
//
// 第二个参数是 review-demo.sh 的目录（读 reviewer.txt，查 repo/ 里的提交）。
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const [base, demo, shots] = process.argv.slice(2);
const reviewer = fs.readFileSync(path.join(demo, 'reviewer.txt'), 'utf8').trim();
const repo = path.join(demo, 'repo');
const FILE = 'role-macro/口径.md';
const RULE = 'ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE';
const STEPS = 'ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF';
const log = (...a) => console.log(...a);
let lastCheck = '';
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } lastCheck = msg; log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, ...args], { encoding: 'utf8' });
const fileText = () => fs.readFileSync(path.join(repo, FILE), 'utf8');

(async () => {
  const browser = await chromium.launch();
  // hasTouch：挪块那一步也用手指拖一次。
  const page = await browser.newPage({ viewport: { width: 1000, height: 1000 }, hasTouch: true });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => { errors.push(String(e)); log('ERR after', lastCheck, e.stack); });
  // 只截窗口：整页截图（fullPage）以后紧接着点“改完了”，无头 Chromium 里有时点不到（2026-11-30 试出来的）。
  const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png` }); };
  const section = (id) => page.locator(`section[data-item="${id}"]`);
  const editor = (id) => section(id).locator('.tcms-body.editing');
  // 光标放到正文最后：点最后一块，再按 End（无头 Chromium 里 Ctrl+End 不一定挪到最后）。
  const toEnd = async (id) => {
    await editor(id).locator(':scope > :last-child').click();
    await page.keyboard.press('End');
    // 浏览器的选区变化是异步告诉编辑器的，紧接着按回车可能还用的是旧的光标。
    await page.waitForTimeout(100);
  };
  // 等页面顶上出现含 `expect` 的“已保存”“已写进去”（上一次的那句可能还在）。
  const saved = async (expect) => {
    await page.waitForFunction((t) => document.querySelector('.note.ok')?.textContent.includes(t), expect, { timeout: 10000 });
    return true;
  };
  // 点“改这一条”，等连上房间、能打字。
  const open = async (id) => {
    await section(id).getByRole('button', { name: '改这一条' }).click();
    await section(id).locator('.collab-state', { hasText: '改了会自动写进去' }).waitFor();
  };
  // 点“改完了”，等写进去、回到只读。
  const done = async (id, expect) => {
    await section(id).getByRole('button', { name: '改完了' }).click();
    return saved(expect);
  };

  await page.goto(`${base}/review`);
  await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), reviewer);
  await page.goto(`${base}/review#/files/${FILE.split('/').map(encodeURIComponent).join('/')}`);
  await page.waitForSelector('.tcms-body');
  check(await section(RULE).locator('.tcms-body[contenteditable=false]').count() === 1, '打开时只读');

  // 改第一条：在最后加一个小标题和一个待办（用 Markdown 快捷输入打）。
  const commits = Number(git('rev-list', '--count', 'HEAD').trim());
  await open(RULE);
  check(await section(STEPS).getByRole('button', { name: '改这一条' }).isDisabled(), '一次只能改一条');
  check((await section(RULE).locator('.collab-people').textContent()).includes('现在只有你在改'), '刚打开时只有自己');
  await toEnd(RULE);
  // 最后一块是引用：回车两次出到引用外面。
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await page.keyboard.type('### 季调');
  await page.keyboard.press('Enter');
  await page.keyboard.type('用**季调后**的数。');
  await page.keyboard.press('Enter');
  await page.keyboard.type('- [ ] 核对季调口径');
  check(await editor(RULE).locator('h3', { hasText: '季调' }).count() === 1, '打 ### 变成三级标题');
  check(await editor(RULE).locator('strong', { hasText: '季调后' }).count() === 1, '打 **…** 变成粗体');
  check(await editor(RULE).locator('li[data-checked=false]', { hasText: '核对季调口径' }).count() === 1, '打 - [ ] 变成待办');
  await shot('01-editing');
  check(await done(RULE, '已写进去「同比怎么算」：第 2 版'), '改完了写成第 2 版');
  check(Number(git('rev-list', '--count', 'HEAD').trim()) === commits + 1, 'git 里多了一个提交');
  check(git('log', '-1', '--format=%an').trim() === '王审核', '提交者是审核的人');
  const text = fileText();
  check(text.includes('### 季调\n\n用**季调后**的数。\n\n- [ ] 核对季调口径'), '文件里是规范写法的 Markdown');
  check(text.includes('## 周报前要做的'), '同文件的别的条目还在');
  check(await section(RULE).locator('.tcms-body[contenteditable=false]').count() === 1, '写进去以后回到只读');
  check((await section(RULE).locator('.meta').textContent()).includes('第 2 版'), '页面上的版本号跟着变');

  // 再改：点方框勾上待办；撤销一次打字。
  await open(RULE);
  await toEnd(RULE);
  await page.keyboard.type('多打的字');
  await page.keyboard.press('Control+z');
  check(!(await editor(RULE).textContent()).includes('多打的字'), '撤销以后打的字没了');
  const box = await editor(RULE).locator('li[data-checked]').boundingBox();
  await page.mouse.click(box.x - 12, box.y + box.height / 2);
  check(await editor(RULE).locator('li[data-checked=true]').count() === 1, '点方框勾上待办');
  check(await done(RULE, '已写进去「同比怎么算」：第 3 版'), '勾上以后写成第 3 版');
  check(fileText().includes('- [x] 核对季调口径'), '文件里是 - [x]');

  // 没改就点“改完了”：不提交，回到只读。
  const before = git('rev-parse', 'HEAD');
  await open(STEPS);
  await section(STEPS).getByRole('button', { name: '改完了' }).click();
  await section(STEPS).locator('.tcms-body[contenteditable=false]').waitFor();
  check(git('rev-parse', 'HEAD') === before, '没改就改完了，没有提交');

  // 房间外面先改了：打开以后，有人经接口改了同一条，这里改的先不写，列出不同。
  await open(STEPS);
  await toEnd(STEPS);
  await page.keyboard.press('Enter');
  await page.keyboard.type('我加的一段。');
  const other = await fetch(`${base}/api/items/${STEPS}/edit`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${reviewer}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ base_revision: 1, body: '别人改的正文。' }),
  });
  check(other.ok, '另一个人先改了');
  const head = git('rev-parse', 'HEAD');
  await page.waitForFunction((id) => {
    const d = document.querySelector(`section[data-item="${id}"] .outside-diff`);
    return d && d.textContent.includes('别人改的正文') && d.textContent.includes('我加的一段');
  }, STEPS);
  check((await section(STEPS).locator('.note.err').textContent()).includes('房间外面先改了这一条'), '房间外面先改了时停下');
  check(true, '列出现在的和这里改的不同');
  await page.waitForTimeout(3500);
  check(git('rev-parse', 'HEAD') === head, '停着的时候不写，没有覆盖别人的提交');
  await shot('02-stale');
  await section(STEPS).getByRole('button', { name: '丢掉这里改的，从现在的版本开始' }).click();
  await page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"] .tcms-body.editing`)?.textContent.includes('别人改的正文。'), STEPS);
  check(await section(STEPS).locator('.lost-note').count() === 1, '丢掉以后换成现在的版本，之前的正文列出来');
  await section(STEPS).getByRole('button', { name: '改完了' }).click();
  await page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"] .tcms-body[contenteditable=false]`)?.textContent.includes('别人改的正文。'), STEPS);
  check(git('rev-parse', 'HEAD') === head, '丢掉以后没有提交，显示的是现在的版本');

  // 表格（E3）：有表格的那条能改了。点进格子，回车到下一行（最后一行时加一行），Tab 跳格，工具栏让一列靠右。
  const TBL = 'ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG';
  check(await section(TBL).locator('.tcms-body table th', { hasText: '指标' }).count() === 1, '表格显示成表格');
  await open(TBL);
  await editor(TBL).locator('td', { hasText: 'CPI' }).click();
  await page.keyboard.press('End');
  await page.waitForTimeout(100);
  check(await page.locator('.table-menu').isVisible(), '光标在表格里时有表格工具栏');
  await page.keyboard.press('Enter');
  await page.keyboard.type('PPI');
  await page.keyboard.press('Tab');
  await page.keyboard.type('每月 9 日');
  await page.locator('.table-menu').getByRole('button', { name: '这一列靠右' }).click();
  await shot('02b-table');
  check(await done(TBL, '已写进去「常用指标」：第 2 版'), '改表格写成第 2 版');
  check(fileText().includes('| 指标 | 发布日 |\n| --- | ---: |\n| CPI | 每月 9 日 |\n| PPI | 每月 9 日 |'), '文件里表格加了一行、第二列靠右');
  check(await page.locator('.table-menu').isHidden(), '写进去以后工具栏收起来');

  // 粘贴：网页、代码编辑器复制的 Markdown（HTML 只是上了色）、纯文本 Markdown。
  const paste = (id, data) => editor(id).evaluate((el, d) => {
    const dt = new DataTransfer();
    for (const [type, value] of Object.entries(d)) dt.setData(type, value);
    el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  }, data);
  await open(RULE);
  // 最后一块是待办列表：回车两次出到列表外面。
  await toEnd(RULE);
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await paste(RULE, {
    'text/plain': '网页标题 一段粗 网页待办 x = 1 表头 表里的字 表后面的一段',
    'text/html': '<meta charset="utf-8"><h1>网页标题</h1><p>一段<b>粗</b></p><ul class="contains-task-list"><li class="task-list-item"><input type="checkbox" checked disabled> 网页待办</li></ul><pre><code class="language-py">x = 1</code></pre><table><tr><th>表头</th></tr><tr><td>表里的字</td></tr></table><p>表后面的一段</p>',
  });
  check(await editor(RULE).locator('h3', { hasText: '网页标题' }).count() === 1, '粘贴网页：一级标题降成三级');
  check(await editor(RULE).locator('strong', { hasText: '粗' }).count() === 1, '粘贴网页：粗体');
  check(await editor(RULE).locator('li[data-checked=true]', { hasText: '网页待办' }).count() === 1, '粘贴网页：带勾选框的列表项是勾了的待办');
  check(await editor(RULE).locator('pre[data-params=py]').count() === 1, '粘贴网页：代码块带上语言');
  check(await editor(RULE).locator('table td', { hasText: '表里的字' }).count() === 1, '粘贴网页：表格照表格放进来');
  await toEnd(RULE);
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await paste(RULE, {
    'text/plain': '### 从编辑器来\n\n- 甲\n- 乙',
    'text/html': '<meta charset="utf-8"><div style="color: #d4d4d4;"><div><span style="color: #569cd6;">### 从编辑器来</span></div><br><div><span>- 甲</span></div><div><span>- 乙</span></div></div>',
  });
  check(await editor(RULE).locator('h3', { hasText: '从编辑器来' }).count() === 1, '粘贴代码编辑器里的 Markdown：照 Markdown 读');
  check(await editor(RULE).locator('li', { hasText: '乙' }).count() === 1, '粘贴代码编辑器里的 Markdown：列表');
  await toEnd(RULE);
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await paste(RULE, { 'text/plain': '只有纯文本的**粗体**' });
  check(await editor(RULE).locator('strong', { hasText: '粗体' }).count() === 1, '粘贴纯文本：当 Markdown 读');
  // 复制出来是 Markdown。
  await editor(RULE).click();
  await page.keyboard.press('Control+a');
  const copied = await editor(RULE).evaluate((el) => {
    const dt = new DataTransfer();
    el.dispatchEvent(new ClipboardEvent('copy', { clipboardData: dt, bubbles: true, cancelable: true }));
    return dt.getData('text/plain');
  });
  check(copied.includes('### 网页标题') && copied.includes('- [x] 网页待办') && copied.includes('```py\nx = 1\n```'), '复制出来是规范写法的 Markdown');
  check(await done(RULE, '已写进去「同比怎么算」：第 4 版'), '粘贴以后写成第 4 版');
  const pasted = fileText();
  check(pasted.includes('### 网页标题\n\n一段**粗**\n\n- [x] 网页待办\n\n```py\nx = 1\n```\n\n| 表头 |\n| --- |\n| 表里的字 |\n\n表后面的一段'), '文件里是粘进来的块，表格是 Markdown 表格');
  check(pasted.includes('### 从编辑器来\n\n- 甲\n- 乙') && pasted.includes('只有纯文本的**粗体**'), '文件里有粘进来的 Markdown');
  await shot('03-pasted');

  // 斜杠菜单：行首打 /db 回车变成待办；顺手改标题和标签。
  await open(RULE);
  await toEnd(RULE);
  await page.keyboard.press('Enter');
  await page.keyboard.type('/');
  await page.waitForSelector('.slash-menu:not([hidden]) .slash-item');
  check(await page.locator('.slash-menu .slash-item').count() === 14, '行首打 / 弹出斜杠菜单（编辑时有图片、附件，共 14 种）');
  await page.keyboard.type('db');
  check(await page.locator('.slash-menu .slash-item').count() === 1, '接着打字筛选');
  await shot('04-slash');
  await page.keyboard.press('Enter');
  check(await page.locator('.slash-menu').isHidden(), '选了以后菜单关掉');
  await page.keyboard.type('斜杠菜单加的待办');
  check(await editor(RULE).locator('li[data-checked=false]', { hasText: '斜杠菜单加的待办' }).count() === 1, '斜杠菜单把段落变成待办');
  await section(RULE).locator('.prop-title').fill('同比和环比怎么算');
  await section(RULE).locator('.prop-tags').fill('口径、同比');
  check(await section(RULE).locator('.prop-kind').inputValue() === 'rule', '边栏里是现在的类型');
  await section(RULE).locator('.prop-kind').selectOption('decision');
  await section(RULE).locator('.prop-owner').fill('研究部 张三');
  check(await done(RULE, '已写进去「同比和环比怎么算」：第 5 版'), '标题、标签和正文一起写成第 5 版');
  const props = fileText();
  check(props.includes('## 同比和环比怎么算') && props.includes('- [ ] 斜杠菜单加的待办'), '文件里标题改了、待办在');
  check(/<!-- ctx id=ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE kind=decision tags="口径, 同比" owner="研究部 张三"/.test(props), '文件里标签、类型、负责人改了');
  check((await section(RULE).locator('.meta').textContent()).includes('负责人 研究部 张三'), '页面上显示负责人');

  // 正文里挪块：鼠标停在一块上，左边出现把手，拖到别的块的上半截；Alt+Shift+↑ 把光标所在的块往上挪。
  await open(RULE);
  const first = editor(RULE).locator(':scope > p').first();
  check((await first.textContent()).startsWith('同比按'), '第一块是“同比按…”那段');
  await first.hover();
  const handle = section(RULE).locator('.block-handle:not(.item-handle)');
  const itemHandle = section(RULE).locator('.item-handle');
  await handle.waitFor();
  check(await editor(RULE).locator('.block-handle').count() === 0, '把手不在可编辑的区域里');
  // 用鼠标一步步拖（Playwright 的 dragTo 在这里起不了浏览器的拖动）：按下、挪几步、到引用的上沿松开。
  const hb = await handle.boundingBox();
  const bq = await editor(RULE).locator(':scope > blockquote').first().boundingBox();
  await page.mouse.move(hb.x + hb.width / 2, hb.y + hb.height / 2);
  await page.mouse.down();
  await page.mouse.move(hb.x + hb.width / 2, hb.y + hb.height / 2 + 10, { steps: 5 });
  await page.mouse.move(bq.x + 40, bq.y + 2, { steps: 10 });
  check(await section(RULE).locator('.block-drop-line:not([hidden])').count() === 1, '拖的时候有一条线标出放在哪');
  await page.mouse.up();
  const tops = () => editor(RULE).evaluate((el) => [...el.children].slice(0, 4).map((c) => c.tagName + ':' + c.textContent.slice(0, 3)));
  check(JSON.stringify(await tops()) === JSON.stringify(['H3:例外', 'UL:春节月', 'P:同比按', 'BLOCKQUOTE:来源：']), `拖到引用前面：${await tops()}`);
  await page.keyboard.press('Alt+Shift+ArrowUp');
  check(JSON.stringify(await tops()) === JSON.stringify(['H3:例外', 'P:同比按', 'UL:春节月', 'BLOCKQUOTE:来源：']), `Alt+Shift+↑ 往上挪一块：${await tops()}`);
  // 触屏：点一下列表第一项，把手出在列表左边；手指按住把手拖到“同比按…”那段的上半截（CDP 发触摸，浏览器里是 pointerType=touch）。
  const ul = editor(RULE).locator(':scope > ul').first();
  const ub = await ul.boundingBox();
  await page.touchscreen.tap(ub.x + 60, ub.y + 8);
  await page.waitForTimeout(100);
  const tb = await handle.boundingBox();
  check(tb && Math.abs(tb.y - ub.y) < 12, '点一下列表，把手出在列表左边');
  const pb = await editor(RULE).locator(':scope > p').first().boundingBox();
  const cdp = await page.context().newCDPSession(page);
  const touchAt = (type, x, y) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x, y }] });
  // 手指按住 box 的中间，一步步拖到纵坐标 y。
  const touchDrag = async (box, y) => {
    const hx = box.x + box.width / 2;
    const hy = box.y + box.height / 2;
    await touchAt('touchStart', hx, hy);
    for (let i = 1; i <= 8; i++) await touchAt('touchMove', hx, hy + (y - hy) * i / 8);
    // 浏览器把触摸攒到下一帧才发 pointermove：等一下再看那条线。
    await page.waitForTimeout(100);
    const shown = await section(RULE).locator('.block-drop-line:not([hidden])').count() === 1;
    await touchAt('touchEnd');
    return shown;
  };
  check(await touchDrag(tb, pb.y + 2), '手指拖的时候也有那条线');
  check(JSON.stringify(await tops()) === JSON.stringify(['H3:例外', 'UL:春节月', 'P:同比按', 'BLOCKQUOTE:来源：']), `手指拖到那段前面：${await tops()}`);
  await editor(RULE).locator(':scope > p').first().click();
  await page.waitForTimeout(100);
  await page.keyboard.press('Alt+Shift+ArrowUp');
  check(JSON.stringify(await tops()) === JSON.stringify(['H3:例外', 'P:同比按', 'UL:春节月', 'BLOCKQUOTE:来源：']), `Alt+Shift+↑ 把那段挪回去：${await tops()}`);

  // 列表里的一项：鼠标停在第二项上，这一项左边出现小把手，拖到第一项的上沿；手指再拖回第一项（春节）下半截。
  const lis = () => ul.evaluate((el) => [...el.querySelectorAll(':scope > li')].map((li) => li.firstElementChild.textContent.slice(0, 3)));
  const li = (i) => ul.locator(':scope > li').nth(i);
  await li(1).locator(':scope > p').hover();
  await itemHandle.waitFor();
  const ib = await itemHandle.boundingBox();
  const l2 = await li(1).boundingBox();
  check(Math.abs(ib.y - l2.y) < 12 && ib.x < l2.x, '停在第二项上，小把手出在这一项左边');
  await shot('04c-item-handle');
  const l1 = await li(0).boundingBox();
  await page.mouse.move(ib.x + ib.width / 2, ib.y + ib.height / 2);
  await page.mouse.down();
  await page.mouse.move(ib.x + ib.width / 2, ib.y + ib.height / 2 - 5, { steps: 5 });
  await page.mouse.move(l1.x + 40, l1.y + 2, { steps: 10 });
  check(await section(RULE).locator('.block-drop-line:not([hidden])').count() === 1, '拖一项的时候也有那条线');
  await page.mouse.up();
  check(JSON.stringify(await lis()) === JSON.stringify(['有调整', '春节月']), `拖到第一项前面（带着子列表）：${await lis()}`);
  check(JSON.stringify(await tops()) === JSON.stringify(['H3:例外', 'P:同比按', 'UL:有调整', 'BLOCKQUOTE:来源：']), '别的块没动');
  await page.touchscreen.tap(l1.x + 60, (await li(0).boundingBox()).y + 8);
  await page.waitForTimeout(100);
  const ib2 = await itemHandle.boundingBox();
  const l2b = await li(1).boundingBox();
  check(await touchDrag(ib2, l2b.y + l2b.height * 0.75), '手指拖一项也有那条线');
  check(JSON.stringify(await lis()) === JSON.stringify(['春节月', '有调整']), `手指拖回第二项：${await lis()}`);

  // 拖进别的列表、拖出列表：手指把子列表里的“写明是哪一版”拖到外面那层（春节那项的下半截）；鼠标再把它拖到引用的上沿，变回段落。
  const nested = li(1).locator(':scope > ul > li > p');
  const nb = await nested.boundingBox();
  await page.touchscreen.tap(nb.x + 30, nb.y + nb.height / 2);
  await page.waitForTimeout(100);
  const ib3 = await itemHandle.boundingBox();
  check(Math.abs(ib3.y - nb.y) < 12, '点一下子列表里那一项，小把手出在它左边');
  const l0 = await li(0).boundingBox();
  check(await touchDrag(ib3, l0.y + l0.height * 0.75), '手指拖进外面那层列表时有那条线');
  check(JSON.stringify(await lis()) === JSON.stringify(['春节月', '写明是', '有调整']), `拖进外面那层列表：${await lis()}`);
  check(await li(2).locator('ul').count() === 0, '子列表空了就去掉');
  await li(1).locator(':scope > p').click();
  await li(1).locator(':scope > p').hover();
  await itemHandle.waitFor();
  const ib4 = await itemHandle.boundingBox();
  const bq2 = await editor(RULE).locator(':scope > blockquote').first().boundingBox();
  await page.mouse.move(ib4.x + ib4.width / 2, ib4.y + ib4.height / 2);
  await page.mouse.down();
  await page.mouse.move(ib4.x + ib4.width / 2, ib4.y + ib4.height / 2 + 5, { steps: 5 });
  await page.mouse.move(bq2.x + 40, bq2.y + 2, { steps: 10 });
  check(await section(RULE).locator('.block-drop-line:not([hidden])').count() === 1, '拖出列表时有那条线');
  await page.mouse.up();
  check(JSON.stringify(await lis()) === JSON.stringify(['春节月', '有调整']), `拖出列表后列表里剩两项：${await lis()}`);
  const tops5 = await editor(RULE).evaluate((el) => [...el.children].slice(0, 5).map((c) => c.tagName + ':' + c.textContent.slice(0, 3)));
  check(JSON.stringify(tops5) === JSON.stringify(['H3:例外', 'P:同比按', 'UL:春节月', 'P:写明是', 'BLOCKQUOTE:来源：']), `拖出列表变回段落：${tops5}`);
  await shot('04b-move-block');
  check(await done(RULE, '已写进去「同比和环比怎么算」：第 6 版'), '挪完写成第 6 版');
  check(fileText().includes('### 例外\n\n同比按**上年同月**算，*不用*环比折算。\n\n- 春节月份看 1、2 月合计'), '文件里块的先后跟着变了');
  check(/- 有调整的序列用调整后的\n\n写明是哪一版\n\n> 来源/.test(fileText()), `文件里拖出列表的那一项是段落：${fileText().slice(fileText().indexOf('- 有调整'), fileText().indexOf('> 来源'))}`);
  check(await section(RULE).locator('.block-handle').count() === 0, '只读时没有把手');

  // 改到一半点到别处：改的留在服务端的房间里，页面上写明；回来再点“改这一条”接着改。
  await open(STEPS);
  await toEnd(STEPS);
  await page.keyboard.type('写到一半');
  await page.waitForTimeout(300);
  await page.click('nav a[data-tab=items]');
  await page.waitForSelector('#scope');
  await page.goBack();
  await page.waitForSelector(`section[data-item="${STEPS}"] .collab-badge`);
  check((await section(STEPS).locator('.collab-badge').textContent()).includes('一起改的还没写进去'), '回来看到还没写进去');
  check(!(await section(STEPS).locator('.tcms-body').textContent()).includes('写到一半'), '没写进去前页面上还是原来的');
  await open(STEPS);
  check((await editor(STEPS).textContent()).includes('写到一半'), '接着改：之前打的字还在');
  check(await done(STEPS, '已写进去「周报前要做的」：第 3 版'), '接着改写成第 3 版');
  check(fileText().includes('写到一半'), '文件里有之前打的字');

  // 整页：上移下移、加一条、归档，每次一个提交（POST /api/files）。
  const TABLE = 'ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG';
  const order = () => page.$$eval('section[data-item]', (els) => els.map((e) => e.dataset.item));
  const fileOrder = () => [...fileText().matchAll(/<!-- ctx id=(ctx_[0-9A-Z]+)/g)].map((m) => m[1]);
  check(JSON.stringify(await order()) === JSON.stringify([RULE, STEPS, TABLE]), '开始时的顺序');
  check(await section(RULE).getByRole('button', { name: '上移' }).isDisabled(), '第一条不能上移');
  let n = Number(git('rev-list', '--count', 'HEAD').trim());
  await section(RULE).getByRole('button', { name: '下移' }).click();
  check(await saved('已把「同比和环比怎么算」下移'), '下移保存了');
  check(JSON.stringify(await order()) === JSON.stringify([STEPS, RULE, TABLE]), '页面上换了顺序');
  check(JSON.stringify(fileOrder()) === JSON.stringify([STEPS, RULE, TABLE]), '文件里换了顺序');
  check(Number(git('rev-list', '--count', 'HEAD').trim()) === n + 1, '一次一个提交');
  check((await section(RULE).locator('.meta').textContent()).includes('第 6 版'), '只挪位置，版本号不变');
  check(await section(TABLE).getByRole('button', { name: '下移' }).isDisabled(), '最后一条不能下移');
  await section(TABLE).getByRole('button', { name: '上移' }).click();
  check(await saved('已把「常用指标」上移'), '有表格的那条也能挪');
  check(JSON.stringify(fileOrder()) === JSON.stringify([STEPS, TABLE, RULE]), '文件里又换了顺序');

  await section(STEPS).getByRole('button', { name: '在下面加一条' }).click();
  await page.waitForSelector('.new-item .tcms-body.editing');
  check(await section(RULE).getByRole('button', { name: '改这一条' }).isDisabled(), '加着一条时别的不能改');
  await page.locator('.new-item .prop-title').fill('整页加的一条');
  await page.locator('.new-item .prop-tags').fill('新加');
  await page.locator('.new-item .tcms-body.editing').click();
  await page.keyboard.type('新加的正文，');
  await page.keyboard.type('**粗体**');
  await page.keyboard.press('Enter');
  await page.keyboard.type('- [ ] 新加的待办');
  await shot('05-new-item');
  await page.locator('.new-item').getByRole('button', { name: '保存' }).click();
  check(await saved('已加上「整页加的一条」'), '加一条保存了');
  const added = (await order())[1];
  check(added.startsWith('ctx_') && ![RULE, STEPS, TABLE].includes(added), '新的一条拿到了 id，排在第二');
  check(JSON.stringify(fileOrder()) === JSON.stringify([STEPS, added, TABLE, RULE]), '文件里加在 STEPS 后面');
  const addedText = fileText();
  check(addedText.includes(`## 整页加的一条\n<!-- ctx id=${added} kind=fact tags=新加 -->\n\n新加的正文，**粗体**\n\n- [ ] 新加的待办\n`), '文件里新的一条是规范写法');

  await section(added).getByRole('button', { name: '归档' }).click();
  check((await section(added).getByRole('button', { name: '再点一次确认归档' }).count()) === 1, '归档要点两次');
  n = Number(git('rev-list', '--count', 'HEAD').trim());
  await section(added).getByRole('button', { name: '再点一次确认归档' }).click();
  check(await saved('已归档「整页加的一条」'), '归档保存了');
  check(!fileText().includes('整页加的一条') && (await order()).length === 3, '文件里和页面上都没有了');
  check(Number(git('rev-list', '--count', 'HEAD').trim()) === n + 1, '归档也是一个提交');

  // 别人先改了：整页停下，一个字都不改。
  const other2 = await fetch(`${base}/api/items/${RULE}/edit`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${reviewer}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ base_revision: 6, body: '别人又改了一次。' }),
  });
  check(other2.ok, '另一个人改了最后一条');
  const head2 = git('rev-parse', 'HEAD');
  await section(RULE).getByRole('button', { name: '上移' }).click();
  await page.waitForSelector(`section[data-item="${RULE}"] .note.err`);
  check((await section(RULE).locator('.note.err').textContent()).includes('别人先改了「同比和环比怎么算」'), '整页停下，说是哪一条');
  check(git('rev-parse', 'HEAD') === head2, '没有提交');
  for (let i = errors.length - 1; i >= 0; i--) if (errors[i].includes('409')) errors.splice(i, 1);
  await shot('06-page-stale');
  await section(RULE).getByRole('button', { name: '重新打开' }).click();
  await page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"]`)?.textContent.includes('第 7 版'), RULE);
  check(true, '重新打开是现在的版本');

  check(errors.length === 0, `控制台没有报错${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
