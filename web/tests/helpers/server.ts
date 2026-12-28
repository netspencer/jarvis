import { test as base, type Page } from '@playwright/test';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const binary = fileURLToPath(new URL('../../../blood/bin/jarvis', import.meta.url));

interface Household {
  home: string;
  display: string;
  dir: string;
  cli: (...args:string[]) => string;
  recover: (...args:string[]) => string;
}

export const test = base.extend<{house: Household}>({
  house: async ({}, use) => {
    if (!fs.existsSync(binary)) throw Error('Run ./blood/build.sh before browser tests');
    // Run outside the checkout and never inherit real credentials or device paths.
    const dir=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'jarvis-blood-')));
    const env={PATH:process.env.PATH,JARVIS_DB:path.join(dir,'home.sqlite'),TZ:'America/Los_Angeles',JARVIS_PROFILE:'test'};
    const children:ChildProcess[]=[];
    const start = async (role:string,port:number) => {
      const child=spawn(binary,[role],{cwd:dir,env:{...env,JARVIS_PORT:String(port)}});
      children.push(child);
      const [banner]=await Promise.race([once(child.stdout,'data'),once(child,'exit'),once(child,'error')]);
      const url='http://127.0.0.1:'+port;
      if (!String(banner).includes(url)) throw Error('Blood listener failed to start: '+role);
      return url;
    };
    const run = (db:string) => (...args:string[]) =>
      execFileSync(binary,args,{cwd:dir,env:{...env,JARVIS_DB:db},encoding:'utf8'}).trim();
    try {
      const home=await start('serve',19891);
      const display=await start('display',19892);
      await use({home,display,dir,cli:run(env.JARVIS_DB),recover:run(path.join(dir,'restored.sqlite'))});
    } finally {
      await Promise.all(children.map(async child=>{
        if (!child.pid || child.exitCode!==null || child.signalCode!==null) return;
        const done=once(child,'exit');
        child.kill();
        await done;
      }));
      fs.rmSync(dir,{recursive:true,force:true});
    }
  },
});

export async function pairControllerPage(page:Page,house:Household,name:string) {
  await page.goto(house.home);
  await page.getByLabel('Pairing code').fill(house.cli('pair',name));
  await page.getByText('Pair device').click();
  await page.getByLabel('Grocery item').waitFor();
}
