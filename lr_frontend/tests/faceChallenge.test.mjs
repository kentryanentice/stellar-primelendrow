import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import ts from 'typescript'

const source = await readFile(new URL('../src/elements/KYC/faceChallenge.ts', import.meta.url), 'utf8')
const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
})
const { captureArea, createMovement, createHold, faceHint, validNext } =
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

test('each prompt needs fresh motion, a stable hold and the last server-accepted anchor', () => {
    for (const order of [['front','left','right','front'], ['front','right','front','left','front']]) {
        let previous
        let time = 0
        for (const target of order) {
            const step = createMovement(target, previous)
            const feed = face => {
                time += 0.2
                return step(time, [face], () => 'image-' + time)
            }
            if (previous) {
                const noseX = (poses[target].noseX + 320 + 100 * previous.offset) / 2
                assert.ok(feed({ ...portrait, noseX }).guidance)
            }
            let result
            for (let i = 0; i < (previous ? 3 : 5); i++) {
                result = feed(poses[target])
                assert.equal(step(time, [poses[target]], () => assert.fail()), null)
            }
            assert.equal(result.frames.length, 5)
            assert.equal(new Set(result.frames).size, 5)
            if (previous) assert.equal(result.frames[0], previous.image)
            assert.equal(result.frames.at(-1), result.end.image)
            previous = result.end
            assert.equal(feed(poses[target]), null)
        }
    }
})

test('a head that is still turning is not sent until it holds steady', () => {
    for (const [pose, side] of [['left', 1], ['right', -1]]) {
        const step = createMovement(pose, { image: 'anchor', offset: 0 })
        let time = 0
        const feed = offset => {
            time += 0.2
            return step(time, [{ ...portrait, noseX: 320 + 100 * offset * side }], () => `${offset} at ${time}`)
        }
        assert.ok(feed(0.16).guidance)
        // Far enough and held long enough, but the last three are 0.18 apart.
        // The engine allows 0.16.
        for (const offset of [0.28, 0.37, 0.46]) assert.equal(feed(offset).guidance?.holding, true)
        const { frames } = feed(0.47)
        assert.deepEqual(frames.slice(1).map(Number.parseFloat), [0.16, 0.37, 0.46, 0.47])
    }
})

test('a snap between stills, repeated frames and lost tracking cannot finish', () => {
    const step = createMovement('left', { image: 'anchor', offset: 0 })
    for (let i = 0; i < 5; i++) assert.ok(step(i/10, [poses.left], () => 'no motion').guidance)
    step(0.6, [{ ...portrait, noseX: 335 }], () => 'motion')
    step(0.7, [], () => assert.fail())
    for (let i = 8; i < 14; i++) assert.ok(step(i/10, [poses.left], () => 'lost').guidance)
    const paused = createMovement('front')
    for (let i = 0; i < 8; i++) assert.ok(paused(i/10, [portrait], () => 'same').guidance)
})

test('only a fresh receipt and a valid next prompt can continue camera access', () => {
    for (const prompts of [
        ['front','left','right','front'], ['front','right','left','front'],
        ['front','left','front','right','front'], ['front','right','front','left','front'],
    ]) {
        for (let i = 1; i <= prompts.length; i++) {
            const history = prompts.slice(0,i)
            const prompt = prompts[i] ?? null
            assert.equal(validNext(history, 'old', { prompt, receipt: 'new' }), true)
            assert.equal(validNext(history, 'old', { prompt, receipt: 'old' }), false)
            assert.equal(validNext(history, 'old', { prompt: history.at(-1), receipt: 'new' }), false)
            if (i !== prompts.length) assert.equal(validNext(history, 'old', { prompt: null, receipt: 'new' }), false)
        }
    }
    for (const reply of [null, {}, { prompt: 'front' }, { prompt: 'up', receipt: 'new' }]) {
        assert.equal(validNext(['front'], 'old', reply), false)
    }
})

test('preview and captured pixels use the same center crop', () => {
    assert.deepEqual(captureArea(1920,1080), { x: 240, y: 0, w: 1440, h: 1080 })
    assert.deepEqual(captureArea(720,1280), { x: 0, y: 370, w: 720, h: 540 })
})
