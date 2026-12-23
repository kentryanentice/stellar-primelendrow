export type Pose = 'left' | 'right' | 'front'
export type Guidance = { pose: Pose, hint: string, holding: boolean, completed?: Pose[] }
export type Face = {
    x: number, y: number, w: number, h: number, score: number,
    eyeX: number, eyeY: number, noseX: number, noseY: number, otherX: number, otherY: number
}

export type Prompt = { prompt: Pose | null, receipt: string }
export type Sample = { image: string, offset: number }
export type Burst = [string, string, string, string, string]

// Reject stale or inconsistent replies before continuing camera access.
export function validNext(history: Pose[], previous: string, next: Prompt) {
    if (!next || typeof next.receipt !== 'string' || !next.receipt || next.receipt === previous) return false
    const [start, first, third, fourth, fifth] = history
    if (start !== 'front') return false
    if (history.length === 1) return next.prompt === 'left' || next.prompt === 'right'
    if (first !== 'left' && first !== 'right') return false
    const other = first === 'left' ? 'right' : 'left'
    if (history.length === 2) return next.prompt === 'front' || next.prompt === other
    if (history.length === 3) return third === 'front' ? next.prompt === other : third === other && next.prompt === 'front'
    if (history.length === 4) return third === 'front' ? fourth === other && next.prompt === 'front'
        : third === other && fourth === 'front' && next.prompt === null
    return history.length === 5 && third === 'front' && fourth === other && fifth === 'front' && next.prompt === null
}

function overlap(a: Face, b: Face) {
    const w = Math.max(0, Math.min(a.x+a.w, b.x+b.w) - Math.max(a.x,b.x))
    const h = Math.max(0, Math.min(a.y+a.h, b.y+b.h) - Math.max(a.y,b.y))
    return w*h > 0.3 * (a.w*a.h + b.w*b.h - w*h)
}

// Coordinates refer to the unmirrored 640 x 480 detector input. Mirroring
// is applied only to the video preview. Positive displacement is user-left.
function position(faces: Face[]): string | number {
    const best = faces.reduce<Face | undefined>((a, b) => !a || b.score > a.score ? b : a, undefined)
    if (!best || best.score < 0.9 || !Object.values(best).every(Number.isFinite)) return 'Bring your face into view'
    if (faces.some(f => !overlap(best, f))) return 'Only one face should be visible'
    const { x, y, w, h, eyeX, eyeY, otherX, otherY, noseX, noseY } = best
    if (w < 135) return 'Move a little closer'
    if (w > 345 || h > 430) return 'Move a little farther back'
    if (Math.abs(x + w/2 - 320) > 88 || Math.abs(y + h/2 - 240) > 75
        || x < 0 || y < 0 || x+w > 640 || y+h > 480) return 'Center your face in the oval'
    const dx = otherX - eyeX
    const dy = otherY - eyeY
    const distance = Math.hypot(dx, dy)
    if (dx <= 0 || distance < 20 || Math.abs(dy) > 0.3 * distance) return 'Keep your head level'
    return ((noseX-eyeX)*dx + (noseY-eyeY)*dy) / (distance*distance) - 0.5
}

function directionHint(offset: number, pose: Pose): string | null {
    if (pose === 'front') return Math.abs(offset) <= 0.075 ? null : 'Look straight into the camera'
    const turn = pose === 'left' ? offset : -offset
    if (turn > 0.51) return 'Turn back slightly so both eyes are visible'
    if (turn < -0.12) return 'Turn the other way'
    return turn >= 0.265 ? null : 'Turn your head slowly'
}

export function faceHint(faces: Face[], pose: Pose) {
    const offset = position(faces)
    return typeof offset === 'string' ? offset : directionHint(offset, pose)
}

// Require a hold across distinct video frames. A paused camera, a missed
// detection or a stale inference cannot complete a pose on a timer.
export function createHold() {
    let since = 0
    let last = -1
    let count = 0
    return (time: number, aligned: boolean) => {
        if (!Number.isFinite(time) || time <= last) return false
        if (!aligned || time - last > 0.8) count = 0
        last = time
        if (!aligned) return false
        if (!count) since = time
        count++
        return count >= 3 && time - since >= 0.35
    }
}

// Center crop the same 4:3 area as the object-fit: cover preview.
export function captureArea(width: number, height: number) {
    const w = Math.min(width, height * 4/3)
    const h = w * 3/4
    return { x: (width-w)/2, y: (height-h)/2, w, h }
}

// The server gets five centered samples first. For each subsequent movement
// send the last acknowledged photo, a sample in motion and three fresh holds.
export function createMovement(pose: Pose, anchor?: Sample) {
    const hold = createHold()
    let last = -1
    let middle: Sample | undefined
    let stable: Sample[] = []
    let done = false
    const target = pose === 'front' ? 0 : pose === 'left' ? 0.32 : -0.32
    return (time: number, faces: Face[], capture: () => string) => {
        if (done || !Number.isFinite(time) || time <= last) return null
        const offset = position(faces)
        if (time - last > 0.8 || typeof offset === 'string') {
            stable = []
            middle = undefined
        }
        last = time
        let hint = typeof offset === 'string' ? offset : directionHint(offset, pose)
        if (typeof offset === 'number' && anchor) {
            const progress = (offset - anchor.offset) / (target - anchor.offset)
            if (progress < 0.1) middle = undefined
            if (hint && progress >= 0.25 && progress <= 0.75) {
                const midpoint = (anchor.offset + target) / 2
                if (!middle || Math.abs(offset - midpoint) < Math.abs(middle.offset - midpoint)) {
                    middle = { offset, image: capture() }
                }
            }
            if (!hint && (!middle || Math.abs(middle.offset - offset) < 0.055)) {
                hint = 'Ease back and move more slowly'
            }
        }
        const held = hold(time, hint === null)
        if (typeof offset !== 'number' || hint) {
            stable = []
            return { guidance: { pose, hint: hint ?? 'Keep your face in view', holding: false } }
        }
        const end = { image: capture(), offset }
        stable.push(end)
        // The engine refuses a hold where the head is still moving. Stay well
        // inside its limit (0.16) and wait for a steady one instead.
        if (anchor) stable = stable.filter(sample => Math.abs(sample.offset - offset) <= 0.12)
        const count = anchor ? 3 : 5
        if (stable.length > count) stable.splice(1, 1)
        if (held && stable.length === count) {
            const samples = anchor && middle ? [anchor, middle, ...stable] : stable
            const images = samples.map(s => s.image)
            if (images.length === 5 && new Set(images).size === 5) {
                done = true
                return { frames: images as Burst, end }
            }
        }
        return { guidance: { pose, hint: 'Hold still', holding: true } }
    }
}
