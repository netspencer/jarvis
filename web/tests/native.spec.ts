import { expect, test } from '@playwright/test';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { MOCK_MEDIA_INIT_SCRIPT } from './helpers/mockMedia';

const blood = fileURLToPath(new URL('../../blood/', import.meta.url));
const binary = path.join(blood,'bin/jarvis');
test.skip(!fs.existsSync(binary),'Run blood/build.sh first');

test('standalone Blood services pair, persist, synchronize, revoke and reject cross-role traffic', async ({ browser }) => {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'jarvis-blood-')));
  const cwd=dir; // The deployed binary must work without the repository or web assets.
  // Deliberately exclude all real provider credentials and device configuration.
  const env = { PATH: process.env.PATH, JARVIS_DB:path.join(dir,'home.sqlite'), TZ:'America/Los_Angeles', JARVIS_PROFILE:'test' };
  const start = async (name:string, port:number) => {
    const child=spawn(binary,[name],{cwd,env:{...env,JARVIS_PORT:String(port)}});
    children.push(child);
    await new Promise<void>((resolve,reject)=>{
      child.once('exit', () => reject(Error('Blood listener exited before startup')));
      child.stdout.once('data', data => String(data).includes('http://') ? resolve() : reject(Error('Database unavailable')));
    });
    return 'http://127.0.0.1:'+port;
  };
  const cli = (...args:string[]) => execFileSync(binary,args,{cwd,env,encoding:'utf8'}).trim();
  const children:ChildProcess[]=[];
  const client=await browser.newPage();
  const tv=await browser.newPage();
  client.setDefaultTimeout(6500);
  tv.setDefaultTimeout(6500);
  try {
    const home=await start('serve',19891);
    const display=await start('display',19892);
    const api=client.request;
    expect((await api.get(home+'/api/snapshot')).status()).toBe(401);
    expect((await api.get(display+'/api/snapshot')).status()).toBe(404);
    expect((await api.post(home+'/api/commands',{headers:{origin:display},data:{}})).status()).toBe(403);
    const code=cli('pair','Test');
    await client.addInitScript(MOCK_MEDIA_INIT_SCRIPT);
    await client.goto(home);
    await client.getByLabel('Pairing code').fill(code);
    await client.getByText('Pair device').click();
    await client.getByLabel('Grocery item').fill('Cereal');
    await client.getByText('Add',{exact:true}).click();
    await expect(client.locator('#groceries')).toContainText('Cereal');
    await client.reload();
    await expect(client.locator('#groceries')).toContainText('Cereal');
    expect((await api.post(home+'/api/auth/pair',{headers:{origin:home},data:{code}})).status()).toBe(401);
    await tv.goto(display);
    await tv.getByLabel('Pairing code').fill(cli('display-code','Screen'));
    await tv.getByRole('button',{name:'Pair'}).click();
    await tv.getByText('Display settings').click();
    await tv.getByText('Test A').click();
    await tv.getByText(/Confirm · Enable/).click();
    await expect(client.getByText('Show groceries')).toBeEnabled();
    await client.getByText('Show groceries').click();
    await expect(tv.getByText('Cereal')).toBeVisible();
    await expect.poll(async () => (await (await api.get(home+'/api/snapshot')).json()).display.active_card).toBe('groceries');
    await client.getByText('Dismiss',{exact:true}).click();
    await expect(tv.getByText('Cereal')).toHaveCount(0);
    const backup=path.join(dir,'backup.sqlite');
    const restored=path.join(dir,'restored.sqlite');
    expect(cli('backup',backup)).toContain('Backup ready');
    expect(cli('backup',backup)).toContain('Backup failed');
    const recover=(...args:string[]) => execFileSync(binary,args,{cwd,env:{...env,JARVIS_DB:restored},encoding:'utf8'});
    expect(recover('restore',backup)).toContain('Restored offline copy');
    expect(recover('verify')).toContain('Integrity OK');
    const devices=JSON.parse(recover('devices'));
    expect(devices).toHaveLength(2);
    expect(devices.every((d:{revoked:string|null})=>!!d.revoked)).toBeTruthy();
    await client.getByLabel('Ask Jarvis').fill('Add fruit to groceries');
    await client.getByText('Send',{exact:true}).click();
    await expect(client.locator('#groceries')).toContainText('fruit');
    await client.getByText('Enable voice controls').click();
    await client.getByText(/Record ·/).click();
    await client.getByText('Send recording').click();
    await expect(client.locator('#answer')).toContainText(/milk/i);
    await expect(client.locator('#groceries')).toContainText(/milk/i);
    const turn='00000000-0000-4000-8000-000000000001';
    const headers={origin:home};
    const create=await api.post(home+'/api/turns',{headers,data:{turn_id:turn,text:'add rice to groceries'}});
    expect((await create.json()).status).toBe('pending');
    await api.post(home+'/api/turns/'+turn+'/stop',{headers,data:{}});
    const delayed=await api.post(home+'/api/turns/'+turn+'/continue',{headers,data:{}});
    expect((await delayed.json()).status).toBe('canceled');
    expect(JSON.stringify(await (await api.get(home+'/api/snapshot')).json())).not.toContain('rice');
    const id=(await (await api.get(home+'/api/auth/status')).json()).device_id;
    expect(cli('revoke',id)).toContain('true');
    expect((await api.get(home+'/api/snapshot')).status()).toBe(401);
  } finally {
    await client.close();
    await tv.close();
    for (const child of children) child.kill();
    fs.rmSync(dir,{recursive:true,force:true});
  }
});
