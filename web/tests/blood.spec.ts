import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { DisposableJarvisServer, pairControllerPage } from './helpers/server';
import { MOCK_MEDIA_INIT_SCRIPT } from './helpers/mockMedia';

const assets = fileURLToPath(new URL('../../blood/public/', import.meta.url));
test.skip(!fs.existsSync(path.join(assets, 'app.wasm')), 'Run blood/build.sh first');

test('Blood display pairs, acknowledges grocery updates and blanks on dismiss and reload', async ({ browser }) => {
  const server = await DisposableJarvisServer.start();
  const control = await browser.newPage();
  const tv = await browser.newPage();
  try {
    await pairControllerPage(control, server, 'Test controller');
    const issued = await server.issueDisplayCode('Test display');
    await tv.goto(server.displayUrl + '/assets/jarvis-tv.html');
    await tv.getByLabel('Pairing code').fill(issued.code);
    await tv.getByRole('button', {name: 'Pair'}).click();
    await tv.getByText('Display settings').click();
    await tv.getByText('Test A').click();
    await tv.getByText(/Confirm · Enable/).click();
    await expect(control.getByTestId('display-status-badge')).toContainText('Mac window ready');
    await control.getByTestId('grocery-name-input').fill('Coffee');
    await control.getByTestId('grocery-add-btn').click();
    await expect(control.getByTestId('groceries-open-list')).toContainText('Coffee');
    await control.getByTestId('show-display-btn').click();
    await expect(tv.getByText('Coffee')).toBeVisible();
    await expect(control.getByTestId('dismiss-display-btn')).toBeEnabled();
    await control.getByTestId('grocery-name-input').fill('Tea');
    await control.getByTestId('grocery-add-btn').click();
    await expect(tv.getByText('Tea')).toBeVisible();
    await control.getByTestId('dismiss-display-btn').click();
    await expect(tv.getByText('Coffee')).toHaveCount(0);
    await control.getByTestId('show-display-btn').click();
    await expect(tv.getByText('Coffee')).toBeVisible();
    await tv.reload();
    await expect(tv.getByText('Display settings')).toBeAttached();
    await expect(tv.getByText('Coffee')).toHaveCount(0);
  } finally {
    await control.close();
    await tv.close();
    await server.stop();
  }
});

test('Blood controller separates selection, dispatch, live position, and replay', async ({ page }) => {
  const commands: unknown[] = [];
  const points = [[5,5,false],[8,6,true],[72,50,false],[75,50,true]];
  const layout = { revision:'abc', has_model:true, viewBox:'0 0 100 100', rooms:[
    {id: 3, name:'Office', path:'M0 0H50V100H0Z'}, {id:4, name:'Hall', path:'M50 0H100V100H50Z'},
  ]};
  let state = 'docked';
  await page.route('**/*', async route => {
    const url = new URL(route.request().url());
    const name = url.pathname.slice(1) || 'index.html';
    if (['index.html', 'app.wasm', 'host.js', 'style.css'].includes(name)) {
      return route.fulfill({path:path.join(assets, name)});
    }
    if (name === 'api/commands') {
      commands.push(route.request().postDataJSON());
      state = 'cleaning';
      return route.fulfill({json:{operation:'vacuum.clean_room', status:'accepted_unconfirmed_state'}});
    }
    const replies: Record<string, unknown> = {
      'api/auth/status': {authenticated:true, vacuum_enabled:true},
      'api/vacuum/rooms': layout,
      'api/vacuum/model/abc': {asset:{version:'2.0'},scene:0,scenes:[{nodes:[0]}],
        nodes:[{extras:{roomNames:{'4':'Den'}}}]},
      'api/vacuum/history': [{revision:'abc', saved_at:1000, points}],
      'api/vacuum': {state, battery:80, tracking:{revision:'abc', dock:[5,5],
        ...(state === 'cleaning' ? {robot:[75,50], points} : {})}},
      'api/snapshot': {groceries:[{name:'<img src=x>', id:'1'}]},
      'api/turns': {turn_id:route.request().postDataJSON()?.turn_id, response_text:'Test response'},
    };
    return route.fulfill({json:replies[name] ?? {}});
  });
  await page.goto('http://127.0.0.1:19001/');
  await expect(page.locator('#robot')).toHaveAttribute('data-xy','5 5');
  await expect(page.locator('#stage.space')).toBeVisible();
  await expect(page.locator('#choices')).toContainText('Den');
  await expect(page.locator('#groceries img')).toHaveCount(0);
  await expect(page.locator('#groceries')).toContainText('<img src=x>');
  await page.getByLabel('Route history').selectOption('1000');
  await expect(page.locator('#robot')).toHaveClass('replay');
  await page.getByText('Flat map').click();
  await expect(page.locator('#stage.space')).toHaveCount(0);
  await page.getByText('3D', {exact:true}).click();
  await expect(page.locator('#robot')).toHaveClass('replay');
  await expect(page.getByText('Viewing replay')).toBeDisabled();
  await page.getByText('Back to live').click();
  const room = await page.locator('[data-room="3"]').boundingBox();
  if (!room) throw Error('Missing room geometry');
  await page.mouse.click(room.x + room.width/2, room.y + room.height/2);
  expect(commands).toEqual([]);
  await page.getByText('Clean Office').click();
  await expect(page.locator('#robot')).toHaveAttribute('data-xy','75 50');
  await expect(page.locator('#route path')).toHaveAttribute('d','M5 5L8 6M72 50L75 50');
  expect(commands).toEqual([{request_id:expect.any(String), operation:'vacuum.clean_room', args:{room_id:3,revision:'abc'}}]);
  await page.getByLabel('Ask Jarvis').fill('Test');
  await page.getByText('Send', {exact:true}).click();
  await expect(page.locator('#answer')).toHaveText('Test response');
  await page.getByText('Enable voice controls').click();
  await expect(page.getByText(/Record ·/)).toBeEnabled();
});

test('Blood controller pairs and sends only confirmed recordings to the fake speech provider', async ({ page }) => {
  const server = await DisposableJarvisServer.start();
  try {
    await page.addInitScript(MOCK_MEDIA_INIT_SCRIPT);
    const issued = await server.issuePairCode('Voice test');
    for (const file of ['index.html', 'app.wasm', 'host.js', 'style.css']) {
      await page.route(server.controlUrl + '/' + file, route => route.fulfill({path:path.join(assets, file)}));
    }
    let uploads = 0;
    page.on('request', req => { if (req.url() === server.controlUrl + '/api/turns') uploads++; });
    await page.goto(server.controlUrl + '/index.html');
    await page.getByLabel('Pairing code').fill(issued.code);
    await page.getByText('Pair device').click();
    await page.getByLabel('Grocery item').fill('Coffee');
    await page.getByText('Add', {exact:true}).click();
    await expect(page.locator('#groceries')).toContainText('Coffee');
    await page.getByText('Undo', {exact:true}).click();
    await expect(page.locator('#groceries')).not.toContainText('Coffee');
    await page.getByLabel('Reminder', {exact:true}).fill('Laundry');
    const tomorrow = new Date(Date.now() + 86400000);
    await page.getByLabel('When').fill(tomorrow.toISOString().slice(0,10) + 'T13:00');
    await page.getByText('Set reminder').click();
    await expect(page.locator('#reminders')).toContainText('Laundry');
    await page.getByText('Cancel', {exact:true}).click();
    await expect(page.locator('#reminders')).not.toContainText('Laundry');
    await page.getByText('Enable voice controls').click();
    await page.getByText(/Record ·/).click();
    await page.getByText('Discard').click();
    expect(uploads).toBe(0);
    await page.getByText(/Record ·/).click();
    await page.getByText('Send recording').click();
    await expect(page.locator('#answer')).toContainText(/milk/i);
    await expect(page.locator('#groceries')).toContainText('Milk');
    await expect(page.getByText('Play reply')).toBeEnabled();
    expect(uploads).toBe(1);
    await page.getByText('Sign out').click();
    await expect(page.getByText('Pair device')).toBeVisible();
  } finally {
    await server.stop();
  }
});
