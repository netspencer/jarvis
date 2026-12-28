// Browser capabilities only. Blood owns the model, request bodies, DOM fragments and transitions.
import { createFloorScene } from '../web/src/floorScene'
import { labelPoint } from '../web/src/labelPoint'

const $ = id => document.getElementById(id)
const enc = new TextEncoder(), dec = new TextDecoder()
const {instance} = await WebAssembly.instantiateStreaming(fetch('/app.wasm'))
const wasm = instance.exports
wasm.__wasm_call_ctors()
const handle = wasm.jarvis_open()
let tick, session = 0
const pending = new Set(), rendered = new Map()
let scene, loading, revision, projection, mode, bounds

function send(kind, value = '', data = {}) {
  const bytes = enc.encode(JSON.stringify({kind, value, data, uuid:crypto.randomUUID(), now:Math.floor(Date.now()/1000)}))
  const input = wasm.jarvis_input(handle,bytes.length)
  new Uint8Array(wasm.memory.buffer,Number(input & 0xffffffffn),bytes.length).set(bytes)
  const out = wasm.jarvis_dispatch(handle)
  const view = JSON.parse(dec.decode(new Uint8Array(wasm.memory.buffer,Number(out & 0xffffffffn),Number(out >> 32n))))
  if ('root' in view.html) {
    session++
    unload()
    rendered.clear()
    $('root').innerHTML = view.html.root
  }
  let changed = false
  for (const [id,html] of Object.entries(view.html)) {
    if (id === 'root' || !$(id) || rendered.get(id) === html) continue
    const el = $(id)
    rendered.set(id,html)
    el.innerHTML = html
    el.querySelectorAll('[data-time],[data-iso],[data-date]').forEach(node=>{
      const {time,iso,date}=node.dataset
      const stamp = iso ? new Date(iso) : new Date(Number(date || time)*1000)
      node.textContent = date ? stamp.toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'}) : stamp.toLocaleTimeString()
    })
    if (id==='zones' || id==='markers' || id==='status') changed = true
  }
  if (view.bounds && $('stage')) {
    mode = view.mode
    bounds = view.bounds
    $('stage').hidden = false
    if (view.scene !== revision) {
      unload()
      revision = view.scene
      if (revision) loadScene(revision,bounds)
    }
  }
  if (changed || view.mode) position()
  if (view.playing && !tick) tick = setInterval(()=>send('tick'),70)
  if (!view.playing && tick) {clearInterval(tick); tick = undefined}
  for (const path of view.reads) transport(path)
  if (view.post) transport(view.post,view.body,kind)
}

async function transport(path, body, form) {
  const version = session
  const key = version + path
  if (!body && pending.has(key)) return
  pending.add(key)
  let data
  try {
    const response = await fetch(path, {cache:'no-store',signal:AbortSignal.timeout(55000),
      ...(body ? {method:'POST',headers:{'Content-Type':'application/json'},body} : {})})
    if (version!==session) return
    if (response.status===401 && path!=='/api/auth/pair') {send('revoked');return}
    if (!response.ok) throw Error(String(response.status))
    const raw = await response.text()
    data = raw ? JSON.parse(raw) : {}
  } catch {
    if (version===session) send('fail',path)
    return
  } finally {pending.delete(key)}
  if (version!==session) return
  if (form && data.status !== 'error') {
    for (const el of document.forms) if (el.dataset.form === form) el.reset()
  }
  send(path,'',data)
}

function unload() {
  loading?.abort()
  loading=scene=projection=revision=undefined
}
async function loadScene(key, viewBox) {
  loading=new AbortController()
  const signal=loading.signal
  try {
    const res=await fetch('/api/vacuum/model/'+encodeURIComponent(key),{signal,cache:'no-store'})
    if (!res.ok) throw Error(String(res.status))
    const buffer=await res.arrayBuffer()
    if (signal.aborted) return
    const model=await createFloorScene($('stage').querySelector('canvas'),buffer,viewBox,
      p=>{projection=p;position()},signal)
    if (!model || signal.aborted) return
    scene=model
    send('aliases','',model.aliases)
  } catch {if (!signal.aborted) send('fallback')}
}

let zones
function position() {
  const host=$('stage')
  if (!host || host.hidden) return
  const svg=host.querySelector('svg')
  const p = mode==='space' && projection
  if (scene) scene.controls.enabled=!!p
  host.classList.toggle('space',!!p)
  if (p) {
    svg.removeAttribute('viewBox')
    $('plane').setAttribute('transform',p.floor)
  } else {
    const [x,y,w,h]=bounds.split(/\s+/).map(Number)
    svg.setAttribute('viewBox',[x-9,y-9,w+18,h+18].join(' '))
    $('plane').removeAttribute('transform')
  }
  const paths = Array.from($('zones').children)
  if (zones!==paths[0]) {
    zones=paths[0]
    $('labels').replaceChildren()
    for (const path of paths) {
      const {x,y}=labelPoint(path)
      const label = document.createElementNS(svg.namespaceURI,'g')
      label.setAttribute('transform','translate('+x+' '+y+')')
      label.innerHTML="<g class='upright'><circle r='7'/><text y='2.6'/></g>"
      label.querySelector('text').textContent=path.dataset.room
      label.dataset.pin=path.dataset.room
      $('labels').append(label)
    }
  }
  host.querySelectorAll('.upright').forEach(el=>el.setAttribute('transform',p ? p.upright : 'scale(1)'))
  const robot=$('robot')
  let name=''
  if (robot?.classList.contains('current')) {
    const point=new DOMPoint(...robot.dataset.xy.split(' ').map(Number))
    name=paths.find(el=>el.isPointInFill(point))?.dataset.name
  }
  if ($('location')) $('location').textContent=name ? ' · '+name : ''
}

let tap
document.addEventListener('pointerdown',e=>{
  tap = e.isPrimary && e.button===0 && e.target.closest('#stage') ? new DOMPoint(e.clientX,e.clientY) : null
},true)
document.addEventListener('pointermove',e=>{
  if (tap && Math.hypot(e.clientX-tap.x,e.clientY-tap.y)>6) tap=null
},true)
document.addEventListener('pointercancel',()=>{tap=null})
document.addEventListener('pointerup',()=>{
  if (!tap || !$('plane')) return
  const point=tap.matrixTransform($('plane').getScreenCTM().inverse())
  const path=Array.from($('zones').children).find(el=>el.isPointInFill(point))
  tap=null
  if (path) send('room',path.dataset.room)
},true)
document.addEventListener('click',event=>{
  const b=event.target.closest('button[data-act]')
  if (!b || b.disabled) return
  const {act,value}=b.dataset
  if (act==='zoom') scene?.zoom(Number(value))
  else if (act==='reset') scene?.reset()
  else send(act,value)
})
document.addEventListener('change',e=>{
  const action=e.target.dataset.change
  if (action) send(action,e.target.value)
})
document.addEventListener('submit',e=>{
  e.preventDefault()
  send(e.target.dataset.form,'',Object.fromEntries(new FormData(e.target)))
})
send('boot')
setInterval(()=>{if (!document.hidden) send('poll')},2000)
setInterval(()=>{if (!document.hidden) send('sync')},5500)
document.addEventListener('visibilitychange',()=>{if (!document.hidden) {send('sync');send('poll')}})
