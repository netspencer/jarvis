import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, realpathSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const bin = fileURLToPath(new URL('./bin/jarvis', import.meta.url))

test('HTTP and MCP enforce the same grants and share command receipts', {timeout: 20000}, async t => {
  const cwd = realpathSync(mkdtempSync(join(tmpdir(), 'jarvis-agent-')))
  const env = { JARVIS_DB: join(cwd, 'test.sqlite'), JARVIS_PORT: '19893', PATH: process.env.PATH }
  const cli = (...args) => execFileSync(bin, args, {cwd, env, encoding: 'utf8'}).trim()
  const read = cli('grant','Reader')
  const edit = cli('grant','Editor','edit')
  const control = cli('grant','Device','control')
  assert.match(read, /^[a-f0-9]{64}$/)
  const server = spawn(bin, ['agent'], {cwd, env})
  t.after(async () => {
    if (server.exitCode === null && !server.signalCode) {
      const done = once(server,'exit')
      server.kill()
      await done
    }
    rmSync(cwd, {recursive:true, force:true})
  })
  const [ready] = await Promise.race([once(server.stdout,'data'),once(server,'exit')])
  assert.match(String(ready), /127\.0\.0\.1:19893/)
  const base = 'http://127.0.0.1:19893'
  function send(path, token, body, extra={}) {
    const headers = {accept:'application/json, text/event-stream', 'content-type':'application/json', ...extra}
    if (token) headers.authorization = 'Bearer ' + token
    return fetch(base + path, {headers, method: body ? 'POST' : 'GET', body:JSON.stringify(body)})
  }
  const rpc = (token,method,params={},extra={}) =>
    send('/mcp',token,{jsonrpc:'2.0',id:1,method,params},extra)
  const call = (token,params) => send('/v1/call', token, params)
  assert.equal((await send('/v1/tools')).status,401)
  assert.equal((await send('/api/snapshot',read)).status,404)
  assert.equal((await send('/mcp',read)).status,405)
  assert.equal((await rpc(read,'ping',{}, {origin:'https://other.example'})).status,403)
  const init = await rpc(read,'initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'test',version:'1'}})
  assert.equal((await init.json()).result.protocolVersion,'2025-11-25')
  assert.equal((await send('/mcp',read,{jsonrpc:'2.0',method:'notifications/initialized'})).status,202)
  for (const [token,count] of [[read,4],[edit,10],[control,15]]) {
    const list = await (await send('/v1/tools', token)).json()
    assert.equal(list.tools.length,count)
    assert.deepEqual((await (await rpc(token,'tools/list')).json()).result.tools,list.tools)
  }
  const add = {name:'groceries.add',arguments:{request_id:'one',name:'Coffee'}}
  assert.equal((await call(read,add)).status,403)
  const denied = await (await rpc(read,'tools/call',add)).json()
  assert.ok(denied.error || denied.result.isError)
  const receipt = await (await call(edit,add)).json()
  assert.equal(receipt.status,'ok')
  const again = await (await rpc(edit,'tools/call',add)).json()
  assert.deepEqual(again.result.structuredContent,receipt)
  const conflict = await call(edit,{...add,arguments:{...add.arguments,name:'Other'}})
  assert.equal(conflict.status,409)
  const version='2026-07-28'
  const _meta={'io.modelcontextprotocol/protocolVersion':version,'io.modelcontextprotocol/clientCapabilities':{}}
  const headers={'MCP-Protocol-Version':version,'Mcp-Method':'tools/call','Mcp-Name':'house.snapshot'}
  const snapshot = {name:'house.snapshot',arguments:{},_meta}
  const fresh = await (await rpc(read,'tools/call',snapshot,headers)).json()
  assert.equal(fresh.result.structuredContent.groceries.length,1)
  assert.equal((await rpc(read,'tools/call',snapshot,{...headers,'Mcp-Name':'other'})).status,400)
  const room = {name:'vacuum.clean_room',arguments:{room_id:7,revision:'old',request_id:'two'}}
  assert.equal((await call(edit,room)).status,403)
  assert.equal((await call(control,room)).status,422)
  const reader = JSON.parse(cli('devices')).find(d=>d.name.endsWith('Reader'))
  cli('revoke',reader.id)
  assert.equal((await rpc(read,'tools/list')).status,401)

  const profile = {...env,JARVIS_PORT:'19894',JARVIS_DOMAIN:'house.example',JARVIS_ISSUER:'id.example',
    JARVIS_SUBJECT:'test-user',JARVIS_CLIENT:'test-agent'}
  const link = () => execFileSync(bin,['link','Test connector'],{cwd,env:profile,encoding:'utf8'}).trim()
  assert.equal(link(),'Linked.')
  assert.match(link(),/failed/)
  const connector = spawn(bin,['connector'],{cwd,env:profile})
  try {
    const [banner] = await Promise.race([once(connector.stdout,'data'),once(connector,'exit')])
    assert.match(String(banner),/19894/)
    const url = 'http://127.0.0.1:19894'
    const doc = await (await fetch(url+'/.well-known/poppy.json')).json()
    assert.equal(doc.protocol_version,'1.0')
    const resource = await (await fetch(url+'/.well-known/oauth-protected-resource/mcp')).json()
    assert.equal(resource.resource, doc.apis[0].url)
    assert.equal(resource.resource,'https://house.example/mcp')
    assert.deepEqual(resource.authorization_servers,['https://id.example'])
    assert.equal((await fetch(url+'/v1/tools')).status,404)
    const response = await fetch(url+'/mcp',{method:'POST',headers:{authorization:'Bearer '+control}})
    assert.equal(response.status,401)
    assert.match(response.headers.get('www-authenticate'),/oauth-protected-resource\/mcp/)
  } finally {
    if (connector.exitCode === null) connector.kill()
  }
})
