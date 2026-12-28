import { expect } from '@playwright/test';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { fileURLToPath } from 'node:url';
import { readFileSync } from 'node:fs';
import { test, pairControllerPage } from './helpers/server';

test('the native Mac publisher can claim, report and immediately stop sharing', async ({page,house})=>{
  const binary=house.dir+'/fixture';
  execFileSync('xcrun',['swiftc','-DJARVIS_TEST','-parse-as-library','Publisher.swift','tests/Fixture.swift','-o',binary],
    {cwd:fileURLToPath(new URL('../../apple/',import.meta.url))});
  await pairControllerPage(page,house,'Test browser');
  await page.getByRole('button',{name:'Connect Apple Home'}).click();
  const code=await page.getByLabel('Apple Home code').inputValue();
  const fixture=spawn(binary);
  const done=once(fixture,'exit');
  try {
    fixture.stdin.write(code+'\n');
    const [line]=await Promise.race([once(fixture.stdout,'data'),done]);
    expect(String(line).trim()).toBe('Published');
    await page.reload();
    await expect(page.locator('#feeds')).toContainText('Example fixture');
    fixture.stdin.end('\n');
    expect((await done)[0]).toBe(0);
    expect((await (await page.request.get(house.home+'/api/connections')).json()).home).toBeNull();
  } finally {
    if (fixture.exitCode===null && !fixture.signalCode) fixture.kill();
  }
});

test('a one-time publisher is isolated to one controller and survives neither unlink nor logout', async ({page,house,request,browser})=>{
  const url=house.home+'/api/connections';
  const api=page.request;
  const source=(path:string,key:string,kind:string,fields:object={},extra:Record<string,string>={})=>
    request.post(house.home+'/api/source/'+path,{
      headers:{Authorization:'Bearer '+key,...extra}, data:{kind,...fields}
    });
  const now=()=>Math.floor(Date.now()/1000);
  expect((await request.get(url)).status()).toBe(401);
  expect((await request.get(house.display+'/api/connections')).status()).toBe(404);
  await pairControllerPage(page,house,'One');
  const other=await browser.newPage();
  await pairControllerPage(other,house,'Two');
  expect((await api.post(url+'/link',{data:{kind:'calendar'}})).status()).toBe(403);
  await page.getByRole('button',{name:'Connect calendars'}).click();
  const code=await page.getByLabel('Agenda code').inputValue();
  expect(code).toHaveLength(64);
  expect((await source('claim',code,'calendar',{}, {Origin:house.home})).status()).toBe(403);
  expect((await source('claim',code,'home')).status()).toBe(401);
  const grant=await source('claim',code,'calendar');
  expect(grant.status()).toBe(200);
  const {token}=await grant.json();
  expect((await source('claim',code,'calendar')).status()).toBe(401);
  const event={name:'Test <em>trip</em>',calendar:'Example',day:'Friday',source:'a',uid:'b',
    start:now(),end:now()+60,instance:now(),allDay:true,notes:'private notes'};
  const agenda={items:[event],zone:'America/Los_Angeles',observed:now()};
  expect((await source('publish',token,'home',agenda)).status()).toBe(401);
  expect((await source('publish',token,'calendar',{...agenda,observed:now()-60})).status()).toBe(400);
  expect((await source('publish',token,'calendar',agenda)).status()).toBe(200);
  await page.reload();
  await expect(page.locator('#feeds')).toContainText(event.name);
  await expect(page.locator('#feeds')).toContainText('All day');
  await expect(page.locator('#feeds em')).toHaveCount(0);
  await expect(page.getByRole('link',{name:/Open Nanit/})).toHaveAttribute('referrerpolicy','no-referrer');
  const response=await api.get(url);
  expect(response.headers()['cache-control']).toContain('no-store');
  expect(await response.text()).not.toContain('private notes');
  expect(await (await other.request.get(url)).json()).toEqual({calendar:null,home:null});
  expect(await (await api.get(house.home+'/api/snapshot')).text()).not.toContain('trip');
  const backup=house.dir+'/copy.sqlite';
  expect(house.cli('backup',backup)).toContain('Backup ready');
  for (const value of [token,code,'trip','private notes']) expect(readFileSync(backup).includes(value)).toBe(false);
  await other.close();
  await page.getByRole('button',{name:'Disconnect Agenda'}).click();
  await expect(page.locator('#feeds')).not.toContainText('trip');
  expect((await source('publish',token,'calendar',agenda)).status()).toBe(401);
  await page.getByRole('button',{name:'Connect Apple Home'}).click();
  const homeCode=await page.getByLabel('Apple Home code').inputValue();
  const home=await (await source('claim',homeCode,'home')).json();
  const items=[{name:'Test lock',room:'Hall',service:'lock',state:'jammed'},
    {name:'Bell',room:'Hall',service:'doorbell',state:'reachable',ring:now()}];
  expect((await source('publish',home.token,'home',{observed:now(),items})).status()).toBe(200);
  await page.reload();
  await expect(page.locator('#feeds')).toContainText('Jammed');
  await expect(page.locator('#feeds')).toContainText('Last ring');
  await page.setViewportSize({width:375,height:812});
  expect(await page.evaluate(()=>document.documentElement.scrollWidth)).toBe(375);
  execFileSync('sqlite3',[house.dir+'/home.sqlite','UPDATE blood_sources SET seen=unixepoch()-46']);
  await page.reload();
  await expect(page.locator('#feeds')).toContainText('Current state unknown');
  await expect(page.locator('#feeds')).not.toContainText('Jammed');
  await page.getByText('Sign out').click();
  await expect(page.getByLabel('Pairing code')).toBeVisible();
  expect((await source('publish',home.token,'home',{observed:now(),items})).status()).toBe(401);
});
