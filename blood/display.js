import { openSession } from './bridge'

const {dispatch} = await openSession('./jarvis-tv.wasm', 'jarvis_display')
const root = document.getElementById('root')
let idle, expiry, ack, paint, retry, poll, epoch = 0

async function request(path, body, timeout) {
  const version = epoch
  try {
    const response = await fetch(path, {signal:AbortSignal.timeout(timeout || 10000),
      ...(body ? {method:'POST', headers:{'Content-Type':'application/json'}, body} : {})})
    if (!response.ok) throw Error()
    const data = await response.text()
    if (version === epoch) send(path, '', data ? JSON.parse(data) : {})
  } catch {
    if (version === epoch) disconnect()
  }
}

function disconnect() {
  epoch++
  for (const timer of [idle, expiry, ack, retry, poll]) clearTimeout(timer)
  cancelAnimationFrame(paint)
  send('lost')
}

function send(kind, value, data) {
  const frame = dispatch(kind, value, data)
  if ('root' in frame.html) root.innerHTML = frame.html.root
  if (frame.effect === 'revoked') return disconnect()
  if (frame.effect === 'blank' || frame.effect === 'connect') clearTimeout(idle)
  if (frame.effect || frame.deadline) {
    cancelAnimationFrame(paint)
    clearTimeout(ack)
  }
  if (frame.retry_ms) retry = setTimeout(() => send('boot'),frame.retry_ms)
  if (frame.poll_ms) poll = setTimeout(() => send('poll'),frame.poll_ms)
  for (const path of frame.reads) request(path)
  if (frame.post) request(frame.post, frame.body, frame.timeout_ms)
  if (frame.expires) {
    clearTimeout(expiry)
    expiry = setTimeout(() => send('timeout','session_expired'), Date.parse(frame.expires) - Date.now())
  }
  if (frame.idle) {
    clearTimeout(idle)
    idle = setTimeout(() => send('timeout','idle_timeout'), frame.idle * 1000)
  }
  if (frame.deadline) {
    ack = setTimeout(() => send('timeout','ack_timeout'), frame.deadline)
    paint = requestAnimationFrame(() => {
      paint = requestAnimationFrame(() => send('painted'))
    })
  }
}

root.onclick = event => {
  const b = event.target.closest('[data-act]')
  if (b) send(b.dataset.act, b.dataset.value)
}
root.onsubmit = event => {
  event.preventDefault()
  send('pair', event.target.querySelector('input').value)
}
setInterval(() => {
  const time = root.querySelector('time')
  if (time) time.textContent = new Date().toLocaleTimeString()
}, 1000)
window.addEventListener('pagehide', disconnect)
send('boot')
