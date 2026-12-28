// Only browser-owned media handles live here. Blood authorizes recording,
// sets the deadline, encodes fallback samples and decides when to upload.
type Encode = (samples: Float32Array, rate: number) => Blob
type Emit = (event: string, value?: string) => void
type Effect = {effect: string, turn: string, capture_ms: number, audio_url: string}

function supported(type: string) {
  try { return MediaRecorder.isTypeSupported(type) } catch { return false }
}

async function microphone() {
  try {
    return await navigator.mediaDevices.getUserMedia({
      audio:{channelCount:1, echoCancellation:true, noiseSuppression:true}
    })
  } catch (error) {
    if (error instanceof DOMException && ['TypeError','OverconstrainedError'].includes(error.name)) {
      return navigator.mediaDevices.getUserMedia({audio:true})
    }
    throw error
  }
}

function capture(encode: Encode, emit: Emit, view: Effect, ready: (blob: Blob) => void) {
  const lifetime = new AbortController()
  const {signal} = lifetime
  const chunks: Blob[] = [], samples: Float32Array[] = []
  let recorder: MediaRecorder | undefined, context: AudioContext | undefined
  let closing = false
  function cancel() { lifetime.abort() }
  function discard() { if (!signal.aborted) emit('discard') }
  function fail() { if (!signal.aborted) emit('mic_error') }
  function complete(blob: Blob) {
    if (signal.aborted) return
    if (!blob.size) return fail()
    cancel()
    ready(blob)
  }
  function finish() {
    if (signal.aborted || closing) return
    closing = true
    try {
      if (recorder) return recorder.stop()
      if (!context) return discard()
      const pcm = new Float32Array(samples.reduce((n, a) => n+a.length, 0))
      try {
        let offset = 0
        for (const a of samples) { pcm.set(a,offset); offset+=a.length }
        complete(encode(pcm,context.sampleRate))
      } finally { pcm.fill(0) }
    } catch { fail() }
  }

  // Late permission replies and delayed onstop callbacks cannot revive a take.
  document.addEventListener('visibilitychange', () => { if (document.hidden) discard() }, {signal})
  window.addEventListener('pagehide', discard, {signal})
  window.addEventListener('blur', discard, {signal})
  microphone().then(stream => {
    const stop = () => stream.getTracks().forEach(t => t.stop())
    if (signal.aborted) return stop()
    const timer = window.setTimeout(finish, view.capture_ms)
    signal.addEventListener('abort', () => {
      clearTimeout(timer)
      stop()
      if (recorder?.state === 'recording') recorder.stop()
      if (context) void context.close().catch(() => {})
      for (const a of samples) a.fill(0)
      samples.length = chunks.length = 0
    }, {once:true})
    const mimeType = ['audio/webm;codecs=opus','audio/mp4','audio/ogg;codecs=opus','audio/webm'].find(supported)
    if (mimeType) {
      const device = recorder = new MediaRecorder(stream,{mimeType})
      device.ondataavailable = e => { if (!signal.aborted && e.data.size) chunks.push(e.data) }
      device.onerror = fail
      device.onstop = () => {
        if (!signal.aborted && closing) complete(new Blob(chunks,{type:device.mimeType || mimeType}))
        else fail()
      }
      device.start()
      return
    }
    const AudioCtx = window.AudioContext || (window as unknown as {webkitAudioContext: typeof AudioContext}).webkitAudioContext
    context = new AudioCtx()
    const source = context.createMediaStreamSource(stream)
    const processor = context.createScriptProcessor(4096,1,1)
    processor.onaudioprocess = e => {
      if (!signal.aborted && !closing) samples.push(e.inputBuffer.getChannelData(0).slice())
    }
    source.connect(processor)
    processor.connect(context.destination)
    signal.addEventListener('abort', () => {
      processor.onaudioprocess = null
      source.disconnect()
      processor.disconnect()
    }, {once:true})
  }).catch(fail)
  return {cancel,finish}
}

export function browserMedia(encode: Encode, emit: Emit) {
  let mic: ReturnType<typeof capture> | undefined
  let recording: {turn:string,blob:Blob} | undefined
  let audio: HTMLAudioElement | undefined
  function silence() {
    audio?.pause()
    audio?.removeAttribute('src')
    audio?.load()
    audio = undefined
  }
  function discard() {
    mic?.cancel()
    mic = recording = undefined
  }
  function reset() { silence(); discard() }
  function apply(view: Effect) {
    switch (view.effect) {
      case 'silence': return silence()
      case 'speak': {
        silence()
        const el = audio = new Audio()
        el.src = view.audio_url
        void el.play().catch(() => {})
        return
      }
      case 'discard': return discard()
      case 'record':
        reset()
        mic = capture(encode,emit,view,blob => {
          recording={turn:view.turn,blob}
          emit('recorded',view.turn)
        })
        return
      case 'finish': return mic?.finish()
      case 'upload': {
        if (!recording || recording.turn!==view.turn) return
        const form = new FormData()
        form.append('turn_id',view.turn)
        form.append('mime_type',recording.blob.type)
        form.append('audio',recording.blob,'recording')
        discard()
        return form
      }
    }
  }
  return {apply,reset}
}
