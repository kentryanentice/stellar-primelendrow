export type Pose = 'left' | 'right' | 'front'
export type Poses = [Pose, Pose, Pose]
export type Guidance = { index: number, hint: string, holding: boolean }
export type Face = {
    x: number, y: number, w: number, h: number, score: number,
    eyeX: number, eyeY: number, noseX: number, noseY: number, otherX: number, otherY: number
}

export function isBrowserPlan(poses: unknown): poses is Poses {
    return Array.isArray(poses) && poses.length === 3 && poses[2] === 'front'
        && ((poses[0] === 'left' && poses[1] === 'right') || (poses[0] === 'right' && poses[1] === 'left'))
}

function overlap(a: Face, b: Face) {
    const w = Math.max(0, Math.min(a.x+a.w, b.x+b.w) - Math.max(a.x,b.x))
    const h = Math.max(0, Math.min(a.y+a.h, b.y+b.h) - Math.max(a.y,b.y))
    return w*h > 0.3 * (a.w*a.h + b.w*b.h - w*h)
}

// Coordinates refer to the unmirrored 640 x 480 detector input. Mirroring
// is applied only to the video preview. Positive displacement is user-left.
export function faceHint(faces: Face[], pose: Pose): string | null {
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
    const offset = ((noseX-eyeX)*dx + (noseY-eyeY)*dy) / (distance*distance) - 0.5
    if (pose === 'front') return Math.abs(offset) <= 0.075 ? null : 'Look straight into the camera'
    const turn = pose === 'left' ? offset : -offset
    if (turn > 0.51) return 'Turn back slightly so both eyes are visible'
    if (turn < -0.12) return 'Turn the other way'
    return turn >= 0.265 ? null : 'Turn your head slowly'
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

export function createChallenge(poses: Poses) {
    if (!isBrowserPlan(poses)) throw new Error('Invalid face challenge')
    const photos: string[] = []
    let hold = createHold()
    let last = -1
    return (time: number, faces: Face[], capture: () => string) => {
        const index = photos.length
        if (index === 3 || !Number.isFinite(time) || time <= last) return null
        last = time
        const hint = faceHint(faces, poses[index])
        if (hold(time, hint === null)) {
            photos.push(capture())
            hold = createHold()
            if (photos.length === 3) return { photos }
            return { guidance: { index: photos.length, hint: 'Follow the next direction', holding: false } }
        }
        return { guidance: { index, hint: hint ?? 'Hold still', holding: hint === null } }
    }
}
