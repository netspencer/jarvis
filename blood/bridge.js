// One Blood session per page. The exported buffers are borrowed until the next dispatch.
export async function openSession(url, entry) {
  const { instance } = await WebAssembly.instantiateStreaming(fetch(url))
  const wasm = instance.exports
  wasm.__wasm_call_ctors()
  const handle = wasm[entry]()
  const enc = new TextEncoder(), dec = new TextDecoder()
  return (kind, value = '', data = {}) => {
    const bytes = enc.encode(JSON.stringify({kind, value, data, uuid: crypto.randomUUID(), now: Math.floor(Date.now()/1000)}))
    const input = wasm.jarvis_input(handle, bytes.length)
    new Uint8Array(wasm.memory.buffer, Number(input & 0xffffffffn), bytes.length).set(bytes)
    const out = wasm.jarvis_dispatch(handle)
    return JSON.parse(dec.decode(new Uint8Array(wasm.memory.buffer, Number(out & 0xffffffffn), Number(out >> 32n))))
  }
}
