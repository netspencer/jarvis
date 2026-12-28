// One Blood session per page. The exported buffers are borrowed until the next dispatch.
export async function openSession(url, entry) {
  const { instance } = await WebAssembly.instantiateStreaming(fetch(url))
  const wasm = instance.exports
  wasm.__wasm_call_ctors()
  const handle = wasm[entry]()
  const enc = new TextEncoder(), dec = new TextDecoder()
  function write(bytes) {
    const input = wasm.jarvis_input(handle, bytes.length)
    new Uint8Array(wasm.memory.buffer, Number(input & 0xffffffffn), bytes.length).set(bytes)
  }
  const read = out => new Uint8Array(wasm.memory.buffer, Number(out & 0xffffffffn), Number(out >> 32n))
  function dispatch(kind, value = '', data = {}, request, http_status = 0) {
    write(enc.encode(JSON.stringify({kind, value, data, request, http_status, uuid: crypto.randomUUID(), now: Math.floor(Date.now()/1000)})))
    return JSON.parse(dec.decode(read(wasm.jarvis_dispatch(handle))))
  }
  function wav(samples, rate) {
    write(new Uint8Array(samples.buffer, samples.byteOffset, samples.byteLength))
    try {
      return new Blob([read(wasm.jarvis_wav(handle, rate))], {type:'audio/wav'})
    } finally { wasm.jarvis_clear(handle) }
  }
  return {dispatch, wav}
}
