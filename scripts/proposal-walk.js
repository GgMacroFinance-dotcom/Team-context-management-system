// 提议显示在编辑器里（docs/editor.md E4 的验收：和审核页处理结果一样，审计一样）：在浏览器里打开要改的那一页，
// 那一条下面标出提议的差异；就地接受、拒绝、改了再接受；条目被人改过以后要勾上“看过”才接受；
// 新建的提议显示在默认写进的那一页上。每一步查 git 里的提交和文件、提议的状态（和审核页接受、拒绝的是同一个接口，审计也是同一份）。
// 对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。要装 Playwright 和 Chromium：
//
//   node scripts/proposal-walk.js http://127.0.0.1:7351 tcms-demo [截图目录]
//
// 第二个参数是 review-demo.sh 的目录（读 reviewer.txt、agent.txt，查 repo/ 里的提交）。
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const [base, demo, shots] = process.argv.slice(2);
const reviewer = fs.readFileSync(path.join(demo, 'reviewer.txt'), 'utf8').trim();
const agent = fs.readFileSync(path.join(demo, 'agent.txt'), 'utf8').trim();
const repo = path.join(demo, 'repo');
const MACRO = 'ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC'; // 宏观数据从哪里取
const PMI = 'ctx_01JDX4M6Q8BBBBBBBBBBBBBBBB'; // PMI 的口径
const WEEKLY = 'ctx_01JDX4M6Q8DDDDDDDDDDDDDDDD'; // 周报用表格
const log = (...a) => console.log(...a);
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, '-c', 'core.quotePath=false', ...args], { encoding: 'utf8' });
const commits = () => Number(git('rev-list', '--count', 'HEAD').trim());
const fileText = (f) => fs.readFileSync(path.join(repo, f), 'utf8');
const hashOf = (f) => `#/files/${f.split('/').map(encodeURIComponent).join('/')}`;

async function api(method, p, body, tok = reviewer) {
  const r = await fetch(base + p, {
    method,
    headers: { Authorization: `Bearer ${tok}`, 'Content-Type': 'application/json', Accept: 'application/json, text/event-stream' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`${method} ${p}：${r.status} ${await r.text()}`);
  return r.json();
}
// agent 经 MCP 提一条。
async function propose(args) {
  const r = await api('POST', '/mcp', { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'context_propose', arguments: args } }, agent);
  return r.result.structuredContent.proposal_id;
}

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1100, height: 1000 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  const shot = async (name) => {
    const text = await page.evaluate(() => document.body.innerText);
    if (/\bnull\b|\bundefined\b|NaN/.test(text)) errors.push(`${name} 页面上出现了 null/undefined/NaN`);
    if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true });
  };
  const section = (id) => page.locator(`section[data-item="${id}"]`);
  const box = (id) => page.locator(`[data-proposal="${id}"]`);
  const flash = async (t) => {
    await page.waitForFunction((x) => document.querySelector('.note.ok')?.textContent.includes(x), t, { timeout: 10000 });
    return (await page.textContent('.note.ok'));
  };
  // 每次都重新载入（只改 hash 时同一页不会重新取）。
  const open = async (f) => {
    await page.goto(`${base}/review${hashOf(f)}`);
    await page.reload();
    await page.waitForFunction((t) => document.querySelector('main h1')?.textContent === t, f, { timeout: 10000 });
    await page.waitForSelector('.blocks');
  };
  const status = async (id) => (await api('GET', `/api/proposals/${id}`)).proposal;

  await page.goto(`${base}/review`);
  await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), reviewer);
  const open0 = (await api('GET', '/api/proposals')).proposals;
  const UPDATE = open0.find((p) => p.action === 'update' && p.item_id === MACRO).id;
  const ARCHIVE = open0.find((p) => p.action === 'archive' && p.item_id === WEEKLY).id;
  const CREATE = open0.find((p) => p.action === 'create' && p.title === '宏观数据该从哪里取').id;

  // 1. 改“宏观数据从哪里取”的提议：那一条下面标出差异，加的字是 <ins>。
  await open('role-macro/数据源.md');
  check((await section(MACRO).locator('.badge', { hasText: '1 条提议待审核' }).count()) === 1, '要改的那一条上写着有提议待审核');
  check((await section(PMI).locator('.proposal').count()) === 0, '没有提议的那一条下面没有');
  const ins = await box(UPDATE).locator('.tcms-diff ins').allTextContents();
  check(ins.join('|').includes('PPI') && ins.join('|').includes('周报里注明'), `加上的字标出来了：${ins.join('|')}`);
  check((await box(UPDATE).textContent()).includes('PPI 也是统计局的'), '写着理由');
  await shot('e4-proposal-update');
  let n = commits();
  await box(UPDATE).getByRole('button', { name: '接受', exact: true }).click();
  check((await flash('已接受「宏观数据从哪里取」')).includes('提交'), '就地接受');
  check(commits() === n + 1, '接受是一个提交');
  check(fileText('role-macro/数据源.md').includes('CPI、PPI 都用国家统计局的数，周报里注明。'), '文件里是提议的正文');
  let p = await status(UPDATE);
  check(p.status === 'accepted' && p.decided_by, `提议已接受，记下了谁接受的（${p.decided_by}）`);
  check((await page.locator(`[data-proposal="${UPDATE}"]`).count()) === 0, '处理完的提议不在页上了');

  // 2. 条目在提议之后被人改过：agent 按第 1 版提了一条，人又改了这一条。
  const STALE = await propose({ action: 'update', item_id: PMI, draft: { body: 'PMI 指官方制造业 PMI，不是财新。' }, reason: '有人用错了' });
  await api('POST', `/api/items/${PMI}/edit`, { base_revision: 1, body: 'PMI 指官方制造业 PMI（统计局）。' });
  await open('role-macro/数据源.md');
  await box(STALE).waitFor();
  check((await box(STALE).textContent()).includes('提议时是第 1 版，现在是第 2 版'), '写明条目在提议之后被改过');
  await box(STALE).getByRole('button', { name: '接受', exact: true }).click();
  await box(STALE).locator('.note.err').waitFor();
  check((await box(STALE).locator('.note.err').textContent()).includes('先勾上'), '没勾“看过”时不接受');
  n = commits();
  // 改了再接受：在编辑器里把两边合起来。
  await box(STALE).getByRole('button', { name: '改了再接受' }).click();
  await box(STALE).locator('.tcms-body.editing').waitFor();
  check((await section(MACRO).locator('button:not([disabled])', { hasText: '改这一条' }).count()) === 0, '改着提议时别的条目先不能改');
  await box(STALE).locator('.tcms-body.editing p').last().click();
  await page.keyboard.press('End');
  await page.keyboard.type('统计局发布。');
  await box(STALE).locator('.proposal-over').check();
  await box(STALE).locator('.accept-note').fill('合上了统计局的说法');
  await box(STALE).getByRole('button', { name: '保存并接受' }).click();
  await flash('已改好并接受');
  check(commits() === n + 1, '改了再接受也是一个提交');
  check(fileText('role-macro/数据源.md').includes('PMI 指官方制造业 PMI，不是财新。统计局发布。'), '文件里是改过的正文');
  p = await status(STALE);
  check(p.status === 'accepted' && p.decision_note === '合上了统计局的说法', '提议已接受，备注记下了');

  // 3. 归档的提议：拒绝，写理由。拒绝不提交。
  await open('team-research/周报.md');
  check((await box(ARCHIVE).textContent()).includes('提议归档这一条'), '归档的提议写明是归档');
  check((await box(ARCHIVE).locator('[data-diff="removed"]').count()) >= 1, '归档：正文整块标成删掉的');
  n = commits();
  await box(ARCHIVE).getByRole('button', { name: '拒绝' }).click();
  await box(ARCHIVE).locator('.reject-note').fill('周报还在用表格');
  await box(ARCHIVE).getByRole('button', { name: '拒绝这条提议' }).click();
  await flash('已拒绝「周报用表格」');
  check(commits() === n, '拒绝不提交');
  p = await status(ARCHIVE);
  check(p.status === 'rejected' && p.decision_note === '周报还在用表格', '提议已拒绝，理由记下了');

  // 4. 新建的提议：显示在默认写进的那一页（role-macro/事实.md）。先建出这一页。
  await page.goto(`${base}/review${hashOf('role-macro/事实.md')}`);
  await page.getByRole('button', { name: '加一条' }).waitFor();
  await page.getByRole('button', { name: '加一条' }).click();
  await page.fill('.new-item .prop-title', '已有的事实');
  await page.locator('.new-item .tcms-body').click();
  await page.keyboard.type('先有一条。');
  await page.locator('.new-item').getByRole('button', { name: '保存' }).click();
  await flash('已加上「已有的事实」');
  // 还没有的文件取的时候是 404（打开时、刚保存索引还没跟上时），浏览器会记“加载资源失败”，是预期的。
  for (let i = errors.length - 1; i >= 0; i--) if (errors[i].includes('status of 404')) errors.splice(i, 1);
  await box(CREATE).waitFor();
  check((await page.locator('h2', { hasText: '提议新加的' }).count()) === 1, '这一页下面列出提议新加的');
  check((await box(CREATE).locator('[data-diff="added"]').count()) >= 1, '新建：正文整块标成加上的');
  check((await box(CREATE).locator('.prop-change').first().textContent()).includes('宏观数据该从哪里取'), '写着新的标题');
  await shot('e4-proposal-create');
  n = commits();
  await box(CREATE).getByRole('button', { name: '改了再接受' }).click();
  await box(CREATE).locator('.prop-title').fill('宏观数据统一从接口取');
  await box(CREATE).getByRole('button', { name: '保存并接受' }).click();
  await flash('已改好并接受');
  check(commits() === n + 1, '新建的接受是一个提交');
  const text = fileText('role-macro/事实.md');
  check(text.indexOf('## 已有的事实') < text.indexOf('## 宏观数据统一从接口取'), '写在这个文件里，改过的标题');
  check((await page.locator('section[data-item] h2', { hasText: '宏观数据统一从接口取' }).count()) === 1, '页上多了这一条');
  p = await status(CREATE);
  check(p.status === 'accepted' && p.result_item, '提议已接受，写成了一条');

  // 5. 审核页里看到的是同样的结果。
  await page.goto(`${base}/review#/proposals/${UPDATE}`);
  await page.waitForSelector('.badge.accepted');
  check(true, '审核页里这条提议也是已接受');

  check(errors.length === 0, `控制台没有报错${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
