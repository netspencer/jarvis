import { openSession } from './bridge'

const dispatch = await openSession('./jarvis-tv.wasm', 'jarvis_display')
const root = document.getElementById('root')
let socket, idle, expiry, ack, paint, retry, epoch = 0

async function request(path, body) {
  const version = epoch
  try {
    const response = await fetch(path, body ? {method:'POST', headers:{'Content-Type':'application/json'}, body} : {})
    if (!response.ok) throw Error()
    const data = await response.text()
    if (version === epoch) send(path, '', data ? JSON.parse(data) : {})
  } catch {
    if (version !== epoch) return
    disconnect()
    root.textContent = 'Display unavailable. Retrying…'
  }
}

function disconnect() {
  epoch++
  clearTimeout(expiry)
  clearTimeout(retry)
  if (socket) {
    socket.onclose = socket.onmessage = null
    socket.close()
    socket = undefined
  }
  send('lost')
  retry = setTimeout(() => send('boot'), 2500)
}

function connect() {
  if (location.pathname === '/') {
    // Native display listener. Serialize events and never retry a lost ACK.
    let closed = false, timer, deadline
    const messages = [{type:'connected'}]
    socket = {
      readyState: WebSocket.OPEN,
      send: message => messages.push(JSON.parse(message)),
      close() { closed=true; clearTimeout(timer); clearTimeout(deadline) }
    }
    async function poll() {
      deadline = setTimeout(() => { if (!closed) disconnect() }, 3500)
      try {
        const res = await fetch('/api/display/poll', {method:'POST',
          headers:{'Content-Type':'application/json'},body:JSON.stringify(messages.shift() ?? {})})
        if (!res.ok) throw Error()
        const data = await res.json()
        if (closed) return
        clearTimeout(deadline)
        send('message','',data)
        if (!closed) timer = setTimeout(poll,350)
      } catch { if (!closed) disconnect() }
    }
    poll()
    return
  }
  socket = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws')
  socket.onmessage = event => {
    try { send('message', '', JSON.parse(event.data)) }
    catch { disconnect() }
  }
  socket.onclose = disconnect
}
function write(message) {
  if (socket?.readyState === WebSocket.OPEN) socket.send(message)
  else disconnect()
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
  if (frame.effect === 'connect') connect()
  for (const path of frame.reads) request(path)
  if (frame.post) request(frame.post, frame.body)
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
      paint = requestAnimationFrame(() => write(frame.socket))
    })
  } else if (frame.socket) write(frame.socket)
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
setInterval(() => {
  if (socket?.readyState === WebSocket.OPEN) write('{"type":"ping"}')
}, 25000)
window.addEventListener('pagehide', disconnect)
send('boot')
