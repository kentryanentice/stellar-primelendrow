import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import ts from 'typescript'

const source = await readFile(new URL('../src/elements/KYC/documentFrame.ts', import.meta.url), 'utf8')
const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
})
const { inspectFrame, createBurst, guideCorners } =
    await import(`data:text/javascript;base64,${Buffer.from(outputText).toString('base64')}`)

function sample({ w = 480, h = 270, fill = 0.86, tilt = 0, tone = 204, glare = false, text = true, offset = 0 } = {}) {
    const image = new Uint8ClampedArray(w * h * 4)
    const width = Math.min(w, h * 1.56) * fill
    for (let i = 0; i < w * h; i++) {
        const x = i % w - w / 2 - offset
        const y = Math.floor(i / w) - h / 2 - tilt * x
        let value = 10
        if (Math.abs(x) < width / 2 && Math.abs(y) < width / 3.12) {
            value = text && Math.abs(y % 19) < 3 && Math.abs(x) < width * 0.4 ? 24 : tone
            if (glare && x > 0 && x < width * 0.17 && y > 0 && y < width * 0.15) value = 255
        }
        image.fill(value, i * 4, i * 4 + 3)
    }
    return inspectFrame(image, w, h, w * 4)
}

test('finds a landscape card in both orientations with modest skew', () => {
    for (const input of [{ tilt: 0.05 }, { w: 270, h: 480, tilt: -0.09 }]) {
        const frame = sample(input)
        assert.equal(frame.hint, null)
        assert.equal(frame.corners.length, 4)
        assert.ok(frame.corners[0].x < frame.corners[1].x)
        assert.ok(frame.corners[1].y < frame.corners[2].y)
    }
})

test('prompts for missing edges, a small card, low light, glare and no interior detail', () => {
    assert.equal(sample({ offset: 128 }).corners, null)
    assert.match(sample({ fill: 0.58 }).hint, /closer/)
    assert.match(sample({ tone: 67 }).hint, /light/)
    assert.match(sample({ glare: true }).hint, /glare/)
    assert.match(sample({ text: false }).hint, /focus/)
    assert.match(sample({ fill: 0 }).hint, /light/)
    assert.match(sample({ fill: 0.77, tilt: 0.14 }).hint, /directly above/)
    assert.match(sample({ w: 144, h: 256 }).hint, /sideways/)
})

test('waits for a steady frame and selects the sharpest of four candidates', () => {
    const burst = createBurst()
    const corners = guideCorners(1.6)
    const results = [800, 900, 300, 700, 450, 500].map(sharpness => burst({ corners, hint: null, sharpness }))
    assert.deepEqual(results.map(r => r.save), [false, false, true, true, false, false])
    assert.deepEqual(results.map(r => r.done), [false, false, false, false, false, true])
})

test('motion or lost focus discards the previous winner', () => {
    const burst = createBurst()
    const good = sample()
    for (let i = 0; i < 5; i++) burst(good)
    const moved = sample({ offset: 13 })
    assert.equal(burst(moved).done, false)
    burst(moved)
    assert.equal(burst({ ...moved, sharpness: 140 }).save, true)
    assert.equal(burst(sample({ text: false })).save, false)
    assert.equal(burst(moved).save, false)
})
