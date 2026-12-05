import { expect, test as base, type Page } from '@playwright/test';
import { randomUUID } from 'node:crypto';

const test = base.extend<{
  seedPad: (texts: string[], password?: string) => Promise<number>;
}>({
  seedPad: async ({ request, baseURL }, use) => {
    if (!baseURL) throw new Error('Pad fixtures require a Playwright baseURL');
    const headers = { Origin: new URL(baseURL).origin };

    await use(async (texts, password) => {
      const created = await request.post('/api/pads', { headers });
      await expect(created).toBeOK();
      const { id, textVersion } = await created.json();
      let baseVersion = textVersion;
      for (const text of texts) {
        const saved = await request.put(`/api/pads/${id}/text`, {
          headers,
          data: { text, baseVersion },
        });
        await expect(saved).toBeOK();
        ({ textVersion: baseVersion } = await saved.json());
      }
      if (password) {
        const locked = await request.post(`/api/pads/${id}/password`, {
          headers,
          data: { password },
        });
        await expect(locked).toBeOK();
      }
      return id;
    });
  },
});

// Give this spec its own rate-limit bucket, as if a separate client were behind the proxy.
test.use({ extraHTTPHeaders: { 'X-Forwarded-For': '192.0.2.10' } });

function padTab(page: Page, id: number) {
  return page.getByTestId(`pad-tab-${id}`);
}

async function expectOpenPad(page: Page, id: number, text: string) {
  await expect(page).toHaveURL(new RegExp(`#/pad/${id}$`));
  await expect(padTab(page, id)).toHaveClass(/\bactive\b/);
  await expect(page.getByTestId('editor')).toHaveValue(text);
}

async function openHistory(page: Page, padId: number) {
  await padTab(page, padId).click({ button: 'right' });
  await page.getByRole('button', { name: '历史版本', exact: true }).click();
  return page.locator('#revision-modal');
}

function revisionRow(page: Page, version: number) {
  return page.locator('#revision-list').getByRole('button', {
    name: new RegExp(`^v${version}\\s`),
  });
}

function trashRow(page: Page, padId: number) {
  return page.locator('#trash-list .trash-row').filter({
    has: page.locator(`[data-tid="${padId}"].trash-restore`),
  });
}

test.describe('Revision history, trash, and pad routes', () => {
  test('previews a revision and preserves the current body on rollback', async ({
    page,
    seedPad,
  }) => {
    const snapshot = '# Earlier draft\n\n<strong>Literal markup</strong>';
    const latest = '# Latest draft\n\nKeep this version after rollback.';
    // The E2E server snapshots every two versions, so v3 exists only as live text.
    const id = await seedPad(['First draft', snapshot, latest]);
    await page.goto(`/#/pad/${id}`);
    await expectOpenPad(page, id, latest);

    const history = await openHistory(page, id);
    const preview = history.locator('#revision-preview-text');
    await expect(history).toBeVisible();
    await expect(revisionRow(page, 2)).toBeVisible();
    await expect(revisionRow(page, 3)).toHaveCount(0);
    await expect(preview).toBeHidden();
    await revisionRow(page, 2).click();
    await expect(preview).toBeVisible();
    await expect(preview).toHaveJSProperty('textContent', snapshot);
    await expect(page.getByTestId('editor')).toHaveValue(latest);

    await history.getByTestId('revision-restore-btn').click();
    const confirmation = page.locator('#confirm-modal');
    await expect(confirmation).toContainText('回滚到 v2？');
    await confirmation.getByRole('button', { name: '回滚', exact: true }).click();
    await expect(confirmation).toBeHidden();
    await expect(history).toBeHidden();
    await expectOpenPad(page, id, snapshot);

    await openHistory(page, id);
    await expect(revisionRow(page, 4)).toBeVisible();
    await revisionRow(page, 3).click();
    await expect(preview).toHaveJSProperty('textContent', latest);
    await page.reload();
    await expectOpenPad(page, id, snapshot);
  });

  test('moves a pad to trash and restores its text and revision history', async ({
    page,
    seedPad,
  }) => {
    const snapshot = '# Draft before trash';
    const latest = '# Saved before moving to trash';
    const id = await seedPad(['Initial draft', snapshot, latest]);
    const tab = padTab(page, id);
    await page.goto(`/#/pad/${id}`);
    await expectOpenPad(page, id, latest);

    await tab.click({ button: 'right' });
    await page.getByRole('button', { name: '移到回收站', exact: true }).click();
    const confirmation = page.locator('#confirm-modal');
    await expect(confirmation).toContainText(`把 Pad ${id} 移到回收站？`);
    await confirmation.getByRole('button', { name: '移到回收站', exact: true }).click();
    await expect(tab).toHaveCount(0);

    await page.getByTestId('trash-btn').click();
    const trash = page.locator('#trash-modal');
    const row = trashRow(page, id);
    await expect(row).toBeVisible();
    await row.getByRole('button', { name: '恢复', exact: true }).click();
    await expect(row).toHaveCount(0);
    await expect(tab).toBeVisible();
    await trash.getByRole('button', { name: '关闭', exact: true }).click();
    await tab.click();
    await expectOpenPad(page, id, latest);

    const history = await openHistory(page, id);
    await revisionRow(page, 2).click();
    await expect(history.locator('#revision-preview-text')).toHaveJSProperty(
      'textContent',
      snapshot
    );
  });

  test('opens the named pad from a direct hash link and after reload', async ({
    page,
    seedPad,
  }) => {
    const text = '# Pad reached from its URL';
    const id = await seedPad([text]);

    await page.goto(`/#/pad/${id}`);
    await expectOpenPad(page, id, text);
    await page.reload();
    await expectOpenPad(page, id, text);
  });

  test('unlocks a password-protected pad reached from a direct hash link', async ({
    page,
    seedPad,
  }) => {
    const text = '# Locked pad reached from its URL';
    const password = randomUUID();
    const id = await seedPad([text], password);

    await page.goto(`/#/pad/${id}`);
    const unlock = page.locator('#unlock-modal');
    await expect(unlock).toBeVisible();
    await expect(page.getByTestId('editor')).toHaveValue('');
    await unlock.getByTestId('unlock-input').fill(password);
    await unlock.getByTestId('unlock-confirm-btn').click();
    await expect(unlock).toBeHidden();
    await expectOpenPad(page, id, text);
  });

  test('opens the trash dialog from a direct hash link', async ({ page }) => {
    await page.goto('/#/trash');
    await expect(page).toHaveURL(/#\/trash$/);
    const trash = page.locator('#trash-modal');
    await expect(trash).toBeVisible();
    const empty = trash.getByText('回收站是空的', { exact: true });
    const firstRow = trash.locator('.trash-row').first();
    await expect(empty.or(firstRow)).toBeVisible();
  });

  test('back and forward restore each pad without adding history entries', async ({
    page,
    seedPad,
  }) => {
    const firstText = '# First history entry';
    const secondText = '# Second history entry';
    const thirdText = '# Third history entry';
    const first = await seedPad([firstText]);
    const second = await seedPad([secondText]);
    const third = await seedPad([thirdText]);

    await page.goto(`/#/pad/${first}`);
    await expectOpenPad(page, first, firstText);
    const initialLength = await page.evaluate(() => history.length);

    await padTab(page, second).click();
    await expectOpenPad(page, second, secondText);
    await padTab(page, third).click();
    await expectOpenPad(page, third, thirdText);
    expect(await page.evaluate(() => history.length)).toBe(initialLength + 2);

    await page.goBack();
    await expectOpenPad(page, second, secondText);
    await page.goBack();
    await expectOpenPad(page, first, firstText);
    await page.goForward();
    await expectOpenPad(page, second, secondText);
    await page.goForward();
    await expectOpenPad(page, third, thirdText);
    expect(await page.evaluate(() => history.length)).toBe(initialLength + 2);
  });
});
