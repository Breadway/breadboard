// Run after npm run build. All requests, including assets, stay local.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { fileURLToPath } from 'node:url';

const browser = await chromium.launch({ executablePath: process.env.BREADBOARD_CHROME_PATH });
try {
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  const issues = Array.from({ length: 501 }, (_, i) => ({
    id: i + 1, key: `BB-${i+1}`, title: `Task ${i+1}`, body: 'Original', type: 'issue',
    project_id: 1, status: i === 0 ? 'backlog' : i === 1 ? 'todo' : i === 500 ? 'doing' : 'done',
    priority: 'none', labels: [], links: [], comments: [], updated_at: '2026-01-01T00:00:00Z',
  }));
  let owner = true, pages = 0, saves = 0;
  const post = Promise.withResolvers(), deletion = Promise.withResolvers();
  await page.route('**/*', async route => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname;
    const respond = (json, status = 200) => route.fulfill({ json, status });
    if (path === '/' || path.startsWith('/assets/')) {
      return route.fulfill({ path: fileURLToPath(new URL(`../dist${path === '/' ? '/index.html' : path}`, import.meta.url)) });
    }
    if (path === '/api/me') return respond({ id: 1, login: 'tester', is_owner: owner });
    if (path === '/api/projects') return respond([{ id: 1, key: 'BB', name: 'Breadboard' }]);
    if (path === '/api/issues') {
      if (!url.searchParams.has('offset')) return respond(issues.slice(0,500));
      assert.equal(url.searchParams.get('offset'), '500');
      return ++pages === 1 ? respond({}, 500) : respond(issues.slice(500));
    }
    if (path.startsWith('/api/usage/issues/')) return respond({ spend_warn_usd: 5, total_tokens: 25,
      api_equivalent: { usd: 0.01, models: [{ provider: 'demo', model: 'demo/example', usd: 0.01, total_tokens: 25 }] } });
    if (path === '/api/issues/BB-1/comments') {
      await post.promise;
      return respond({ id: 1, body: 'Late response', created_at: '2026-01-01T00:00:00Z' });
    }
    const issue = issues.find(i => path === `/api/issues/${i.key}`);
    if (issue) {
      if (req.method() === 'PATCH') {
        if (!saves++) return respond({}, 500);
        return respond(Object.assign(issue, req.postDataJSON()));
      }
      if (req.method() === 'DELETE') {
        if (issue.id === 2) return route.fulfill({ status: 204 });
        await deletion.promise;
        return respond({}, 500);
      }
      return respond(issue);
    }
    return respond([]);
  });
  await page.goto('https://board.test/');
  const card = id => page.locator('.card').filter({ has: page.getByText(`BB-${id}`, { exact: true }) });
  const close = () => page.locator('.drawer [aria-label="Close"]').click();
  const comment = page.locator('.compose textarea');
  await page.getByText('Retry loading issues').click();
  await card(501).waitFor();
  await card(2).focus();
  await page.keyboard.press('Enter');
  await page.locator('.drawer textarea.title').waitFor();
  assert.equal(await page.locator('.drawer textarea.title').inputValue(), 'Task 2');
  await page.locator('.drawer .dtabs button', { hasText: 'Code' }).click();
  await page.getByText('demo/example').waitFor();
  await page.locator('.drawer .dtabs button', { hasText: 'Overview' }).click();
  await page.locator('.drawer h3 button').filter({ hasText: 'Edit' }).click();
  const desc = page.locator('textarea.desc');
  await desc.fill('Keep me');
  await page.locator('.drawer').getByText('Save', { exact: true }).click();
  const retry = page.locator('.drawer').getByText('Retry', { exact: true });
  await retry.waitFor();
  assert.equal(await desc.inputValue(), 'Keep me');
  await retry.click();
  await page.getByText('Keep me').waitFor();
  await close();
  await card(1).click();
  await comment.fill('Late response');
  await page.locator('.compose button').click();
  await close();
  await card(2).click();
  assert.equal(await comment.inputValue(), '');
  await comment.fill('Other thread');
  const sent = page.waitForResponse(r => r.url().endsWith('/BB-1/comments'));
  post.resolve();
  await sent;
  await page.waitForFunction(() => document.querySelector('.compose textarea')?.value === 'Other thread');
  assert.equal(await page.getByText('Late response').count(), 0);
  await close();
  await page.locator('.lane .add').nth(1).focus();
  await page.keyboard.press('Enter');
  await page.locator('.pal').waitFor();
  for (const label of ['Approvals','Chat']) await page.locator('.pal').getByText(label, { exact: true }).waitFor();
  await page.keyboard.press('Escape');
  for (const id of [1,2]) {
    await card(id).click();
    await page.locator('[title="More actions"]').click();
    await page.getByText('Delete issue…').click();
    const started = page.waitForRequest(r => r.method() === 'DELETE');
    await page.locator('button.danger.confirm').click();
    await started;
  }
  await page.getByText('Deleted BB-2').waitFor();
  deletion.resolve();
  await card(1).waitFor();
  assert.equal(await card(2).count(), 0);
  owner = false;
  await page.reload();
  await card(1).waitFor();
  await page.keyboard.press('Control+k');
  await page.locator('.pal').getByText('Chat', { exact: true }).waitFor();
  assert.equal(await page.locator('.pal').getByText('Approvals', { exact: true }).count(), 0);
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
