import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import ts from 'typescript'

const source = await readFile(new URL('../src/elements/KYC/faceChallenge.ts', import.meta.url), 'utf8')
const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
})
const { captureArea, createChallenge, createHold, faceHint, isBrowserPlan } =
    await import(`data:text/javascript;base64,${Buffer.from(outputText).toString('base64')}`)

const portrait = {
    x: 210, y: 100, w: 220, h: 280, score: 0.96,
    eyeX: 270, eyeY: 190, otherX: 370, otherY: 190, noseX: 320, noseY: 240,
}
const poses = {
    left: { ...portrait, noseX: 350 },
    right: { ...portrait, noseX: 290 },
    front: portrait,
}

test('the unmirrored camera follows the applicant’s left and right', () => {
    assert.equal(faceHint([poses.left], 'left'), null)
    assert.equal(faceHint([poses.right], 'right'), null)
    assert.equal(faceHint([portrait], 'front'), null)
    assert.ok(faceHint([poses.left], 'right'))
    assert.ok(faceHint([poses.right], 'front'))
})

test('poor alignment, multiple people, missing and unusable detections cannot trigger capture', () => {
    for (const input of [
        [], [portrait, { ...portrait, x: 0 }], [{ ...portrait, score: 0.5 }],
        [{ ...portrait, w: 80 }], [{ ...portrait, noseX: NaN }], [{ ...portrait, x: 10 }],
    ]) assert.ok(faceHint(input, 'front'))
    assert.equal(faceHint([portrait, { ...portrait, x: 211 }], 'front'), null)
})

test('a steady pose needs several fresh frames without gaps or loss', () => {
    const held = createHold()
    for (const time of [0, 0.12, 0.12, 0.12, 1.3, 1.41]) assert.equal(held(time, true), false)
    assert.equal(held(1.62, false), false)
    assert.equal(held(1.8, true), false)
    assert.equal(held(2.0, true), false)
    assert.equal(held(2.2, true), true)
})

test('capture each requested pose once, finish on front, ignore stale and late frames', () => {
    for (const sequence of [['left','right','front'], ['right','left','front']]) {
        const step = createChallenge(sequence)
        const pictures = []
        let time = 0
        let result
        const feed = direction => {
            time += 0.2
            result = step(time, [poses[direction]], () => { pictures.push(direction); return direction })
        }
        for (let i = 0; i < 4; i++) feed(sequence[1])
        assert.equal(pictures.length, 0)
        for (const requested of sequence) {
            for (let i = 0; i < 3; i++) feed(requested)
            assert.equal(step(time, [poses[requested]], () => assert.fail()), null)
        }
        assert.deepEqual(result.photos, sequence)
        assert.deepEqual(pictures, sequence)
        assert.equal(step(time+0.2, [portrait], () => assert.fail()), null)
    }
})

test('malformed and legacy browser challenges stop before capture', () => {
    for (const v of [null, [], ['left','left','front'], ['front','left','front'], ['right','left']]) {
        assert.equal(isBrowserPlan(v), false)
        assert.throws(() => createChallenge(v))
    }
})

test('preview and captured pixels use the same center crop', () => {
    assert.deepEqual(captureArea(1920,1080), { x: 240, y: 0, w: 1440, h: 1080 })
    assert.deepEqual(captureArea(720,1280), { x: 0, y: 370, w: 720, h: 540 })
})
