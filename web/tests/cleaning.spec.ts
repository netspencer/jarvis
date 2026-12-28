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

test('3D follows readings, preserves replay across views, and dispatches only confirmed taps', async ({page}) => {
  const server = await DisposableJarvisServer.start();
  try {
    await page.setViewportSize({width:390,height:844});
    await pairControllerPage(page, server, 'Map phone');
    await page.route('**/api/auth/status', async route => {
      const response = await route.fetch();
      await route.fulfill({response, json:{...await response.json(),vacuum_enabled:true,vacuum_control:false}});
    });
    let docked = true;
    const revision = 'ab12';
    const points = Array.from({length:100}, (_,i) => [i,40,i !== 0 && i !== 50]);
    await page.route('**/api/vacuum', route => route.fulfill({json:{
      state:docked ? 'docked' : 'cleaning', observed_at:docked ? 1000 : 1002, battery:85,
      tracking:{revision, robot:docked ? null : [72,42], dock:[8,28], points}
    }}));
    await page.route('**/api/vacuum/rooms', route => route.fulfill({json:{
      revision, has_model:true, viewBox:'0 0 100 100', rooms:[
        {id:1,name:'Study',path:'M0 0H50V100H0Z'},
        {id:2,name:'Room 2',path:'M50 0H100V100H50Z'}
      ]
    }}));
    await page.route('**/api/vacuum/history', route => route.fulfill({json:[
      {revision,saved_at:800,points}, {revision:'dead',saved_at:500,points}
    ]}));
    // Minimal self-contained glTF in place of a private household asset.
    const fixture = {asset:{version:'2.0'},scene:0,scenes:[{nodes:[0]}],
      nodes:[{extras:{roomNames:{'2':'Den'}}}]};
    await page.route('**/api/vacuum/model/*', route => route.fulfill({json:fixture}));
    const sent: unknown[] = [];
    await page.route('**/api/commands', route => {
      sent.push(route.request().postDataJSON().args);
      return route.fulfill({json:{message:'Accepted',status:'accepted_unconfirmed_state'}});
    });
    await page.reload();
    const panel = page.getByTestId('cleaning-section');
    const marker = page.getByTestId('vacuum-position');
    const stage = panel.locator('.dimensional');
    await expect(stage).toBeVisible();
    await expect(marker).toHaveAttribute('transform','translate(8 28)');
    await expect(panel.getByLabel('Route history').locator('option')).toHaveCount(2);
    await panel.getByLabel('Route history').selectOption('800');
    await panel.getByText('Pause replay').click();
    await panel.getByLabel('Route point').fill('52');
    await panel.getByText('Flat map').click();
    await expect(marker).toHaveAttribute('transform','translate(52 40)');
    await expect(page.getByTestId('vacuum-trail')).toHaveAttribute('d',/L49 40 M50 40 L51 40/);
    await expect(panel.getByText('Viewing replay')).toBeDisabled();
    await panel.getByText('3D',{exact:true}).click();
    await expect(marker).toHaveAttribute('transform','translate(52 40)');
    await panel.getByText('Back to live').click();
    await expect(marker).toHaveAttribute('transform','translate(8 28)');
    const point = async () => {
      const rect = (await page.getByTestId('room-path-2').boundingBox())!;
      return {x:rect.x+rect.width/2,y:rect.y+rect.height/2};
    };
    const from = await point();
    await page.mouse.move(from.x,from.y);
    await page.mouse.down();
    await page.mouse.move(from.x-45,from.y+10,{steps:4});
    await page.mouse.up();
    await expect(panel.getByText('Select a room')).toBeDisabled();
    await expect.poll(point).not.toEqual(from);
    const to = await point();
    await page.mouse.click(to.x,to.y);
    await expect(panel.getByText('Clean Den')).toBeEnabled();
    await panel.getByText('Flat map').click();
    await expect(panel.getByText('Clean Den')).toBeEnabled();
    await panel.getByText('3D',{exact:true}).click();
    expect(sent).toEqual([]);
    await panel.getByText('Clean Den').click();
    await expect(panel.getByText('Waiting for vacuum')).toBeDisabled();
    expect(sent).toEqual([{revision,room_id:2}]);
    docked = false;
    await expect(marker).toHaveAttribute('transform','translate(72 42)');
    await expect(panel.getByRole('heading')).toHaveText('Cleaning · Den');
    await expect(panel.getByText('Den',{exact:false}).last()).toBeDisabled();
    await panel.getByLabel('Trail',{exact:true}).uncheck();
    await expect(page.getByTestId('vacuum-trail')).toHaveCount(0);
  } finally {
    await server.stop();
  }
});
