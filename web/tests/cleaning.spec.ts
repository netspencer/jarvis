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

test('reported location and interrupted trace stay distinct from the requested room', async ({ page }) => {
  const server = await DisposableJarvisServer.start();
  try {
    await pairControllerPage(page, server, 'Tracking phone');
    await page.route('**/api/auth/status', async route => {
      const response = await route.fetch();
      await route.fulfill({ json: { ...await response.json(), vacuum_enabled: true, vacuum_control: false } });
    });
    await page.route('**/api/vacuum', route => route.fulfill({ json: {
      state: 'cleaning', battery: 91, observed_at: 10000, tracking: {
        revision: 'abc', robot: [75,50], dock: [5,5],
        points: [[5,5,false],[8,6,true],[72,50,false],[75,50,true]]
      }
    } }));
    await page.route('**/api/vacuum/rooms', route => route.fulfill({ json: {
      revision: 'abc', viewBox: '0 0 100 100',
      last_request: {room_id: 3, requested_at: new Date(9900000).toISOString()},
      rooms: [{id: 3, name: 'Office', path: 'M0 0H50V100H0Z'}, {id: 4,name: 'Hall',path: 'M50 0H100V100H50Z'}]
    } }));
    await page.reload();
    await expect(page.getByRole('heading', {name:'Cleaning · Hall'})).toBeVisible();
    await expect(page.getByTestId('vacuum-trail')).toHaveAttribute('d', 'M5 5 L8 6 M72 50 L75 50');
    await expect(page.getByTestId('vacuum-position')).toHaveAttribute('transform','translate(75 50)');
    await page.getByRole('button', {name:'Replay'}).click();
    await expect(page.getByRole('button', {name:'Replay', exact:true})).toBeVisible();
  } finally {
    await server.stop();
  }
});

test('room selection previews the right name and sends one explicit clean', async ({ page }) => {
  const server = await DisposableJarvisServer.start();
  try {
    await page.setViewportSize({ width: 390, height: 844 });
    await pairControllerPage(page, server, 'Room phone');
    await page.route('**/api/auth/status', async route => {
      const response = await route.fetch();
      await route.fulfill({ json: { ...await response.json(), vacuum_enabled: true, vacuum_control: false } });
    });
    await page.route('**/api/vacuum', route => route.fulfill({ json: { state: 'docked', battery: 99 } }));
    await page.route('**/api/vacuum/rooms', route => route.fulfill({ json: {
      revision: 'abc', viewBox: '0 0 100 100', rooms: [
        {id: 7, name: 'Room 7', path: 'M0 0H50V100H0Z'},
        {id: 4, name: 'Kitchen', path: 'M50 0H100V100H50Z'},
      ]
    } }));
    const sent: unknown[] = [];
    await page.route('**/api/commands', async route => {
      const { operation, args } = route.request().postDataJSON();
      sent.push({operation, args});
      await route.fulfill({ json: { operation, message: 'Accepted', status: 'accepted_unconfirmed_state' } });
    });
    await page.reload();
    await page.getByTestId('room-path-4').click();
    const button = page.getByRole('button', { name: 'Clean Kitchen' });
    await expect(button).toBeEnabled();
    expect(sent).toEqual([]);
    await button.click();
    await expect(page.getByText('Waiting for vacuum')).toBeDisabled();
    expect(sent).toEqual([{operation: 'vacuum.clean_room', args: { room_id: 4, revision: 'abc' }}]);
  } finally {
    await server.stop();
  }
});
