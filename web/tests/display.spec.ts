import { expect, test } from '@playwright/test';
import {
  DisposableJarvisServer,
  pairControllerPage,
  pairDisplayPage,
} from './helpers/server';

test.describe('U3: Mac Presentation Display Lifecycle & Self-Blanking', () => {
  let server: DisposableJarvisServer;

  test.beforeEach(async () => {
    server = await DisposableJarvisServer.start();
  });

  test.afterEach(async () => {
    await server.stop();
  });

  test('blank by default, test card -> 15-min session, live grocery sync, dismiss, and reload stays blank', async ({
    browser,
  }) => {
    const controlCtx = await browser.newContext();
    const displayCtx = await browser.newContext();
    const controlPage = await controlCtx.newPage();
    const displayPage = await displayCtx.newPage();

    try {
      await pairControllerPage(controlPage, server, 'Kitchen Phone');
      await pairDisplayPage(displayPage, server, 'Living Room Mac');

      // Display starts strictly blank and controller reports "Set up AirPlay"
      await expect(displayPage.getByTestId('display-blank-screen')).toBeVisible();
      await expect(displayPage.getByTestId('display-app')).toHaveAttribute('data-card', 'blank');
      await expect(controlPage.getByTestId('display-status-badge')).toContainText(
        'Set up AirPlay',
      );

      // Step 1-2: Open local setup drawer, select TV A, show harmless test card
      await displayPage.getByTestId('setup-toggle-btn').click();
      await expect(displayPage.getByTestId('setup-panel')).toBeVisible();
      await displayPage.getByTestId('test-label-a').click();
      await displayPage.getByTestId('show-test-card-btn').click();

      await expect(displayPage.getByTestId('display-test-card')).toBeVisible();
      await expect(displayPage.getByTestId('test-card-label')).toHaveText('A');

      // Verify the test card clock updates live
      const firstClock = await displayPage.getByTestId('test-card-clock').textContent();
      await expect
        .poll(async () => displayPage.getByTestId('test-card-clock').textContent(), {
          timeout: 3_000,
        })
        .not.toBe(firstClock);

      // Step 3: Confirm test card and enable 15-minute presentation session
      await displayPage.getByTestId('enable-session-btn').click();
      await expect(displayPage.getByTestId('display-blank-screen')).toBeVisible();
      await expect(displayPage.getByTestId('display-app')).toHaveAttribute(
        'data-session-active',
        'true',
      );

      // Controller receives live display status update
      await expect(controlPage.getByTestId('display-status-badge')).toContainText(
        'Mac window ready',
      );

      // Add Coffee on controller and show on TV
      await controlPage.getByTestId('grocery-name-input').fill('Coffee');
      await controlPage.getByTestId('grocery-qty-input').fill('1 bag');
      await controlPage.getByTestId('grocery-add-btn').click();
      await expect(controlPage.getByTestId('groceries-open-list')).toContainText('Coffee');

      await controlPage.getByTestId('show-display-btn').click();

      // Display renders approved grocery item and confirms render_ack handshake
      const displayCard = displayPage.getByTestId('display-groceries-card');
      await expect(displayCard).toBeVisible();
      await expect(displayCard).toHaveAttribute('data-ack-confirmed', 'true');
      await expect(displayPage.getByTestId('display-groceries-list')).toContainText('Coffee');
      await expect(displayPage.getByTestId('display-groceries-list')).toContainText('1 bag');

      // Trust check: no private transcripts or credentials appear on the display surface
      const displayText = await displayCard.innerText();
      expect(displayText).not.toContain('Heard:');
      expect(displayText).not.toContain('jarvis_display_session');

      // Check off Coffee on controller -> disappears immediately from display open list
      await controlPage.getByTestId('grocery-check-btn').first().click();
      await expect(controlPage.getByTestId('groceries-completed-list')).toContainText('Coffee');
      await expect(displayPage.getByTestId('display-groceries-empty')).toBeVisible();
      await expect(displayPage.getByTestId('display-groceries-list')).toHaveCount(0);

      // Dismiss from controller -> display blanks immediately
      await controlPage.getByTestId('dismiss-display-btn').click();
      await expect(displayPage.getByTestId('display-blank-screen')).toBeVisible();

      // Show again briefly, then reload display -> must stay blank & end session
      await controlPage.getByTestId('show-display-btn').click();
      await expect(displayPage.getByTestId('display-groceries-card')).toBeVisible();

      await displayPage.reload();
      await expect(displayPage.getByTestId('display-app')).toBeVisible();
      await expect(displayPage.getByTestId('display-blank-screen')).toBeVisible();
      await expect(displayPage.getByTestId('display-groceries-card')).toHaveCount(0);
      await expect(controlPage.getByTestId('display-status-badge')).toContainText(
        'Set up AirPlay',
      );
    } finally {
      await controlCtx.close();
      await displayCtx.close();
    }
  });

  test('ack-drop causes client self-blanking after deadline and controller reports unconfirmed', async ({
    browser,
  }) => {
    const controlCtx = await browser.newContext();
    const displayCtx = await browser.newContext();
    const controlPage = await controlCtx.newPage();
    const displayPage = await displayCtx.newPage();

    let dropRenderAckAndBlank = false;

    // Intercept display WebSocket so we can drop render_ack (and server blank) on demand
    // to prove BOTH server unconfirmed reporting AND client-side deadline self-blanking.
    await displayPage.routeWebSocket(/\/ws$/, (ws) => {
      const serverWs = ws.connectToServer();
      ws.onMessage((msg) => {
        if (dropRenderAckAndBlank && typeof msg === 'string') {
          try {
            const parsed = JSON.parse(msg) as { type?: string };
            if (parsed.type === 'render_ack') {
              return;
            }
          } catch {
            // Forward non-JSON frames unchanged.
          }
        }
        serverWs.send(msg);
      });
      serverWs.onMessage((msg) => {
        if (dropRenderAckAndBlank && typeof msg === 'string') {
          try {
            const parsed = JSON.parse(msg) as { type?: string };
            if (parsed.type === 'blank') {
              return;
            }
          } catch {
            // Forward non-JSON frames unchanged.
          }
        }
        ws.send(msg);
      });
    });

    try {
      await pairControllerPage(controlPage, server, 'Phone A');
      await pairDisplayPage(displayPage, server, 'Mac Display');

      // Enable 15-min presentation session
      await displayPage.getByTestId('setup-toggle-btn').click();
      await displayPage.getByTestId('show-test-card-btn').click();
      await displayPage.getByTestId('enable-session-btn').click();
      await expect(controlPage.getByTestId('display-status-badge')).toContainText(
        'Mac window ready',
      );

      // Add Tea to groceries
      await controlPage.getByTestId('grocery-name-input').fill('Tea');
      await controlPage.getByTestId('grocery-add-btn').click();
      await expect(controlPage.getByTestId('groceries-open-list')).toContainText('Tea');

      // Drop render_ack & server blank, then click Show on TV
      dropRenderAckAndBlank = true;
      await controlPage.getByTestId('show-display-btn').click();

      // Display briefly renders Tea while awaiting ack_confirmed, then self-blanks after 3s deadline
      await expect(displayPage.getByTestId('display-groceries-card')).toBeVisible();
      await expect(displayPage.getByTestId('display-blank-screen')).toBeVisible({
        timeout: 6_000,
      });

      // Controller reports that presentation could not be confirmed, while Tea stays saved
      await expect(controlPage.getByTestId('receipt-message')).toContainText(
        /confirm|unconfirmed/i,
        { timeout: 6_000 },
      );
      await expect(controlPage.getByTestId('groceries-open-list')).toContainText('Tea');
    } finally {
      await controlCtx.close();
      await displayCtx.close();
    }
  });
});
