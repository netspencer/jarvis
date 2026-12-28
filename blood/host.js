// Browser capabilities only. Blood owns the model, request bodies, DOM fragments and transitions.
import { createFloorScene } from '../web/src/floorScene'
import { browserMedia } from '../web/src/voice'

const $ = id => document.getElementById(id)
import { openSession } from './bridge'
const {dispatch,wav} = await openSession('/app.wasm', 'jarvis_open')
let tick, session = 0
let feedVersion = 0
const pending = new Set(), rendered = new Map()
let scene, loading, revision, projection, mode, bounds
let toast
const media = browserMedia(wav,send)

function send(kind, value = '', data = {}) {
  const view = dispatch(kind, value, data)
  if ('root' in view.html) {
    session++
    media.reset()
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
    if (id==='notice') {
      clearTimeout(toast)
      toast=setTimeout(()=>{el.textContent='';rendered.delete(id)},6500)
    }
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
  const payload=media.apply(view)
  if (view.post) transport(view.post,payload || view.body,kind,view.turn)
}

async function transport(path, body, form, turn) {
  const version = session
  const feed = path==='/api/connections'
  const generation = feedVersion
  const key = version + path + (feed ? generation : '')
  if (!body && pending.has(key)) return
  pending.add(key)
  let data
  try {
    const response = await fetch(path, {cache:'no-store',signal:AbortSignal.timeout(path==='/api/connections'?5000:55000),
      ...(body ? {method:'POST',headers:body instanceof FormData ? {} : {'Content-Type':'application/json'},body} : {})})
    if (version!==session) return
    if (response.status===401 && path!=='/api/auth/pair') {send('revoked');return}
    if (!response.ok) throw Error(String(response.status))
    const raw = await response.text()
    data = raw ? JSON.parse(raw) : {}
  } catch {
    if (version===session && (!feed || generation===feedVersion)) send('fail',path,{turn})
    return
  } finally {pending.delete(key)}
  if (version!==session || (feed && generation!==feedVersion)) return
  if (path.startsWith('/api/connections/')) feedVersion++
  if (form && data.status !== 'error') {
    for (const el of document.forms) if (el.dataset.form === form) el.reset()
  }
  if (!path.endsWith('/stop')) send(path,'',data)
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
  host.querySelectorAll('.upright').forEach(el=>el.setAttribute('transform',p ? p.upright : 'scale(1)'))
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
  tap=null
  send('tap','',{x:point.x,y:point.y})
},true)
document.addEventListener('click',event=>{
  const b=event.target.closest('button[data-act]')
  if (!b || b.disabled) return
  const {act,value}=b.dataset
  if (act==='copy-code') {
    const code=b.parentElement.querySelector('input')
    code.select()
    navigator.clipboard.writeText(code.value).then(()=>b.textContent='Copied',()=>b.textContent='Copy manually')
    return
  }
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
document.addEventListener('visibilitychange',()=>{
  if (!document.hidden) {send('sync');send('poll')}
  else if ($('feeds')) {
    feedVersion++
    rendered.delete('feeds')
    $('feeds').replaceChildren()
  }
})
