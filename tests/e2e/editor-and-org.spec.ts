import { test, expect } from '@playwright/test';
import { join } from 'path';

const AUTH_STATE = join(__dirname, '.auth/state.json');

test.describe('Editor UX, live split preview, and organizer workflows', () => {
  test.use({
    storageState: AUTH_STATE,
    viewport: { width: 1280, height: 800 },
    extraHTTPHeaders: { 'X-Forwarded-For': '192.0.2.31' },
  });

  test('toolbar formatting, smart Enter list/task continuation, and Tab indentation work cleanly', async ({
    page,
  }) => {
    await page.goto('/');
    await expect(page.locator('#status')).toHaveClass(/online/);

    const beforeCount = await page.locator('.pad-btn').count();
    await page.click('[data-testid="new-pad"]');
    await expect(page.locator('.pad-btn')).toHaveCount(beforeCount + 1, { timeout: 5000 });

    const editor = page.locator('[data-testid="editor"]');
    await editor.click();
    await editor.fill('重点内容');
    await editor.selectText();
    await page.click('[data-md-action="bold"]');
    await expect(editor).toHaveValue('**重点内容**');

    // Smart task continuation on Enter, then empty-item exit on second Enter
    await editor.fill('- [ ] 第一项');
    await editor.press('End');
    await editor.press('Enter');
    await editor.type('第二项');
    await expect(editor).toHaveValue('- [ ] 第一项\n- [ ] 第二项');

    await editor.press('Enter');
    await editor.press('Enter');
    await expect(editor).toHaveValue('- [ ] 第一项\n- [ ] 第二项\n');

    // Tab indentation
    await editor.press('Tab');
    await editor.type('缩进文本');
    await expect(editor).toHaveValue('- [ ] 第一项\n- [ ] 第二项\n  缩进文本');
  });

  test('live split preview renders Markdown and navigates [[wiki links]]; organizer manages folder, tags, pinning, and backlinks', async ({
    page,
  }) => {
    await page.goto('/');
    await expect(page.locator('#status')).toHaveClass(/online/);

    // Create Pad A (target) and Pad B (source referencing Pad A)
    const initialCount = await page.locator('.pad-btn').count();
    await page.click('[data-testid="new-pad"]');
    await expect(page.locator('.pad-btn')).toHaveCount(initialCount + 1, { timeout: 5000 });
    const tabA = page.locator('.pad-btn').nth(initialCount);
    const padAId = await tabA.getAttribute('data-pad-id');
    const editor = page.locator('[data-testid="editor"]');
    await editor.fill('# 目标手记 Alpha\n\n目标正文内容');

    await page.click('[data-testid="new-pad"]');
    await expect(page.locator('.pad-btn')).toHaveCount(initialCount + 2, { timeout: 5000 });
    await page.waitForTimeout(300);

    // Enable desktop split preview
    await page.click('[data-testid="split-preview-btn"]');
    await expect(page.locator('#editor-workspace')).toHaveClass(/is-split/);

    await editor.fill(`# 来源手记 Beta\n\n查看关联：[[#${padAId}]]`);
    const wikiBtn = page.locator('#split-preview-body .wiki-link').first();
    await expect(wikiBtn).toHaveText(`[[#${padAId}]]`);

    // Click wiki link -> navigates directly to Pad A
    await wikiBtn.click();
    await expect(page.locator(`[data-testid="pad-tab-${padAId}"]`)).toHaveClass(/active/);

    // Open organizer drawer and configure folder, tags, and pinned on Pad A
    await page.click('[data-testid="organizer-btn"]');
    await expect(page.locator('#organizer-drawer')).toBeVisible();

    // Backlink to Pad B should appear inside Pad A's organizer backlinks
    await expect(page.locator('#organizer-backlinks .organizer-backlink-item')).toContainText(
      '来源手记 Beta',
      { timeout: 10000 }
    );

    const rowA = page.locator(`.organizer-item:has([data-pad-id="${padAId}"])`);
    await rowA.locator('[aria-label="分组与标签"]').click();
    await expect(page.locator('#pad-meta-modal')).toBeVisible();
    await page.fill('#pad-meta-folder', '架构设计');
    await page.fill('#pad-meta-tags', 'spec, ot');
    await page.check('#pad-meta-pinned');
    await page.click('#pad-meta-submit');

    await expect(page.locator('#pad-meta-modal')).toBeHidden();
    await expect(page.locator('#organizer-list')).toContainText('架构设计');
    await expect(page.locator('#organizer-tags')).toContainText('#spec');
    await expect(page.locator(`[data-testid="pad-tab-${padAId}"]`)).toHaveClass(/pinned/);

    // Close split preview so default state stays clean
    await page.click('[data-testid="split-preview-btn"]');
  });
});
