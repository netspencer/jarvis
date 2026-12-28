import { expect, test } from '@playwright/test';
import { DisposableJarvisServer, pairControllerPage } from './helpers/server';

test('a paired phone shows observed vacuum state and sends only the chosen action', async ({ page }) => {
  const server = await DisposableJarvisServer.start();
  try {
    await page.setViewportSize({ width: 390, height: 844 });
    await pairControllerPage(page, server, 'Cleaning phone');
    const panel = page.getByTestId('cleaning-section');
    await expect(panel).toHaveCount(0);
    await page.route('**/api/auth/status', async route => {
      const response = await route.fetch();
      await route.fulfill({ response, json: { ...await response.json(), vacuum_enabled: true, vacuum_control: true } });
    });
    let state = 'docked';
    await page.route('**/api/vacuum', route => route.fulfill({ json: { state, battery: 75 } }));
    const actions: string[] = [];
    await page.route('**/api/commands', async route => {
      const { operation, args } = route.request().postDataJSON();
      expect(operation).toBe('vacuum.command');
      actions.push(args.action);
      state = args.action === 'start' ? 'cleaning' : args.action === 'pause' ? 'paused' : 'returning';
      await route.fulfill({ json: { operation, message: 'Accepted', status: 'accepted_unconfirmed_state' } });
    });
    await page.reload();
    await expect(panel).toContainText('Docked · 75% battery');
    await expect(panel.getByText('Return to dock')).toBeDisabled();
    await panel.getByText('Clean whole home').click();
    await panel.getByText('Pause', { exact: true }).click();
    await expect(panel.getByText('Resume')).toBeEnabled();
    await panel.getByText('Return to dock').click();
    await expect(panel).toContainText('Returning');
    expect(actions).toEqual(['start', 'pause', 'dock']);
  } finally {
    await server.stop();
  }
});
