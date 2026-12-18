type Point = { x: number, y: number }
export type Corners = [Point, Point, Point, Point]
type Edge = { slope: number, offset: number, support: number }
export type Reading = { corners: Corners | null, hint: string | null, sharpness: number }
const rays = 64

// Look inward from each side. Fit the most supported line through the first
// sustained contrast changes, so rounded corners and stray edges can drop out.
function edge(gray: Uint8Array, w: number, h: number, vertical: boolean, far: boolean): Edge | null {
    const span = vertical ? h : w
    const depth = vertical ? w : h
    const step = (vertical ? 1 : w) * (far ? -1 : 1)
    const points: Point[] = []
    for (let i = 0; i < rays; i++) {
        const x = Math.floor((i + 0.5) * span / rays)
        const start = (vertical ? x * w : x) + (far ? (depth - 1) * -step : 0)
        for (let j = 2; j < depth / 2; j++) {
            const p = start + j * step
            const diff = gray[p] + gray[p + step] - gray[p - step] - gray[p - 2 * step]
            if (Math.abs(diff) < 50) continue
            points.push({ x, y: far ? depth - j : j })
            break
        }
    }
    let best: Point[] = []
    for (let i = 0; i < points.length; i += 3) {
        const a = points[i]
        for (let j = i + 6; j < points.length; j += 3) {
            const b = points[j]
            const slope = (b.y - a.y) / (b.x - a.x)
            if (Math.abs(slope) > 0.45) continue
            const inliers = points.filter(p => Math.abs(a.y + (p.x - a.x) * slope - p.y) <= 2)
            if (inliers.length > best.length) best = inliers
        }
    }
    if (best.length < 10) return null
    const meanX = best.reduce((sum, p) => sum + p.x, 0) / best.length
    const meanY = best.reduce((sum, p) => sum + p.y, 0) / best.length
    const slope = best.reduce((sum, p) => sum + (p.x - meanX) * (p.y - meanY), 0)
        / best.reduce((sum, p) => sum + (p.x - meanX) ** 2, 0)
    return { slope, offset: meanY - slope * meanX, support: best.length * span / rays }
}

function distance(a: Point, b: Point) {
    return Math.hypot(a.x - b.x, a.y - b.y)
}

function detect(gray: Uint8Array, w: number, h: number): Corners | null {
    const left = edge(gray, w, h, true, false)
    const right = edge(gray, w, h, true, true)
    const top = edge(gray, w, h, false, false)
    const bottom = edge(gray, w, h, false, true)
    if (!left || !right || !top || !bottom) return null
    const cross = (v: Edge, u: Edge) => {
        const x = (v.offset + v.slope * u.offset) / (1 - v.slope * u.slope)
        return { x, y: u.offset + u.slope * x }
    }
    const quad: Corners = [cross(left, top), cross(right, top), cross(right, bottom), cross(left, bottom)]
    if (quad.some(p => p.x < 2 || p.y < 2 || p.x > w - 2 || p.y > h - 2)) return null
    const [a, b, c, d] = quad
    if (a.x >= b.x || d.x >= c.x || a.y >= d.y || b.y >= c.y) return null
    const lengths = quad.map((p, i) => distance(p, quad[(i + 1) % 4]))
    const aspect = (lengths[0] + lengths[2]) / (lengths[1] + lengths[3])
    if (aspect < 1.12 || aspect > 2.05 || lengths.some((length, i) =>
        length < 40 || length > 1.35 * lengths[(i + 2) % 4]
        || [top, right, bottom, left][i].support < length * 0.55)) return null
    return quad
}

// These estimates guide capture only. No coordinates or scores go to the server.
export function inspectFrame(rgba: Uint8ClampedArray, w: number, h: number, sourceWidth: number): Reading {
    const gray = new Uint8Array(w * h)
    let light = 0
    for (let i = 0; i < gray.length; i++) {
        gray[i] = (rgba[i * 4] * 3 + rgba[i * 4 + 1] * 6 + rgba[i * 4 + 2]) / 10
        light += gray[i]
    }
    const quad = detect(gray, w, h)
    if (!quad) return {
        corners: null, sharpness: 0,
        hint: light < 55 * gray.length ? 'Add more light' : 'Show all four corners against a plain background',
    }
    const corners = quad.map(p => ({ x: p.x / w, y: p.y / h })) as Corners
    const [a, b, c, d] = quad
    const width = (distance(a, b) + distance(c, d)) / 2
    const height = (distance(a, d) + distance(b, c)) / 2
    if (sourceWidth < 600) {
        return { corners, hint: 'Turn your phone sideways or upload a larger photo', sharpness: 0 }
    }
    if (Math.max(width / w, height / h) < 0.76 || width * sourceWidth / w < 600) {
        return { corners, hint: 'Move closer and keep all corners visible', sharpness: 0 }
    }
    if (Math.abs(a.y - b.y) > 0.13 * width || Math.abs(distance(a, b) - distance(c, d)) > width * 0.15
        || Math.abs(distance(a, d) - distance(b, c)) > height * 0.15) {
        return { corners, hint: 'Hold the camera directly above the ID', sharpness: 0 }
    }

    // Measure separate text bands. The high-contrast portrait, signature
    // and QR must not outweigh blurred names in the frame selection.
    let sum = 0, count = 0
    const bands = Array.from({ length: 5 }, () => ({ total: 0, detail: 0, edges: 0 }))
    const tiles = new Uint32Array(8 * 6)
    const pixels = new Uint32Array(tiles.length)
    for (let row = 0; row < height * 0.88; row++) {
        const v = 0.06 + row / height
        const x0 = a.x + v * (d.x - a.x), y0 = a.y + v * (d.y - a.y)
        const dx = b.x + v * (c.x - b.x) - x0, dy = b.y + v * (c.y - b.y) - y0
        for (let col = 0; col < width * 0.88; col++) {
            const u = 0.06 + col / width
            const p = Math.round(y0 + dy * u) * w + Math.round(x0 + dx * u)
            const l = gray[p]
            const tile = Math.floor(v * 6) * 8 + Math.floor(u * 8)
            pixels[tile]++
            if (l >= 250) tiles[tile]++
            sum += l
            const laplace = 4 * l - gray[p - 1] - gray[p + 1] - gray[p - w] - gray[p + w]
            // The printed ePhilID has a dense code above the lower name rows.
            // Other supported IDs have their details in the middle column.
            let band = -1
            if (u > 0.52 && u < 0.85 && v < 0.24) band = 0
            else if (u > 0.38 && u < 0.66 && v >= 0.28 && v < 0.74) band = v < 0.5 ? 1 : 2
            else if (u < 0.38 && v >= 0.65) band = v < 0.8 ? 3 : 4
            if (band >= 0) {
                const area = bands[band]
                area.total++
                area.detail += Math.min(laplace * laplace, 10000)
                if (Math.abs(laplace) > 55) area.edges++
            }
            count++
        }
    }
    const paper = bands[0].edges > bands[0].total * 0.25
    const focus = (i: number) => bands[i].detail / Math.max(1, bands[i].total)
    const top = focus(paper ? 3 : 1), bottom = focus(paper ? 4 : 2)
    const sharpness = Math.sqrt(top * bottom)
    const clipped = tiles.filter((n, i) => n > pixels[i] * 0.75).length
    let hint = null
    if (sum / count < 80) hint = 'Add more light'
    else if (sum / count > 248 || (clipped > 0 && clipped <= 8 && sum / count < 221)) {
        hint = 'Tilt slightly to reduce glare'
    } else if (sharpness < 130 || Math.min(top, bottom) < 55) hint = 'Hold still and let the camera focus on the text'
    return { corners, hint, sharpness }
}

export function guideCorners(aspect: number): Corners {
    const dx = Math.min(0.45, 0.45 * 1.55 / aspect)
    const dy = dx * aspect / 1.55
    return [{ x: 0.5 - dx, y: 0.5 - dy }, { x: 0.5 + dx, y: 0.5 - dy },
        { x: 0.5 + dx, y: 0.5 + dy }, { x: 0.5 - dx, y: 0.5 + dy }]
}

export function createBurst() {
    let anchor: Corners | null = null
    let frames = 0
    let best = -1
    return ({ corners, hint, sharpness }: Reading) => {
        const start = anchor
        if (hint || !corners || !start || corners.some((p, i) => distance(p, start[i]) > 0.018)) {
            anchor = hint ? null : corners
            frames = 0
            best = -1
        }
        if (anchor) frames++
        const save = frames >= 3 && sharpness > best
        if (save) best = sharpness
        return { save, done: frames >= 6, hint: hint ?? (frames >= 3 ? 'Capturing automatically…' : 'Hold steady') }
    }
}
