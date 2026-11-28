// 在浏览器里把编辑器点一遍（docs/editor.md E1 的验收）：打开整个文件、改一条、用 Markdown 快捷输入加块、
// 勾待办、撤销、保存成提交；别人先改了时停下、两边都列出来；粘贴网页、代码编辑器里的 Markdown、纯文本，复制出来是 Markdown；
// 斜杠菜单、编辑时改标题和标签、草稿（点到别处再回来接着改）。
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
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, ...args], { encoding: 'utf8' });
const fileText = () => fs.readFileSync(path.join(repo, FILE), 'utf8');

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1000, height: 1000 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true }); };
  const section = (id) => page.locator(`section[data-item="${id}"]`);
  const editor = (id) => section(id).locator('.tcms-body.editing');
  // 光标放到正文最后：点最后一块，再按 End（无头 Chromium 里 Ctrl+End 不一定挪到最后）。
  const toEnd = async (id) => {
    await editor(id).locator(':scope > :last-child').click();
    await page.keyboard.press('End');
    // 浏览器的选区变化是异步告诉编辑器的，紧接着按回车可能还用的是旧的光标。
    await page.waitForTimeout(100);
  };
  // 等页面顶上出现含 `expect` 的“已保存”（上一次保存的那句可能还在）。
  const saved = async (expect) => {
    await page.waitForFunction((t) => document.querySelector('.note.ok')?.textContent.includes(t), expect, { timeout: 10000 });
    return true;
  };

  await page.goto(`${base}/review`);
  await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), reviewer);
  await page.goto(`${base}/review#/files/${FILE.split('/').map(encodeURIComponent).join('/')}`);
  await page.waitForSelector('.tcms-body');
  check(await section(RULE).locator('.tcms-body[contenteditable=false]').count() === 1, '打开时只读');

  // 改第一条：在最后加一个小标题和一个待办（用 Markdown 快捷输入打）。
  const commits = Number(git('rev-list', '--count', 'HEAD').trim());
  await section(RULE).getByRole('button', { name: '改这一条' }).click();
  await page.waitForSelector('.tcms-body.editing');
  check(await section(STEPS).getByRole('button', { name: '改这一条' }).isDisabled(), '一次只能改一条');
  check((await section(RULE).locator('.actions').textContent()).includes('没有改动'), '刚打开时没有改动');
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
  check((await section(RULE).locator('.actions').textContent()).includes('改了，还没保存'), '显示改了还没保存');
  await shot('01-editing');
  await section(RULE).getByRole('button', { name: '保存' }).click();
  check(await saved('已保存「同比怎么算」：第 2 版'), '保存成第 2 版');
  check(Number(git('rev-list', '--count', 'HEAD').trim()) === commits + 1, 'git 里多了一个提交');
  check(git('log', '-1', '--format=%an').trim() === '王审核', '提交者是审核的人');
  const text = fileText();
  check(text.includes('### 季调\n\n用**季调后**的数。\n\n- [ ] 核对季调口径'), '文件里是规范写法的 Markdown');
  check(text.includes('## 周报前要做的'), '同文件的别的条目还在');
  check(await section(RULE).locator('.tcms-body[contenteditable=false]').count() === 1, '保存后回到只读');
  check((await section(RULE).locator('.meta').textContent()).includes('第 2 版'), '页面上的版本号跟着变');

  // 再改：点方框勾上待办；撤销一次打字。
  await section(RULE).getByRole('button', { name: '改这一条' }).click();
  await toEnd(RULE);
  await page.keyboard.type('多打的字');
  await page.keyboard.press('Control+z');
  check((await section(RULE).locator('.actions').textContent()).includes('没有改动'), '撤销以后又是没有改动');
  const box = await editor(RULE).locator('li[data-checked]').boundingBox();
  await page.mouse.click(box.x - 12, box.y + box.height / 2);
  check(await editor(RULE).locator('li[data-checked=true]').count() === 1, '点方框勾上待办');
  await section(RULE).getByRole('button', { name: '保存' }).click();
  check(await saved('已保存「同比怎么算」：第 3 版'), '勾上以后保存成第 3 版');
  check(fileText().includes('- [x] 核对季调口径'), '文件里是 - [x]');

  // 放弃：改了不保存，不提交。
  const before = git('rev-parse', 'HEAD');
  await section(STEPS).getByRole('button', { name: '改这一条' }).click();
  await editor(STEPS).click();
  await page.keyboard.type('不要的字');
  await section(STEPS).getByRole('button', { name: '放弃' }).click();
  check(git('rev-parse', 'HEAD') === before, '放弃以后没有提交');
  check(!(await section(STEPS).textContent()).includes('不要的字'), '放弃以后显示原来的');

  // 别人先改了：打开以后，有人经接口改了同一条，再保存要停下。
  await section(STEPS).getByRole('button', { name: '改这一条' }).click();
  await toEnd(STEPS);
  await page.keyboard.press('Enter');
  await page.keyboard.type('我加的一段。');
  const other = await fetch(`${base}/api/items/${STEPS}/edit`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${reviewer}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ base_revision: 1, body: '别人改的正文。' }),
  });
  check(other.ok, '另一个人先保存了');
  const head = git('rev-parse', 'HEAD');
  await section(STEPS).getByRole('button', { name: '保存' }).click();
  await page.waitForSelector('.compare');
  check((await section(STEPS).locator('.note.err').textContent()).includes('别人先改了这一条'), '别人先改了时停下');
  check((await section(STEPS).locator('.compare').textContent()).includes('别人改的正文。'), '列出现在的');
  check((await section(STEPS).locator('.compare').textContent()).includes('我加的一段。'), '列出你改的');
  check(git('rev-parse', 'HEAD') === head, '没有覆盖别人的提交');
  // 那次 409 浏览器会记一条“加载资源失败”，是预期的。
  for (let i = errors.length - 1; i >= 0; i--) if (errors[i].includes('409')) errors.splice(i, 1);
  await shot('02-stale');
  await section(STEPS).getByRole('button', { name: '重新打开' }).click();
  await page.waitForFunction(() => document.querySelector('section[data-item="ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF"]')?.textContent.includes('别人改的正文。'));
  check(true, '重新打开是现在的版本');

  // 有表格的那条不给改。
  check(await section('ctx_01JDX4M6Q8GGGGGGGGGGGGGGGG').getByRole('button', { name: '改这一条' }).count() === 0, '有表格的那条不给改');

  // 粘贴：网页、代码编辑器复制的 Markdown（HTML 只是上了色）、纯文本 Markdown。
  const paste = (id, data) => editor(id).evaluate((el, d) => {
    const dt = new DataTransfer();
    for (const [type, value] of Object.entries(d)) dt.setData(type, value);
    el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  }, data);
  await section(RULE).getByRole('button', { name: '改这一条' }).click();
  // 最后一块是待办列表：回车两次出到列表外面。
  await toEnd(RULE);
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await paste(RULE, {
    'text/plain': '网页标题 一段粗 网页待办 x = 1 表里的字',
    'text/html': '<meta charset="utf-8"><h1>网页标题</h1><p>一段<b>粗</b></p><ul class="contains-task-list"><li class="task-list-item"><input type="checkbox" checked disabled> 网页待办</li></ul><pre><code class="language-py">x = 1</code></pre><table><tr><td>表里的字</td></tr></table>',
  });
  check(await editor(RULE).locator('h3', { hasText: '网页标题' }).count() === 1, '粘贴网页：一级标题降成三级');
  check(await editor(RULE).locator('strong', { hasText: '粗' }).count() === 1, '粘贴网页：粗体');
  check(await editor(RULE).locator('li[data-checked=true]', { hasText: '网页待办' }).count() === 1, '粘贴网页：带勾选框的列表项是勾了的待办');
  check(await editor(RULE).locator('pre[data-params=py]').count() === 1, '粘贴网页：代码块带上语言');
  check((await editor(RULE).textContent()).includes('表里的字'), '粘贴网页：表格放不进来，里面的字留下');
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
  await section(RULE).getByRole('button', { name: '保存' }).click();
  check(await saved('已保存「同比怎么算」：第 4 版'), '粘贴以后保存成第 4 版');
  const pasted = fileText();
  check(pasted.includes('### 网页标题\n\n一段**粗**\n\n- [x] 网页待办\n\n```py\nx = 1\n```'), '文件里是粘进来的块');
  check(pasted.includes('### 从编辑器来\n\n- 甲\n- 乙') && pasted.includes('只有纯文本的**粗体**'), '文件里有粘进来的 Markdown');
  await shot('03-pasted');

  // 斜杠菜单：行首打 /db 回车变成待办；顺手改标题和标签。
  await section(RULE).getByRole('button', { name: '改这一条' }).click();
  await toEnd(RULE);
  await page.keyboard.press('Enter');
  await page.keyboard.type('/');
  await page.waitForSelector('.slash-menu:not([hidden]) .slash-item');
  check(await page.locator('.slash-menu .slash-item').count() === 11, '行首打 / 弹出斜杠菜单');
  await page.keyboard.type('db');
  check(await page.locator('.slash-menu .slash-item').count() === 1, '接着打字筛选');
  await shot('04-slash');
  await page.keyboard.press('Enter');
  check(await page.locator('.slash-menu').isHidden(), '选了以后菜单关掉');
  await page.keyboard.type('斜杠菜单加的待办');
  check(await editor(RULE).locator('li[data-checked=false]', { hasText: '斜杠菜单加的待办' }).count() === 1, '斜杠菜单把段落变成待办');
  await section(RULE).locator('.prop-title').fill('同比和环比怎么算');
  await section(RULE).locator('.prop-tags').fill('口径、同比');
  await section(RULE).getByRole('button', { name: '保存' }).click();
  check(await saved('已保存「同比和环比怎么算」：第 5 版'), '标题、标签和正文一起保存成第 5 版');
  const props = fileText();
  check(props.includes('## 同比和环比怎么算') && props.includes('- [ ] 斜杠菜单加的待办'), '文件里标题改了、待办在');
  check(/<!-- ctx id=ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE[^>]*tags="口径, 同比"/.test(props), '文件里标签改了');

  // 草稿：改到一半点到别处，回来接着改，保存。
  await section(STEPS).getByRole('button', { name: '改这一条' }).click();
  await toEnd(STEPS);
  await page.keyboard.type('写到一半');
  await page.waitForTimeout(500);
  await page.click('nav a[data-tab=items]');
  await page.waitForSelector('#scope');
  await page.goBack();
  await page.waitForSelector(`section[data-item="${STEPS}"] .draft-note`);
  check((await section(STEPS).locator('.draft-note').textContent()).includes('有没保存的草稿'), '回来看到草稿');
  check(!(await section(STEPS).locator('.tcms-body').textContent()).includes('写到一半'), '没保存前页面上还是原来的');
  await section(STEPS).getByRole('button', { name: '接着改' }).click();
  check((await editor(STEPS).textContent()).includes('写到一半'), '接着改：草稿里的字还在');
  check((await section(STEPS).locator('.actions').first().textContent()).includes('改了，还没保存'), '接着改：显示改了还没保存');
  await section(STEPS).getByRole('button', { name: '保存' }).click();
  check(await saved('已保存「周报前要做的」：第 3 版'), '草稿保存成第 3 版');
  check(fileText().includes('写到一半'), '文件里有草稿里的字');
  check(await page.evaluate(() => Object.keys(localStorage).filter((k) => k.startsWith('tcms-draft:')).length) === 0, '保存以后草稿删掉了');

  check(errors.length === 0, `控制台没有报错${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
