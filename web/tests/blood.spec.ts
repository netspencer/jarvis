import { expect } from '@playwright/test';
import { test, pairControllerPage } from './helpers/server';
import { MOCK_MEDIA_INIT_SCRIPT } from './helpers/mockMedia';

test('Blood display pairs, acknowledges grocery updates and blanks on dismiss and reload', async ({ browser, house: server }) => {
  const control = await browser.newPage();
  const tv = await browser.newPage();
  try {
    await pairControllerPage(control, server, 'Test controller');
    const issued = server.cli('display-code','Test display');
    await tv.goto(server.display);
    await tv.getByLabel('Pairing code').fill(issued);
    await tv.getByRole('button', {name: 'Pair'}).click();
    await tv.getByText('Display settings').click();
    await tv.getByText('Test A').click();
    await tv.getByText(/Confirm · Enable/).click();
    await expect(control.locator('#display')).toContainText('Mac window ready');
    await control.getByLabel('Grocery item').fill('Coffee');
    await control.getByText('Add',{exact:true}).click();
    await expect(control.locator('#groceries')).toContainText('Coffee');
    await control.getByText('Show groceries').click();
    await expect(tv.getByText('Coffee')).toBeVisible();
    await expect(control.getByText('Dismiss',{exact:true})).toBeEnabled();
    await control.getByLabel('Grocery item').fill('Tea');
    await control.getByText('Add',{exact:true}).click();
    await expect(tv.getByText('Tea')).toBeVisible();
    await control.getByText('Dismiss',{exact:true}).click();
    await expect(tv.getByText('Coffee')).toHaveCount(0);
    await control.getByText('Show groceries').click();
    await expect(tv.getByText('Coffee')).toBeVisible();
    await tv.reload();
    await expect(tv.getByText('Display settings')).toBeAttached();
    await expect(tv.getByText('Coffee')).toHaveCount(0);
  } finally {
    await control.close();
    await tv.close();
  }
});

test('Blood controller separates selection, dispatch, live position, and replay', async ({ page, house }) => {
  const commands: unknown[] = [];
  const points = [[5,5,false],[8,6,true],[72,50,false],[75,50,true]];
  const layout = { revision:'abc', has_model:true, viewBox:'0 0 100 100', rooms:[
    {id: 3, name:'Office', path:'M0 0H50V100H0Z'}, {id:4, name:'Hall', path:'M50 0H100V100H50Z'},
  ]};
  let state = 'docked';
  await page.route(house.home + '/api/**', async route => {
    const name = new URL(route.request().url()).pathname.slice(1);
    if (name === 'api/commands') {
      commands.push(route.request().postDataJSON());
      state = 'cleaning';
      return route.fulfill({json:{operation:'vacuum.clean_room', status:'accepted_unconfirmed_state'}});
    }
    const replies: Record<string, unknown> = {
      'api/auth/status': {authenticated:true, vacuum_enabled:true},
      'api/connections': {calendar:null,home:null},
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
  await page.goto(house.home);
  await expect(page.locator('#robot')).toHaveAttribute('data-xy','5 5');
  await expect(page.locator('#stage.space')).toBeVisible();
  await expect(page.locator('#location')).toContainText('Office');
  await expect(page.locator('#labels [data-pin="3"] text')).toHaveText('3');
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
  await expect(page.locator('#location')).toContainText('Den');
  await expect(page.locator('#route path')).toHaveAttribute('d','M5 5L8 6M72 50L75 50');
  expect(commands).toEqual([{request_id:expect.any(String), operation:'vacuum.clean_room', args:{room_id:3,revision:'abc'}}]);
  await page.getByLabel('Ask Jarvis').fill('Test');
  await page.getByText('Send', {exact:true}).click();
  await expect(page.locator('#answer')).toHaveText('Test response');
  await page.getByText('Enable voice controls').click();
  await expect(page.getByText(/Record ·/)).toBeEnabled();
});

test('Blood controller pairs and sends only confirmed recordings to the fake speech provider', async ({ page, house: server }) => {
  await page.addInitScript(MOCK_MEDIA_INIT_SCRIPT);
  let uploads = 0;
  page.on('request', req => { if (req.url() === server.home + '/api/turns') uploads++; });
  await pairControllerPage(page,server,'Voice test');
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
  await expect(page.locator('#groceries')).toContainText(/\bmilk\b/i);
  await expect(page.getByText('Play reply')).toHaveCount(0); // No cloud TTS in test mode.
  expect(uploads).toBe(1);
  await page.getByText('Sign out').click();
  await expect(page.getByText('Pair device')).toBeVisible();
});

test('two controllers synchronize and a revoked controller loses access', async ({browser,house}) => {
  const first=await browser.newPage();
  const second=await browser.newPage();
  try {
    await pairControllerPage(first,house,'First');
    await pairControllerPage(second,house,'Second');
    await first.getByLabel('Grocery item').fill('Apples');
    await first.getByText('Add',{exact:true}).click();
    const item=second.locator('#groceries button').filter({hasText:'Apples'});
    await expect(item).toHaveAttribute('data-act','check');
    await item.click();
    await expect(first.locator('#groceries button').filter({hasText:'Apples'})).toHaveAttribute('data-act','uncheck');
    const id=(await (await second.request.get(house.home+'/api/auth/status')).json()).device_id;
    house.cli('revoke',id);
    await expect(second.getByLabel('Pairing code')).toBeVisible();
    await expect(second.getByText('Apples',{exact:false})).toHaveCount(0);
    expect((await first.request.get(house.home+'/api/snapshot')).status()).toBe(200);
  } finally {
    await first.close();
    await second.close();
  }
});

test('a lost display acknowledgement blanks the card without retrying the action', async ({page,browser,house}) => {
  await pairControllerPage(page,house,'Kitchen');
  const tv=await browser.newPage();
  try {
    await tv.goto(house.display);
    await tv.getByLabel('Pairing code').fill(house.cli('display-code','TV'));
    await tv.getByRole('button',{name:'Pair'}).click();
    await tv.getByText('Display settings').click();
    await tv.getByText('Test B').click();
    await tv.getByText(/Confirm · Enable/).click();
    await expect(page.getByText('Show groceries')).toBeEnabled();
    let dropped=0;
    await tv.route('**/api/display/poll',route=>{
      if (route.request().postDataJSON()?.type==='render_ack') {
        dropped++;
        return route.abort();
      }
      return route.continue();
    });
    await page.getByText('Show groceries').click();
    await expect.poll(()=>dropped).toBe(1);
    await expect(tv.getByText('All caught up')).toHaveCount(0);
    await expect.poll(async ()=>(await (await page.request.get(house.home+'/api/snapshot')).json()).display.active_card).toBe('blank');
    expect(dropped).toBe(1);
  } finally {
    await tv.close();
  }
});

test('Home Assistant controls send only the selected action', async ({page,house})=>{
  const sent:unknown[]=[];
  await page.route('**/api/auth/status',route=>route.fulfill({json:{authenticated:true,vacuum_enabled:true,vacuum_control:true}}));
  await page.route('**/api/connections',route=>route.fulfill({json:{calendar:null,home:null}}));
  await page.route('**/api/snapshot',route=>route.fulfill({json:{groceries:[],reminders:[]}}));
  await page.route('**/api/vacuum',route=>route.fulfill({json:{state:'cleaning',battery:65}}));
  await page.route('**/api/commands',route=>{
    sent.push(route.request().postDataJSON());
    return route.fulfill({json:{operation:'vacuum.command',status:'accepted_unconfirmed_state'}});
  });
  await page.goto(house.home);
  await page.getByRole('button',{name:'Pause',exact:true}).click();
  await expect.poll(()=>sent).toEqual([{request_id:expect.any(String),operation:'vacuum.command',args:{action:'pause'}}]);
});
