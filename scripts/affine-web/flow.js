// S0 的端到端流程：用官方 AFFiNE 网页版（服务端自己发的那份），在无头浏览器里把第一版要的流程点一遍：
// 登录、建工作区、新建文档写字、另一个客户端看到再写、插图片、刷新以后都还在、成员页、邀请。
// 先对着官方 AFFiNE 跑（中间隔一层 proxy.js 录请求），以后对着我们的服务端跑同一份。要装 Playwright 和 Chromium：
//
//   AFFINE_TEST_EMAIL=... AFFINE_TEST_PASSWORD=... node scripts/affine-web/flow.js http://127.0.0.1:3011 [截图目录]
//
// 每一步打一行：✓ 过了、✗ 没过、! 已知问题（不算失败）。有没过的退出码是 1。没过的那一步会给每个页面截一张图。
// 选元素用网页版自带的 data-testid 和英文界面上的字，换 AFFiNE 版本时可能要跟着改。
const { chromium } = require('playwright');
const path = require('path');

const base = (process.argv[2] || 'http://127.0.0.1:3011').replace(/\/$/, '');
const shots = process.argv[3] || '.';
const email = process.env.AFFINE_TEST_EMAIL;
const password = process.env.AFFINE_TEST_PASSWORD;
if (!email || !password) {
  console.error('要设 AFFINE_TEST_EMAIL 和 AFFINE_TEST_PASSWORD');
  process.exit(2);
}
// 一张 40×30 的红色 PNG。
const RED_PNG =
  'iVBORw0KGgoAAAANSUhEUgAAACgAAAAeCAIAAADRv8uKAAAAKUlEQVR4nO3NoQ0AAAwCMP5/ensBh2lS31wysVnFYrFYLBaLxWKxWFx5Pp2rjeB5c/4AAAAASUVORK5CYII=';

const pages = [];
let failed = 0;
async function step(name, f, opt = {}) {
  const t = Date.now();
  try {
    await f();
    console.log('✓', name, `${Date.now() - t}ms`);
  } catch (e) {
    for (const [i, pg] of pages.entries()) {
      await pg.screenshot({ path: path.join(shots, `fail-${name}-${i}.png`) }).catch(() => {});
    }
    if (opt.known) {
      console.log('!', name, '已知问题：' + opt.known);
    } else {
      failed++;
      console.log('✗', name, String(e).split('\n')[0]);
    }
  }
}

async function signIn(p) {
  await p.goto(base + '/sign-in', { waitUntil: 'load' });
  await p.fill('input[type=email]', email);
  await p.click('[data-testid=continue-login-button]');
  await p.fill('input[type=password]', password);
  await p.keyboard.press('Enter');
  await p.waitForURL(/\/workspace\//, { timeout: 30000 });
}

(async () => {
  const browser = await chromium.launch();
  const p = await (await browser.newContext()).newPage();
  pages.push(p);
  const stamp = Date.now().toString(36);
  const first = '第一个客户端写的 ' + stamp;
  const second = '第二个客户端写的 ' + stamp;
  let workspace;

  await step('登录', () => signIn(p));
  await step('建工作区', async () => {
    const wsOf = (u) => (String(u).match(/\/workspace\/([0-9a-f-]{36})\//) || [])[1];
    const before = wsOf(p.url());
    await p.click('[data-testid=current-workspace-card]');
    await p.click('[data-testid=new-workspace]');
    await p.fill('[data-testid=create-workspace-input]', 'e2e-' + stamp);
    await p.click('[data-testid=create-workspace-create-button]');
    // 登录以后本来就在某个工作区里，要等地址换成新的那个。
    await p.waitForURL((u) => wsOf(u) && wsOf(u) !== before, { timeout: 30000 });
    workspace = wsOf(p.url());
    await p.waitForTimeout(2000);
  });
  await step('新建文档写字', async () => {
    await p.click('[data-testid=sidebar-new-page-button]');
    await p.waitForURL(/\/workspace\/[^/]+\/[^/]+$/, { timeout: 15000 });
    await p.waitForTimeout(2000);
    await p.keyboard.type('标题' + stamp);
    await p.keyboard.press('Enter');
    await p.keyboard.type(first);
    await p.waitForTimeout(2000);
  });

  // 第二个客户端：另一个浏览器上下文，重新登录，从“全部文档”点进去。
  // 同一个上下文里新开标签页直接打开文档地址，官方网页版 0.27.5-beta.3 自己会崩（读不到 openOptions），和服务端无关。
  const q = await (await browser.newContext()).newPage();
  pages.push(q);
  await step('另一个客户端看到、再写、第一个客户端看到', async () => {
    await signIn(q);
    await q.goto(`${base}/workspace/${workspace}/all`, { waitUntil: 'load' });
    await q.getByText('标题' + stamp).first().click({ timeout: 20000 });
    await q.getByText(first).waitFor({ timeout: 20000 });
    await q.getByText(first).click();
    await q.keyboard.press('End');
    await q.keyboard.press('Enter');
    await q.keyboard.type(second);
    await p.getByText(second).waitFor({ timeout: 20000 });
  });
  await step('插图片', async () => {
    // 点在这一行的最右边再回车，免得把字拆成两段。
    const line = p.getByText(second);
    const box = await line.boundingBox();
    await line.click({ position: { x: box.width - 1, y: box.height / 2 } });
    await p.keyboard.press('End');
    await p.keyboard.press('Enter');
    // 斜杠菜单的“图片”在无头浏览器里不弹选文件的框，改成粘贴一张图，编辑器一样走上传附件。
    await p.evaluate((b64) => {
      const bin = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
      const dt = new DataTransfer();
      dt.items.add(new File([bin], 'red.png', { type: 'image/png' }));
      const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
      (document.activeElement || document.body).dispatchEvent(ev);
    }, RED_PNG);
    await p.locator('affine-image img').first().waitFor({ timeout: 20000 });
    await p.waitForTimeout(3000);
  });
  await step('刷新以后都还在', async () => {
    await q.close();
    pages.pop();
    await p.reload({ waitUntil: 'load' });
    await p.getByText(second).waitFor({ timeout: 20000 }).catch((e) => {
      throw new Error('刷新以后没有字：' + e.message.split('\n')[0]);
    });
    await p.locator('affine-image img').first().waitFor({ timeout: 20000 }).catch((e) => {
      throw new Error('刷新以后没有图：' + e.message.split('\n')[0]);
    });
  });
  await step('打开工作区设置的成员页', async () => {
    await p.click('[data-testid=slider-bar-workspace-setting-button]');
    await p.click('[data-testid="workspace-setting:members"]');
    await p.locator('[data-testid=member-item]').first().waitFor({ timeout: 15000 });
  });
  // 官方服务端照 start-affine.sh 的起法，发邮件邀请会在服务端报“invite subject hash salt is required”，按钮一直转圈。
  // 请求（GraphQL 的 inviteByEmails）照样发出去、录得下来；记成已知问题。
  await step('邀请成员（发邮件）', async () => {
    await p.locator('[role=dialog] button', { hasText: 'Invite members' }).first().click();
    await p.getByPlaceholder(/Enter email/).fill(`member-${stamp}@tcms.test`);
    await p.keyboard.press('Enter');
    await p.click('[data-testid=confirm-modal-confirm]');
    await p.locator('[data-testid=confirm-modal-confirm]').waitFor({ state: 'detached', timeout: 15000 });
  }, { known: '官方服务端缺一项配置（invite subject hash salt），发邮件邀请转圈不返回' });
  await step('邀请成员（邀请链接）', async () => {
    if (!(await p.getByText('Invite Link', { exact: true }).count())) {
      await p.keyboard.press('Escape');
      await p.locator('[role=dialog] button', { hasText: 'Invite members' }).first().click();
    }
    await p.getByText('Invite Link', { exact: true }).click();
    await p.locator('[role=dialog] button', { hasText: 'Generate' }).first().click();
    await p.waitForFunction(
      () => [...document.querySelectorAll('[role=dialog] input')].some((i) => /invite/.test(i.value)),
      null,
      { timeout: 15000 },
    );
  });

  await p.waitForTimeout(3000); // 让代理把最后的请求写下来
  await browser.close();
  console.log(failed ? `${failed} 步没过` : '都过了（已知问题除外）');
  process.exit(failed ? 1 : 0);
})();
