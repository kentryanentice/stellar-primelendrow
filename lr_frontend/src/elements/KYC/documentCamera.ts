import { createBurst, inspectFrame, type Corners } from './documentFrame'

export type DocumentGuide = { corners: Corners | null, aspect: number, hint: string, ready: boolean }

export function watchDocument(
    video: HTMLVideoElement,
    signal: AbortSignal,
    report: (guide: DocumentGuide) => void,
    complete: (image: string) => void,
    fail: (message: string) => void,
) {
    const preview = document.createElement('canvas')
    const best = document.createElement('canvas')
    const ctx = preview.getContext('2d', { willReadFrequently: true })
    const full = best.getContext('2d')
    let burst = createBurst()
    let lastTime = -1
    const frameScale = () => Math.min(1, 2400 / Math.max(video.videoWidth, video.videoHeight))
    const live = () => video.readyState >= 2 && !video.paused && video.videoWidth && video.videoHeight
        && (video.srcObject as MediaStream | null)?.active && !signal.aborted && !document.hidden

    function save() {
        if (!full) throw new Error()
        const scale = frameScale()
        best.width = Math.round(video.videoWidth * scale)
        best.height = Math.round(video.videoHeight * scale)
        full.drawImage(video, 0, 0, best.width, best.height)
    }

    function finish() {
        // Encode the winning full frame once. The backend needs the entire scene
        // for portrait and document checks, including anything outside the guide.
        let image = best.toDataURL('image/jpeg', 0.98)
        const limit = Math.floor((8 << 20) / 3) * 4
        if (image.length > limit) image = best.toDataURL('image/jpeg', 0.92)
        if (!image.startsWith('data:image/jpeg;base64,') || image.length > limit) throw new Error()
        complete(image)
    }

    function sample(manual = false) {
        if (!live()) return
        try {
            if (manual) {
                save()
                finish()
                return
            }
            if (!ctx) throw new Error()
            if (lastTime === video.currentTime) return
            if (video.currentTime - lastTime > 0.65) burst = createBurst()
            lastTime = video.currentTime
            const scale = Math.min(1, 480 / Math.max(video.videoWidth, video.videoHeight))
            const w = Math.round(video.videoWidth * scale), h = Math.round(video.videoHeight * scale)
            if (preview.width !== w || preview.height !== h) {
                burst = createBurst()
                preview.width = w
                preview.height = h
                ctx.imageSmoothingQuality = 'high'
            }
            ctx.drawImage(video, 0, 0, w, h)
            const reading = inspectFrame(ctx.getImageData(0, 0, w, h).data, w, h, video.videoWidth * frameScale())
            const result = burst(reading)
            report({ corners: reading.corners, aspect: video.videoWidth / video.videoHeight,
                hint: result.hint, ready: !reading.hint })
            if (result.save) save()
            if (result.done) finish()
        } catch {
            fail('Couldn’t take a photo. Try again or upload a photo.')
        }
    }

    const timer = window.setInterval(sample, 150)
    const timeout = window.setTimeout(() => fail('Camera timed out. Open it again to retry.'), 90_000)
    document.addEventListener('visibilitychange', () => {
        if (document.hidden) fail('Camera stopped when you left the page.')
    }, { signal })
    const stream = video.srcObject as MediaStream | null
    stream?.getVideoTracks().forEach(track => {
        track.addEventListener('ended', () => fail('Camera disconnected. Try again.'), { signal })
    })
    signal.addEventListener('abort', () => {
        window.clearInterval(timer)
        window.clearTimeout(timeout)
        preview.width = best.width = 0
    }, { once: true })
    return () => sample(true)
}
