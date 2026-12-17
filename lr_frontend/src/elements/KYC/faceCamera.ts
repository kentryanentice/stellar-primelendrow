import type { InferenceSession } from 'onnxruntime-web'
import { captureArea, createMovement, validNext, type Burst, type Face, type Guidance, type Pose, type Prompt } from './faceChallenge'

const size = 640
const model = '/models/primelendrow/face_detection_yunet_2023mar.onnx'

// Only landmark detection runs in the browser. The Rust engine runs its
// own detector, presentation checks and face matching on the submitted bytes.
async function loadDetector() {
    const ort = await import('onnxruntime-web/wasm')
    ort.env.wasm.numThreads = 1
    ort.env.wasm.proxy = true
    ort.env.logLevel = 'error'
    const res = await fetch(model, { credentials: 'omit' })
    if (!res.ok) throw new Error('Detector unavailable')
    const session = await ort.InferenceSession.create(new Uint8Array(await res.arrayBuffer()), { executionProviders: ['wasm'] })
    return async (pixels: Uint8ClampedArray) => {
        // YuNet consumes BGR planes with zero padding below the camera frame.
        const area = size*size
        const input = new Float32Array(3*area)
        for (let i = 0; i < pixels.length/4; i++) {
            input[i] = pixels[4*i+2]
            input[area+i] = pixels[4*i+1]
            input[2*area+i] = pixels[4*i]
        }
        const tensor = new ort.Tensor('float32', input, [1,3,size,size])
        return detections(await session.run({ [session.inputNames[0]]: tensor }))
    }
}

let loading: ReturnType<typeof loadDetector> | undefined

function detections(output: InferenceSession.OnnxValueMapType): Face[] {
    const faces: Face[] = []
    for (const stride of [8, 16, 32]) {
        const head = (name: string) => output[name + '_' + stride].data as Float32Array
        const cls = head('cls'), obj = head('obj'), box = head('bbox'), pts = head('kps')
        const side = size / stride
        for (let i = 0; i < side*side; i++) {
            const score = Math.sqrt(cls[i] * obj[i])
            if (!Number.isFinite(score) || score < 0.8) continue
            const col = i % side, row = Math.floor(i / side)
            const w = Math.exp(box[i*4+2]) * stride, h = Math.exp(box[i*4+3]) * stride
            const point = (j: number) => (pts[i*10+j] + (j%2 ? row : col)) * stride
            faces.push({
                x: (box[4*i]+col)*stride - w/2, y: (box[4*i+1]+row)*stride - h/2,
                score, w, h, eyeX: point(0), eyeY: point(1), otherX: point(2),
                otherY: point(3), noseX: point(4), noseY: point(5),
            })
        }
    }
    return faces
}

function canvas(width: number) {
    const image = document.createElement('canvas')
    image.width = width
    image.height = width*3/4
    const context = image.getContext('2d', { willReadFrequently: true })
    if (!context) throw new Error('Camera processing unavailable')
    return context
}

export async function followPoses(
    video: HTMLVideoElement, initialReceipt: string, signal: AbortSignal, update: (g: Guidance) => void,
    send: (receipt: string, frames: Burst) => Promise<Prompt>,
) {
    let receipt = initialReceipt
    let pose: Pose = 'front'
    const history: Pose[] = []
    const photos: string[] = []
    let check = createMovement(pose)
    loading ??= loadDetector().catch(error => { loading = undefined; throw error })
    const detect = await loading
    signal.throwIfAborted()
    const preview = canvas(size)
    let last = -1
    let previous = ''
    while (!signal.aborted) {
        await new Promise(resolve => window.setTimeout(resolve, 85))
        signal.throwIfAborted()
        if (video.readyState < 2 || video.paused || !video.videoWidth || !video.videoHeight || video.currentTime <= last) continue
        last = video.currentTime
        const crop = captureArea(video.videoWidth, video.videoHeight)
        preview.drawImage(video, crop.x, crop.y, crop.w, crop.h, 0, 0, size, 480)
        const faces = await detect(preview.getImageData(0, 0, size, 480).data)
        signal.throwIfAborted()
        // Encode the frame we measured, even if the live preview has moved on.
        const result = check(last, faces, () => preview.canvas.toDataURL('image/jpeg', 0.90))
        if (result?.frames) {
            history.push(pose)
            update({ pose, holding: true, hint: 'Checking…', completed: history.slice(0, -1) })
            const next = await send(receipt, result.frames)
            signal.throwIfAborted()
            if (!validNext(history, receipt, next)) throw new Error('Invalid verification response')
            receipt = next.receipt
            if (pose !== 'front' || next.prompt === null) photos.push(result.end.image)
            if (next.prompt === null) return { photos, receipt }
            pose = next.prompt
            check = createMovement(pose, result.end)
            update({ pose, holding: false, hint: 'Move slowly', completed: [...history] })
            previous = ''
        } else if (result?.guidance) {
            const key = result.guidance.pose + result.guidance.hint
            if (previous !== key) update({ ...result.guidance, completed: [...history] })
            previous = key
        }
    }
    throw new Error('Camera closed')
}
