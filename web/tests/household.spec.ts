import { expect, test } from '@playwright/test';
import {
  DisposableJarvisServer,
  pairControllerPage,
  pairDisplayPage,
} from './helpers/server';

test.describe('U8: Multi-Device Household E2E (2 Phones + Mac Display + Revocation)', () => {
  let server: DisposableJarvisServer;

  test.beforeEach(async () => {
    server = await DisposableJarvisServer.start();
  });

  test.afterEach(async () => {
    await server.stop();
  });

  test('two phones and one display stay in sync across groceries, undo, reminders, and device revocation', async ({
    browser,
  }) => {
    // Three completely isolated browser contexts: Phone 1, Phone 2, and Mac Display
    const phone1Ctx = await browser.newContext();
    const phone2Ctx = await browser.newContext();
    const displayCtx = await browser.newContext();

    const phone1 = await phone1Ctx.newPage();
    const phone2 = await phone2Ctx.newPage();
    const display = await displayCtx.newPage();

    try {
      // Pair all three devices independently
      await pairControllerPage(phone1, server, 'Phone 1');
      const phone2Id = await pairControllerPage(phone2, server, 'Phone 2');
      await pairDisplayPage(display, server, 'Kitchen Mac Display');

      // Enable 15-minute presentation session on Display after confirming Test Card A
      await display.getByTestId('setup-toggle-btn').click();
      await display.getByTestId('test-label-a').click();
      await display.getByTestId('show-test-card-btn').click();
      await expect(display.getByTestId('display-test-card')).toBeVisible();
      await display.getByTestId('enable-session-btn').click();
      await expect(display.getByTestId('display-blank-screen')).toBeVisible();

      // Both phones immediately see "Mac window ready"
      await expect(phone1.getByTestId('display-status-badge')).toContainText('Mac window ready');
      await expect(phone2.getByTestId('display-status-badge')).toContainText('Mac window ready');

      // Phone 1 runs the core Goal Capsule flow: "Add coffee to groceries and show the list"
      await phone1
        .getByTestId('turn-text-input')
        .fill('Add coffee to groceries and show the list');
      await phone1.getByTestId('turn-text-submit').click();

      // Coffee appears on Phone 1, live-syncs to Phone 2, and renders on Mac Display
      await expect(phone1.getByTestId('groceries-open-list')).toContainText('Coffee');
      await expect(phone2.getByTestId('groceries-open-list')).toContainText('Coffee');
      await expect(display.getByTestId('display-groceries-card')).toBeVisible();
      await expect(display.getByTestId('display-groceries-list')).toContainText('Coffee');

      // Phone 2 checks off Coffee -> live-syncs to Phone 1 AND disappears from Display
      await phone2.getByTestId('grocery-check-btn').first().click();
      await expect(phone2.getByTestId('groceries-completed-list')).toContainText('Coffee');
      await expect(phone1.getByTestId('groceries-completed-list')).toContainText('Coffee');
      await expect(display.getByTestId('display-groceries-empty')).toBeVisible();

      // Phone 2 restores Coffee -> returns to open list on Phone 1, Phone 2, and Display
      await phone2.getByTestId('grocery-restore-btn').first().click();
      await expect(phone1.getByTestId('groceries-open-list')).toContainText('Coffee');
      await expect(phone2.getByTestId('groceries-open-list')).toContainText('Coffee');
      await expect(display.getByTestId('display-groceries-list')).toContainText('Coffee');

      // Phone 1 adds Eggs directly, then clicks Undo -> Eggs reverses across all devices
      await phone1.getByTestId('grocery-name-input').fill('Eggs');
      await phone1.getByTestId('grocery-add-btn').click();
      await expect(phone2.getByTestId('groceries-open-list')).toContainText('Eggs');
      await expect(display.getByTestId('display-groceries-list')).toContainText('Eggs');

      await expect(phone1.getByTestId('undo-btn')).toBeVisible();
      await phone1.getByTestId('undo-btn').click();
      await expect(phone1.getByTestId('groceries-open-list')).not.toContainText('Eggs');
      await expect(phone2.getByTestId('groceries-open-list')).not.toContainText('Eggs');
      await expect(display.getByTestId('display-groceries-list')).not.toContainText('Eggs');

      // Phone 1 dismisses display -> Display blanks immediately
      await phone1.getByTestId('dismiss-display-btn').click();
      await expect(display.getByTestId('display-blank-screen')).toBeVisible();

      // Phone 1 creates a household reminder -> syncs to Phone 2 -> Phone 2 cancels it
      await phone1.getByTestId('reminder-title-input').fill('Take out recycling');
      await phone1.getByTestId('reminder-datetime-input').fill('2027-06-15T08:30');
      await phone1.getByTestId('reminder-create-btn').click();

      await expect(phone1.getByTestId('reminders-active-list')).toContainText(
        'Take out recycling',
      );
      await expect(phone2.getByTestId('reminders-active-list')).toContainText(
        'Take out recycling',
      );

      await phone2.getByTestId('reminder-cancel-btn').first().click();
      await expect(phone1.getByTestId('reminders-empty')).toBeVisible();
      await expect(phone2.getByTestId('reminders-empty')).toBeVisible();

      // Admin revokes Phone 2 via CLI -> Phone 2 is kicked back to pairing screen and denied writes
      await server.revokeDevice(phone2Id);

      await expect(phone2.getByTestId('control-pair-screen')).toBeVisible({ timeout: 5_000 });
      await expect(phone2.getByTestId('revoked-notice')).toBeVisible();

      // Confirm Phone 2 can no longer issue commands with its revoked cookie
      const revokedStatus = await phone2.evaluate(async () => {
        const res = await fetch('/api/commands', {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            request_id: 'revoked-attempt-1',
            operation: 'groceries.add',
            args: { name: 'Unauthorized Soda' },
          }),
        });
        return res.status;
      });
      expect(revokedStatus).toBe(401);

      // Phone 1 remains active and unaffected
      await phone1.getByTestId('grocery-name-input').fill('Apples');
      await phone1.getByTestId('grocery-add-btn').click();
      await expect(phone1.getByTestId('groceries-open-list')).toContainText('Apples');
      await expect(phone1.getByTestId('groceries-open-list')).not.toContainText(
        'Unauthorized Soda',
      );
    } finally {
      await phone1Ctx.close();
      await phone2Ctx.close();
      await displayCtx.close();
    }
  });
});
