import { useCallback, useEffect, useEffectEvent, useRef, useState, type ChangeEvent } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { apiFetch } from '../../functions/apiFetch'
import { clearKycDraft } from '../../functions/draftCleanup'
import type { RegistryStatus } from '../../functions/creditIdentity'
import { fileToDataUrl, idPhoto } from '../../functions/KYC/image'
import { CONNECT_CANCELLED, SIGN_CANCELLED, connectVarial, disconnectVarial, signChallenge } from '../../functions/Wallet/wallet'
import { followPoses } from './faceCamera'
import { watchDocument, type DocumentGuide } from './documentCamera'
import type { Burst, Guidance, Prompt } from './faceChallenge'

export type KYCStep = 1 | 2 | 3 | 4 | 5 | 6
type Camera = 'id' | 'selfie'
type Mode = 'local' | 'signed' | 'service' | 'testnet'
type Attestation = { payload: string, signature: string }
type Scan = {
    paper_ephilid: boolean
    verification_mode: Mode
    attempt: string
    receipt: string
    turn?: 'left' | 'right'
    prompt: 'front' | null
    expires_at: number
    expires_in?: number
    identity: {
        id_type: 'philsys' | 'passport' | 'drivers-license'
        first_name: string
        middle_name: string
        last_name: string
        id_number: string
        dob: string
        expiry?: string
    }
}
type Proof = { message: string, expires_at: number, expires_in?: number, activation_eligible: boolean }
type ScanIssue = {
    id_type: Scan['identity']['id_type'] | null
    message: string
    fields_read: string[]
}

function scanIssueFrom(text: string): ScanIssue | null {
    try {
        const issue = JSON.parse(text)
        if (![null, 'philsys', 'passport', 'drivers-license'].includes(issue.id_type)
            || typeof issue.message !== 'string' || issue.message.length > 240
            || !Array.isArray(issue.fields_read)
            || !issue.fields_read.every((label: string) => ['Name', 'ID number', 'Date of birth', 'Expiry date'].includes(label))) return null
        return issue
    } catch { return null }
}

/**
 * When this step ends, on this phone's own clock. That clock can be minutes
 * off, so count from the seconds the engine says are left. An engine from
 * before `expires_in` sends only its own time.
 */
function endsAt({ expires_at, expires_in }: { expires_at: number, expires_in?: number }) {
    return expires_in === undefined ? expires_at : Math.floor(Date.now() / 1000) + expires_in
}

const API = import.meta.env.VITE_API_URL ?? ''

/**
 * Mirrors lr_engine::api::wallets::UNAVAILABLE_ADDRESS. The engine rolls the
 * whole submit back on this refusal, so the verified attempt stays usable
 * with another wallet.
 */
const ADDRESS_UNAVAILABLE = 'This wallet address can\'t be linked to your account'

async function readStatus(signal: AbortSignal) {
    const res = await apiFetch(`${API}/kyc/status`, { credentials: 'include', cache: 'no-store', signal })
    if (!res.ok) throw new Error('Unable to check verification status')
    return res.json() as Promise<{
        verification_mode: Mode | null, registry: RegistryStatus | null, status: string
    }>
}

export default function useEnrollment() {
    const { user, csrfToken } = useSession()
    const toast = useToast()
    const [step, setStep] = useState<KYCStep>(1)
    const [mode, setMode] = useState<Mode | 'loading' | 'unavailable'>('loading')
    const [activated, setActivated] = useState(false)
    const [pending, setPending] = useState(false)
    const [canRenew, setCanRenew] = useState(false)
    // The confirmed revision when this page loaded. Above 0, this is a renewal.
    const [revision, setRevision] = useState(0)
    const [busy, setBusy] = useState<'upload' | 'scan' | 'verify' | 'wallet' | 'sign' | 'submit' | null>(null)
    const [idImageUrl, setImage] = useState<string | null>(null)
    const [idFileName, setFile] = useState('')
    const [scan, setScan] = useState<Scan | null>(null)
    const [scanIssue, setScanIssue] = useState<ScanIssue | null>(null)
    const [captures, setCaptures] = useState<string[]>([])
    const [attestation, setAttestation] = useState<Attestation | null>(null)
    const [proof, setProof] = useState<Proof | null>(null)
    const [walletAddress, setWallet] = useState<string | null>(null)
    const [cameraTarget, setCamera] = useState<Camera | null>(null)
    const [guidance, setGuidance] = useState<Guidance | null>(null)
    const [documentGuide, setDocumentGuide] = useState<DocumentGuide | null>(null)
    const manualCapture = useRef<(() => void) | null>(null)
    const captureStarted = useRef(false)
    const activeCheck = useRef<AbortController | null>(null)
    const videoRef = useRef<HTMLVideoElement>(null)
    const stream = useRef<MediaStream | null>(null)
    const generation = useRef(0)
    const mounted = useRef(true)

    const stop = useCallback(() => {
        generation.current++
        activeCheck.current?.abort()
        activeCheck.current = null
        stream.current?.getTracks().forEach(t => t.stop())
        stream.current = null
    }, [])
    const closeCamera = useCallback(() => {
        stop()
        // Once a prompt leaves this tab the server may already have consumed it.
        // Keep the ID in memory for a fresh scan, discard all stale evidence.
        if (captureStarted.current) {
            captureStarted.current = false
            setScan(null)
            setStep(2)
        }
        setCamera(null)
        setDocumentGuide(null)
        setGuidance(null)
        setCaptures([])
        setAttestation(null)
    }, [stop])
    const resetId = useCallback(() => {
        closeCamera()
        setImage(null)
        setFile('')
        setScan(null)
        setScanIssue(null)
        setProof(null)
        setWallet(null)
        setStep(1)
    }, [closeCamera])

    useEffect(() => {
        mounted.current = true
        void clearKycDraft()
        const request = new AbortController()
        if (user?.role === 'Pending' || user?.role === 'User') {
            readStatus(request.signal)
                .then(({ verification_mode: value, registry }) => {
                    if (!request.signal.aborted) {
                        setCanRenew(!!registry && (value === 'signed' || value === 'service' || value === 'testnet'))
                        setRevision(registry?.revision ?? 0)
                        if (registry?.pending) {
                            setPending(true)
                            setStep(6)
                        }
                        setMode(value === 'local' || value === 'service' || value === 'signed' || value === 'testnet' ? value : 'unavailable')
                    }
                })
                .catch(() => { if (!request.signal.aborted) setMode('unavailable') })
        }
        return () => {
            mounted.current = false
            request.abort()
            stop()
        }
    }, [stop, user?.role])
    useEffect(() => {
        if (!pending) return
        const request = new AbortController()
        let timer: number
        const poll = async () => {
            try {
                const { registry, status } = await readStatus(request.signal)
                if (request.signal.aborted) return
                if (registry && !registry.pending) {
                    setPending(false)
                    if (status === 'approved' && registry.current && !registry.last_failed) {
                        setActivated(true)
                        window.dispatchEvent(new Event('session:refresh'))
                    } else {
                        setStep(1)
                        toast.error('Registration was not confirmed. Please verify again.')
                    }
                    return
                }
            } catch { /* An unavailable status endpoint cannot confirm an identity. */ }
            if (!request.signal.aborted) timer = window.setTimeout(poll, 5000)
        }
        timer = window.setTimeout(poll, 2000)
        return () => { request.abort(); window.clearTimeout(timer) }
    }, [pending, toast])
    useEffect(() => {
        if (cameraTarget && videoRef.current) videoRef.current.srcObject = stream.current
    }, [cameraTarget])
    const faceReady = useEffectEvent((photos: string[], receipt: string) => {
        captureStarted.current = false
        stop()
        setCamera(null)
        setGuidance(null)
        setCaptures(photos)
        setScan(current => current && { ...current, receipt })
        void verifyFrames(photos, receipt)
    })
    const sendMovement = useEffectEvent(async (attempt: string, receipt: string, frames: Burst, signal: AbortSignal) => {
        captureStarted.current = true
        for (let retry = 0; ; retry++) {
            signal.throwIfAborted()
            try {
                return await post<Prompt>('capture', { attempt, receipt, frames }, signal)
            } catch (error) {
                if (!(error instanceof Error && error.cause === 429) || retry >= 2) throw error
                await new Promise(resolve => window.setTimeout(resolve, 750 * (retry + 1)))
            }
        }
    })
    const cameraStopped = useEffectEvent((message: string) => {
        closeCamera()
        toast.error(message)
    })
    const documentReady = useEffectEvent((image: string) => {
        setImage(image)
        setFile('')
        closeCamera()
    })

    useEffect(() => {
        const video = videoRef.current
        if (cameraTarget !== 'id' || !video) return
        const controller = new AbortController()
        activeCheck.current = controller
        manualCapture.current = watchDocument(video, controller.signal, setDocumentGuide,
            image => documentReady(image), message => cameraStopped(message))
        return () => {
            controller.abort()
            manualCapture.current = null
        }
    }, [cameraTarget])

    useEffect(() => {
        const video = videoRef.current
        if (cameraTarget !== 'selfie' || !video || !scan || scan.verification_mode === 'signed') return
        const controller = new AbortController()
        activeCheck.current = controller
        const { signal } = controller
        const cancel = (message: string) => {
            if (!signal.aborted) cameraStopped(message)
        }
        const timer = window.setTimeout(() => cancel('Face check timed out. Try again in brighter light.'), 60_000)
        document.addEventListener('visibilitychange', () => {
            if (document.hidden) cancel('Camera stopped when you left the page. Start the face check again.')
        }, { signal })
        stream.current?.getVideoTracks().forEach(track => {
            track.addEventListener('ended', () => cancel('Camera disconnected. Start the face check again.'), { signal })
        })
        void followPoses(video, scan.receipt, signal, setGuidance,
            (receipt, frames) => sendMovement(scan.attempt, receipt, frames, signal))
            .then(({ photos, receipt }) => { if (!signal.aborted) faceReady(photos, receipt) })
            .catch(error => cancel(captureStarted.current && error instanceof Error
                ? error.message : 'Couldn’t start face detection. Check your connection and try again.'))
        return () => {
            window.clearTimeout(timer)
            controller.abort()
        }
    }, [cameraTarget, scan])

    const expires = proof?.expires_at ?? scan?.expires_at
    useEffect(() => {
        if (!expires && !idImageUrl) return
        const timer = window.setTimeout(() => {
            resetId()
            toast.error('Verification expired. Please scan your ID again.')
        }, expires ? Math.max(0, expires * 1000 - Date.now()) : 300_000)
        return () => clearTimeout(timer)
    }, [expires, idImageUrl, resetId, toast])

    async function post<T>(path: string, data: unknown, signal?: AbortSignal): Promise<T> {
        const res = await apiFetch(`${API}/kyc/${path}`, {
            method: 'POST', credentials: 'include', cache: 'no-store',
            headers: { 'Content-Type': 'application/json', ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}) },
            body: JSON.stringify(data), signal,
        })
        if (!res.ok) {
            if (path === 'submit' && res.status === 503) {
                throw new Error('Registration is temporarily unavailable. Try signing again before the timer expires.', { cause: 503 })
            }
            if (res.status === 429 && (path === 'verify' || path === 'capture')) throw new Error('Verification is busy. Please try again shortly.', { cause: 429 })
            const message = await res.text()
            if (path === 'scan' && res.status === 422) {
                const issue = scanIssueFrom(message)
                if (issue) {
                    setScanIssue(issue)
                    throw new Error(issue.message, { cause: 422 })
                }
            }
            // finish() decides from the status whether the attempt survived.
            throw new Error(message && message.length < 200 ? message : 'Unable to verify. Please try again.',
                path === 'submit' ? { cause: res.status } : undefined)
        }
        return res.json()
    }

    async function openCamera(target: Camera) {
        if (busy || (target === 'selfie' && (!scan || proof || mode === 'signed'))) return
        closeCamera()
        const request = generation.current
        try {
            const media = await navigator.mediaDevices.getUserMedia({
                video: target === 'id'
                    ? { facingMode: 'environment', width: { ideal: 2560 }, height: { ideal: 1440 } }
                    : { facingMode: 'user', width: { ideal: 1920 }, height: { ideal: 1080 } },
                audio: false,
            })
            if (generation.current !== request || document.hidden) {
                media.getTracks().forEach(t => t.stop())
                return
            }
            stream.current = media
            setCamera(target)
        } catch {
            if (generation.current === request) toast.error('Allow camera access and try again.')
        }
    }

    async function handleIdFile(file?: File) {
        if (!file || busy) return
        // The signed capture app hashes this same file, so that mode never sends a reduced copy.
        const limit = mode === 'signed' ? 8 : 40
        if (file.size > limit * 1024 * 1024 || !['image/jpeg', 'image/png', 'image/webp'].includes(file.type)) {
            toast.error(`Choose a JPEG, PNG or WebP up to ${limit} MB.`)
            return
        }
        setBusy('upload')
        closeCamera()
        try {
            setImage(await (mode === 'signed' ? fileToDataUrl(file) : idPhoto(file)))
            setFile(file.name)
        } catch {
            toast.error('Unable to read this image.')
        } finally { setBusy(null) }
    }

    async function importSignedCapture(e: ChangeEvent<HTMLInputElement>) {
        const file = e.target.files?.[0]
        e.target.value = ''
        if (mode !== 'signed' || busy || !file || !scan) return
        closeCamera()
        setBusy('upload')
        const request = generation.current
        try {
            if (file.size > 9 * 1024 * 1024) throw new Error()
            const bundle = JSON.parse(await file.text())
            if (request !== generation.current) return
            const { captures: frames, attestation: signed } = bundle
            if (bundle.attempt !== scan.attempt || !Array.isArray(frames) || frames.length !== 3
                || !frames.every(frame => typeof frame === 'string' && frame.length > 0)
                || typeof signed?.payload !== 'string' || typeof signed?.signature !== 'string') {
                throw new Error()
            }
            setCaptures(frames)
            setAttestation({ payload: signed.payload, signature: signed.signature })
        } catch {
            toast.error('Select a signed capture file for this attempt.')
        } finally { setBusy(null) }
    }

    const maxStep: KYCStep = proof ? 5 : scan ? 3 : idImageUrl ? 2 : 1
    function goToStep(n: KYCStep) {
        if (busy || n > maxStep || n === step) return
        const needsRescan = captureStarted.current || (mode !== 'signed' && captures.length === 3 && !proof)
        closeCamera()
        if (needsRescan && n !== 1) { setScan(null); setStep(2); return }
        if (n === 1 && (scan || scanIssue)) { resetId(); return }
        setStep(n)
    }

    async function scanId() {
        if (busy || !idImageUrl || scanIssue) return
        setBusy('scan')
        const request = generation.current
        try {
            const result = await post<Scan>('scan', { id_image: idImageUrl })
            if (request !== generation.current) return
            if (result.verification_mode !== mode || !result.receipt ||
                (mode === 'signed' ? !['left', 'right'].includes(result.turn ?? '') : result.prompt !== 'front')) {
                throw new Error('Verification settings changed. Reload this page.')
            }
            setScan({ ...result, expires_at: endsAt(result) })
        } catch (e) {
            if (!(e instanceof Error && e.cause === 422)) toast.error(e instanceof Error ? e.message : 'Could not scan your ID.')
        } finally { setBusy(null) }
    }

    async function verifyFrames(frames: string[], receipt = scan?.receipt) {
        if (busy || !scan || proof || frames.length !== 3 || !idImageUrl) return
        setStep(4)
        setBusy('verify')
        const request = generation.current
        try {
            const result = await post<Proof>('verify', {
                attempt: scan.attempt, receipt, id_image: idImageUrl, captures: frames,
                ...(attestation ? { attestation } : {}),
            })
            if (request !== generation.current) return
            if (result.activation_eligible !== (mode !== 'local')) throw new Error('Verification settings changed. Reload this page.')
            setProof({ ...result, expires_at: endsAt(result) })
            setScan({ ...scan, receipt: '' })
            setImage(null)
            setFile('')
            setCaptures([])
            setAttestation(null)
        } catch (e) {
            if (e instanceof Error && e.cause === 429) setStep(3)
            else resetId()
            toast.error(e instanceof Error ? e.message : 'Could not verify your identity.')
        } finally { setBusy(null) }
    }

    async function connectWallet() {
        if (busy || !proof) return
        setBusy('wallet')
        const request = generation.current
        try {
            const result = await connectVarial()
            if (request !== generation.current) return
            if ('address' in result) setWallet(result.address)
            else if (result.error !== CONNECT_CANCELLED) toast.error(result.error)
        } catch { toast.error('Unable to connect wallet.') }
        finally { setBusy(null) }
    }

    // A lost reply can hide a submit that went through: a registration is
    // pending, or was confirmed since this page loaded. The confirmation
    // screen takes over from there.
    async function recoverSubmission() {
        try {
            const { registry } = await readStatus(AbortSignal.timeout(10_000))
            if (!mounted.current || !registry) return false
            if (!registry.pending && registry.revision <= revision) return false
            setPending(true)
            resetId()
            setStep(6)
            return true
        } catch { return false }
    }

    async function finish() {
        if (busy || step !== 5 || !proof || !scan || !walletAddress) return
        setBusy('sign')
        const request = generation.current
        try {
            const signed = await signChallenge(proof.message, walletAddress)
            if (!mounted.current || request !== generation.current) return
            if ('error' in signed) {
                // Nothing was submitted, so the verified attempt is still valid.
                if (signed.error === SIGN_CANCELLED) toast.info('Signature cancelled. You can sign again before the timer runs out.')
                else toast.error(signed.error)
                return
            }
            setBusy('submit')
            const result = await post<{ activated: boolean, registry_pending: boolean }>('submit', {
                attempt: scan.attempt, wallet_address: walletAddress, wallet_signature: signed.signature,
            })
            if (!mounted.current) return
            if (result.activated !== false || result.registry_pending !== proof.activation_eligible) {
                throw new Error('Check your account status in Settings.', { cause: 'settings' })
            }
            setPending(result.registry_pending)
            resetId()
            setStep(6)
        } catch (e) {
            if (!mounted.current) return
            const cause = e instanceof Error ? e.cause : undefined
            const status = typeof cause === 'number' ? cause : null
            // A thrown fetch or an unreadable body leaves no status at all.
            const lostReply = status === null ? cause === undefined : status >= 500 && status !== 503
            const message = e instanceof Error ? e.message : 'Could not link your wallet. Check your status in Settings.'
            if (status === 503) {
                toast.error(message)
            } else if (status === 409 && message === ADDRESS_UNAVAILABLE) {
                // Refused before anything was saved. Keep the verification and
                // let the member choose another wallet.
                setWallet(null)
                void disconnectVarial()
                toast.error(`${message}. Choose another wallet.`)
            } else {
                // No usable reply, or an attempt that is already spent. Look up
                // what happened before asking for a signature or a rescan.
                const recovered = (lostReply || status === 409) && await recoverSubmission()
                if (recovered || !mounted.current) return
                if (lostReply) {
                    toast.error('Couldn’t confirm the submission. Sign again before the timer runs out.')
                } else {
                    resetId()
                    toast.error(message)
                }
            }
        } finally { setBusy(null) }
    }

    return {
        step, maxStep, goToStep, busy, scan, scanIssue, proof, captures, mode, activated, pending, canRenew, renewing: revision > 0, importSignedCapture,
        canContinue: !busy && step < maxStep, advance: () => goToStep((step + 1) as KYCStep),
        back: () => goToStep((step - 1) as KYCStep), finish, scanId, compareFaces: () => verifyFrames(captures),
        cameraTarget, videoRef, openCamera, closeCamera, captureId: () => manualCapture.current?.(), documentGuide, guidance,
        idImageUrl, idFileName, idSource: idFileName ? 'upload' : 'camera', handleIdFile, resetId,
        walletAddress, walletConnecting: busy === 'wallet', connectWallet,
        disconnectWallet: () => { setWallet(null); void disconnectVarial() },
    }
}
