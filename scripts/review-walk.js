// 在浏览器里把审核页点一遍：登录、看提议、接受、改了再接受、拒绝、待复核、浏览、改单条、
// 可以整理的（挑留哪条、做成整理提议、打开时标出会跳过的步骤、勾掉一步再批准）、按岗位看包。
// 对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。要装 Playwright 和 Chromium：
//
//   node scripts/review-walk.js http://127.0.0.1:7351 tcms-demo/reviewer.txt tcms-demo/agent.txt [截图目录]
const { chromium } = require('playwright');
const fs = require('fs');
const [base, tokenFile, agentFile, shots] = process.argv.slice(2);
const reviewer = fs.readFileSync(tokenFile, 'utf8').trim();
const agent = fs.readFileSync(agentFile, 'utf8').trim();
const log = (...a) => console.log(...a);
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
// 演示数据里宏观岗位的记忆（review-demo.sh）：1 到 3、4 到 5、6 到 7 各是一组相近的。
const MEM = (n) => `ctx_01JDX4M6Q8M0000000000000${String(n).padStart(2, '0')}`;
async function api(method, p, body) {
  const r = await fetch(base + p, {
    method,
    headers: { Authorization: `Bearer ${reviewer}`, 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`${method} ${p}：${r.status} ${await r.text()}`);
  return r.json();
}

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  // 每张截图前查一下：页面上不该出现 null、undefined 这样的字。
  const shot = async (name) => {
    const text = await page.evaluate(() => document.body.innerText);
    if (/\bnull\b|\bundefined\b|NaN/.test(text)) errors.push(`${name} 页面上出现了 null/undefined/NaN`);
    if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true });
  };

  await page.goto(`${base}/review`);
  await page.waitForSelector('#token');
  await shot('01-login');

  // agent 的令牌登录不了。
  await page.fill('#token', agent);
  await page.click('button[type=submit]');
  await page.waitForSelector('.note.err');
  check((await page.textContent('.note.err')).includes('不是审核的人的令牌'), 'agent 的令牌登录不了审核页');
  // 上面那次 401 浏览器会记一条“加载资源失败”，是预期的；从这里开始不该再有报错。
  errors.length = 0;

  await page.fill('#token', reviewer);
  await page.click('button[type=submit]');
  await page.waitForSelector('.list li');
  check((await page.textContent('#who-name')) === '王审核', '用审核令牌登录，右上角显示名字');
  const rows = await page.$$eval('.list .row .title', (els) => els.map((e) => e.textContent));
  check(rows.length === 4, `待审核的提议列出 4 条：${rows.join('，')}`);
  await shot('02-proposals');

  // 修改的提议：差异。
  await page.click('text=宏观数据从哪里取');
  await page.waitForSelector('.diff');
  const removed = await page.$$eval('.diff .removed', (els) => els.map((e) => e.textContent));
  const added = await page.$$eval('.diff .added', (els) => els.map((e) => e.textContent));
  check(removed.includes('CPI 用国家统计局的数。') && added.includes('CPI、PPI 都用国家统计局的数，周报里注明。'), '修改的提议显示差异（删掉的、加上的）');
  await shot('03-update-diff');
  await page.click('#accept');
  await page.waitForSelector('.note.ok');
  check((await page.textContent('.note.ok')).includes('已接受'), '点“接受”，提议变成已接受');
  check((await page.textContent('.badges')).includes('已接受'), '页面上的状态跟着变');
  await shot('04-accepted');

  // 新建的提议，有相近的条目：对照着看，改了再接受。
  await page.click('text=← 提议列表');
  await page.waitForSelector('.list li');
  await page.click('text=宏观数据该从哪里取');
  await page.waitForSelector('details.conflict');
  await page.click('details.conflict summary');
  const compare = await page.textContent('details.conflict');
  check(compare.includes('CPI、PPI 都用国家统计局的数') && compare.includes('Finance Macro Data API'), '相近的条目展开后，提议和现在的正文并排对照');
  check(!(await page.isVisible('#edit-form')) && !(await page.isVisible('#reject-form')), '“改了再接受”和“拒绝”的表单默认收起');
  await shot('05-conflict');
  await page.click('#edit');
  check(await page.isVisible('#edit-form') && !(await page.isVisible('#reject-form')), '点“改了再接受”只展开它自己的表单');
  await page.fill('#edit-title', '宏观数据统一从 Finance Macro Data API 取');
  await page.fill('#edit-body', '统一走 Finance Macro Data API；统计局、FRED 的数都在里面。');
  await page.fill('#edit-file', 'role-macro/接口.md');
  await page.fill('#accept-note', '标题写清楚');
  await shot('06-edit-before-accept');
  await page.click('#edit-form button[type=submit]');
  await page.waitForSelector('.note.ok');
  check((await page.textContent('.note.ok')).includes('role-macro/接口.md'), '改了标题、正文、文件再接受，写进指定的文件');
  check((await page.textContent('h1')).includes('宏观数据该从哪里取'), '提议页保留提议原来的标题');

  // 拒绝。
  await page.click('text=← 提议列表');
  await page.waitForSelector('.list li');
  await page.click('text=周报用表格');
  await page.waitForSelector('#reject');
  await page.click('#reject');
  await page.fill('#reject-note', '周报还在用表格');
  await page.click('#reject-form button[type=submit]');
  await page.waitForSelector('.note.ok');
  check((await page.textContent('.badges')).includes('已拒绝'), '填了理由拒绝，提议变成已拒绝');
  await shot('07-rejected');

  await page.click('text=← 提议列表');
  await page.waitForSelector('.list li');
  const left = await page.$$eval('.list .row .title', (els) => els.map((e) => e.textContent));
  check(left.length === 1 && left[0] === 'CPI 发布日', '待审核的只剩 1 条');
  await page.selectOption('#status', 'all');
  await page.waitForFunction(() => document.querySelectorAll('.list li').length === 4);
  check(true, '切到“全部”能看到处理过的');

  // 待复核。
  await page.click('nav a[data-tab=due]');
  await page.waitForSelector('#within');
  await page.waitForSelector('.list li, .empty');
  const due = await page.$$eval('.list .row .title', (els) => els.map((e) => e.textContent));
  check(due.length === 2 && due[0] === 'PMI 的口径', `待复核列出过期的 2 条：${due.join('，')}`);
  await shot('08-due');
  await page.click('text=PMI 的口径');
  await page.waitForSelector('#item-form');
  await page.fill('#item-review', '2027-05-01');
  await page.fill('#item-body', 'PMI 指官方制造业 PMI；非制造业的要写明。');
  await shot('09-item-edit');
  await page.click('#item-form button[type=submit]');
  await page.waitForSelector('.note.ok');
  check((await page.textContent('.note.ok')).includes('第 2 版'), '改复核日期和正文保存，成了第 2 版');
  await page.click('nav a[data-tab=due]');
  await page.waitForFunction(() => document.querySelectorAll('.list li').length === 1);
  check(true, '复核过的那条不在待复核里了');

  // 浏览：按范围过滤、检索。（服务收到通知后换索引，等一下。）
  await page.waitForTimeout(1500);
  await page.click('nav a[data-tab=items]');
  await page.waitForSelector('#scope');
  await page.selectOption('#scope', 'role:macro');
  await page.waitForFunction(() => {
    const rows = [...document.querySelectorAll('.list .row .title')];
    return rows.length > 0 && rows.every((e) => e.closest('.row').textContent.includes('role:macro'));
  });
  const macro = await page.$$eval('.list .row .title', (els) => els.map((e) => e.textContent));
  check(macro.includes('宏观数据统一从 Finance Macro Data API 取'), `按范围 role:macro 浏览，能看到刚接受的：${macro.join('，')}`);
  await page.selectOption('#scope', '');
  await page.fill('#q', '非制造业');
  await page.click('form.toolbar button[type=submit]');
  await page.waitForFunction(() => document.querySelectorAll('.list li').length === 1);
  check((await page.textContent('.list .row .title')) === 'PMI 的口径', '全文检索“非制造业”找到刚改过的那条');
  await shot('10-items');

  // 可以整理的：同一个范围里相近的记忆，每组挑留哪条，做成一条整理提议。
  await page.click('nav a[data-tab=tidy]');
  await page.waitForSelector('.tidy-group');
  const groups = await page.$$eval('.tidy-group', (els) => els.map((e) => e.querySelectorAll('.tidy-item:not(.tidy-none)').length));
  check(groups.join(',') === '3,2,2', `role:macro 里找出 3 组相近的记忆（${groups.join('、')} 条）`);
  check((await page.textContent('section.tidy-scope h2')).includes('一次最多归档 4 条'), '写明这个范围有几条记忆、一次最多归档几条');
  check(await page.isChecked(`.tidy-group[data-group="0"] input[value="${MEM(1)}"]`), '每组默认勾上建议留下的那条');
  await shot('12-tidy');
  // 第一组留第 3 条（不是建议的那条），其余照默认。
  await page.check(`.tidy-group[data-group="0"] input[value="${MEM(3)}"]`);
  await page.click('section.tidy-scope button.tidy-submit');
  await page.waitForSelector('.tidy-step');
  check((await page.textContent('.note.ok')).includes('已做成一条整理提议'), '点一下做成整理提议，跳到这条提议');
  check((await page.textContent('h1')).includes('整理 role:macro 的记忆：合并 3 组'), `标题是摘要：${await page.textContent('h1')}`);
  const steps = await page.$$eval('.tidy-step', (els) => els.map((e) => e.textContent));
  check(steps.length === 3 && steps[0].includes('进出口数据从海关下载') && steps[0].includes('海关进出口数据在哪下载'), '列出每一步，第一步留的是挑的那条');
  const tidyUrl = page.url();

  // 提议之后人改了第三组里的一条（走改单条的接口）：再打开时第 3 步标成会跳过，勾不上。
  const m7 = await api('GET', `/api/items/${MEM(7)}`);
  await api('POST', `/api/items/${MEM(7)}/edit`, { base_revision: m7.item.revision, body: '原来是周一，现在改到周二。' });
  await page.goto('about:blank');
  await page.goto(tidyUrl);
  await page.waitForSelector('.tidy-step[data-step="3"] .skip-reason');
  check((await page.textContent('.tidy-step[data-step="3"] .skip-reason')).includes('第 2 版'), '版本号对不上的那步打开时就标出会跳过，写明为什么');
  check(await page.isDisabled('.tidy-step[data-step="3"] input.step-on') && !(await page.isChecked('.tidy-step[data-step="3"] input.step-on')), '会跳过的那步勾不上');
  check(await page.isChecked('.tidy-step[data-step="1"] input.step-on') && await page.isChecked('.tidy-step[data-step="2"] input.step-on'), '能做的几步默认勾上');
  await shot('13-tidy-proposal');
  // 勾掉第 2 步再批准。
  await page.uncheck('.tidy-step[data-step="2"] input.step-on');
  check((await page.textContent('#tidy-accept')).includes('1 步'), '按钮写明接受几步');
  await page.click('#tidy-accept');
  await page.waitForSelector('.note.ok');
  const done = await page.textContent('.note.ok');
  check(done.includes('合并了 1 组（并掉 2 条）') && done.includes('跳过 2 步') && done.includes('审核的人去掉了这一步'), `批准以后给一份摘要：${done}`);
  check((await page.textContent('.badges')).includes('已接受'), '整理提议变成已接受');
  await shot('14-tidy-accepted');
  const st = async (n) => (await api('GET', `/api/items/${MEM(n)}`)).item.status;
  check(await st(3) === 'active' && await st(1) === 'archived' && await st(2) === 'archived', '留下的那条还在，并进去的两条归档了');
  check(await st(4) === 'active' && await st(5) === 'active' && await st(6) === 'active', '勾掉的、跳过的那几步没动');

  // 按岗位看包：选岗位、写任务，看每一条为什么在、每个范围占了多少，和编出来的包。
  await page.click('nav a[data-tab=pack]');
  await page.waitForSelector('#pack-form');
  const roles = await page.$$eval('#pack-role option', (els) => els.map((e) => e.value));
  check(roles.includes('macro'), `按岗位看包：岗位里有 macro（${roles.join('，')}）`);
  check((await page.textContent('#pack-team option')).includes('research'), '团队默认按 teams.yaml，写明是 research');
  await page.selectOption('#pack-role', 'macro');
  await page.fill('#pack-task', '周报前要核对统计局的数');
  await page.fill('#pack-budget', '8000');
  await page.click('#pack-form button[type=submit]');
  await page.waitForSelector('#pack-result');
  check((await page.textContent('#pack-summary')).includes('macro · 团队 research'), '编出来的包用的是 macro、团队 research');
  const prefixWhy = await page.$$eval('[data-placement=prefix] .why', (els) => els.map((e) => e.textContent));
  check(prefixWhy.length === 2 && prefixWhy.every((w) => w === '规则，总在固定前缀'), `固定前缀里是两条规则，写明为什么：${prefixWhy.join('，')}`);
  const fullWhy = await page.$$eval('[data-placement=full] .why', (els) => els.map((e) => e.textContent));
  check(fullWhy.length > 0 && fullWhy.every((w) => w.startsWith('命中任务（分数 ') && w.endsWith('放了全文')), `按任务挑中的写了分数和命中的词：${fullWhy[0]}`);
  const scopeRows = await page.$$eval('table.scopes tbody tr td:first-child', (els) => els.map((e) => e.textContent));
  check(scopeRows.includes('org') && scopeRows.includes('role:macro'), `每个范围占了多少 token：${scopeRows.join('，')}`);
  await page.click('#pack-prefix summary');
  check((await page.textContent('#pack-prefix pre')).startsWith('# 团队上下文'), '展开能看到编出来的固定前缀');
  await shot('15-pack');
  // 预算小一点：命中的放不下全文，写明是装不下（或目录也放不下）。
  await page.fill('#pack-budget', '560');
  await page.click('#pack-form button[type=submit]');
  await page.waitForFunction(() => (document.querySelector('#pack-summary') || {}).textContent?.includes('预算 560'));
  const lower = await page.$$eval('[data-placement=summary] .why, [data-placement=title] .why, [data-placement=omitted] .why', (els) => els.map((e) => e.textContent));
  check(lower.some((w) => w.startsWith('命中任务') && /装不下|放不下/.test(w)), `预算小时写明命中的是装不下：${lower.join('，')}`);
  await shot('16-pack-small');

  // 窄屏。
  await page.setViewportSize({ width: 390, height: 800 });
  await page.goto(`${base}/review#/proposals`);
  await page.waitForSelector('.list li, .empty');
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);
  check(!overflow, '手机宽度下没有横向滚动');
  await shot('11-mobile');
  await page.goto(`${base}/review#/pack`);
  await page.waitForSelector('#pack-result');
  const packOverflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);
  check(!packOverflow, '手机宽度下看包的页面也没有横向滚动');
  await shot('17-pack-mobile');

  check(errors.length === 0, `浏览器控制台没有报错${errors.length ? '：' + errors.join(' | ') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e.message); process.exit(1); });
