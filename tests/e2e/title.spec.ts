import { test, expect } from '@playwright/test';

test.use({ extraHTTPHeaders: { 'X-Forwarded-For': '192.0.2.12' } });

for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
  test(`Pad titles can be renamed and searched at ${viewport.width}px`, async ({ page }) => {
    await page.setViewportSize(viewport);
    await page.goto('/');
    await expect(page.locator('#status')).toHaveClass(/online/);

    const created = page.waitForResponse((res) => res.url().endsWith('/api/pads') && res.request().method() === 'POST');
    await page.getByTestId('new-pad').click();
    const { id } = await (await created).json();
    const tab = page.getByTestId(`pad-tab-${id}`);
    await expect(tab).toHaveAttribute('aria-current', 'true');
    const editor = page.getByTestId('editor');
    await expect(editor).toHaveValue('');
    await editor.fill('# First line title');
    await expect(tab).toHaveText('First line title');
    await editor.press('Control+s');
    await expect(page.locator('#toast')).toHaveText('Saved');

    if (viewport.width < 600) {
      await tab.dispatchEvent('touchstart');
      await expect(page.locator('.pad-context-menu')).toBeVisible();
      await tab.dispatchEvent('touchend');
    } else {
      await tab.click({ button: 'right' });
    }
    await page.getByRole('button', { name: '重命名', exact: true }).click();
    const title = `周会纪要 ${id}`;
    await page.getByRole('textbox', { name: '手记标题' }).fill(title);
    await page.getByRole('button', { name: '保存', exact: true }).click();
    await expect(tab).toHaveText(title);
    await page.reload();
    await expect(tab).toHaveText(title);
    await expect(editor).toHaveValue('# First line title');

    await page.locator('#search-btn').click();
    await page.locator('#search-input').fill('周会');
    const result = page.locator(`.search-result[data-pad-id="${id}"]`);
    await expect(result).toContainText(title);
    await result.click();
    await expect(tab).toHaveAttribute('aria-current', 'true');

    await page.locator('#pad-preview-btn').click();
    await expect(page.locator('#preview-modal')).toBeVisible();
    await expect(page.locator('#preview-title')).toHaveText(title);
    await expect(page.locator('#preview-body h1')).toHaveText('First line title');
    await page.locator('#preview-close').click();
    await expect(page.locator('#preview-modal')).toBeHidden();
  });
}
