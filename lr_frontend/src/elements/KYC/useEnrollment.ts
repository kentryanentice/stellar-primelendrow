import { useCallback, useEffect, useEffectEvent, useRef, useState, type ChangeEvent } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { apiFetch } from '../../functions/apiFetch'
import { clearKycDraft } from '../../functions/draftCleanup'
import { fileToDataUrl } from '../../functions/KYC/image'
import { CONNECT_CANCELLED, connectVarial, disconnectVarial, signChallenge } from '../../functions/Wallet/wallet'
import { followPoses } from './faceCamera'
import { watchDocument, type DocumentGuide } from './documentCamera'
import type { Burst, Guidance, Prompt } from './faceChallenge'

export type KYCStep = 1 | 2 | 3 | 4 | 5 | 6
type Camera = 'id' | 'selfie'
type Mode = 'local' | 'signed' | 'service'
type Attestation = { payload: string, signature: string }
type Scan = {
    paper_ephilid: boolean
    verification_mode: Mode
    attempt: string
    receipt: string
    turn?: 'left' | 'right'
    prompt: 'front' | null
    expires_at: number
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
type Proof = { message: string, expires_at: number, activation_eligible: boolean }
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

const API = import.meta.env.VITE_API_URL ?? ''

export default function useEnrollment() {
    const { user, csrfToken, setUser } = useSession()
    const toast = useToast()
    const [step, setStep] = useState<KYCStep>(1)
    const [mode, setMode] = useState<Mode | 'loading' | 'unavailable'>('loading')
    const [activated, setActivated] = useState(false)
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
        if (user?.role === 'Pending') {
            apiFetch(`${API}/kyc/status`, { credentials: 'include', cache: 'no-store', signal: request.signal })
                .then(async response => response.ok && (await response.json()).verification_mode)
                .then(value => {
                    if (!request.signal.aborted) {
                        setMode(value === 'local' || value === 'service' || value === 'signed' ? value : 'unavailable')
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
        if (!expires || busy) return
        const timer = window.setTimeout(() => {
            resetId()
            toast.error('Verification expired. Please scan your ID again.')
        }, Math.max(0, expires * 1000 - Date.now()))
        return () => clearTimeout(timer)
    }, [expires, busy, resetId, toast])

    async function post<T>(path: string, data: unknown, signal?: AbortSignal): Promise<T> {
        const res = await apiFetch(`${API}/kyc/${path}`, {
            method: 'POST', credentials: 'include', cache: 'no-store',
            headers: { 'Content-Type': 'application/json', ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}) },
            body: JSON.stringify(data), signal,
        })
        if (!res.ok) {
            if (res.status === 429 && (path === 'verify' || path === 'capture')) throw new Error('Verification is busy. Please try again shortly.', { cause: 429 })
            const message = await res.text()
            if (path === 'scan' && res.status === 422) {
                const issue = scanIssueFrom(message)
                if (issue) {
                    setScanIssue(issue)
                    throw new Error(issue.message, { cause: 422 })
                }
            }
            throw new Error(message && message.length < 200 ? message : 'Unable to verify. Please try again.')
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
        if (file.size > 8 * 1024 * 1024 || !['image/jpeg', 'image/png', 'image/webp'].includes(file.type)) {
            toast.error('Choose a JPEG, PNG or WebP up to 8 MB.')
            return
        }
        setBusy('upload')
        closeCamera()
        try {
            setImage(await fileToDataUrl(file))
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
        try {
            if (file.size > 9 * 1024 * 1024) throw new Error()
            const bundle = JSON.parse(await file.text())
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
        try {
            const result = await post<Scan>('scan', { id_image: idImageUrl })
            if (result.verification_mode !== mode || !result.receipt ||
                (mode === 'signed' ? !['left', 'right'].includes(result.turn ?? '') : result.prompt !== 'front')) {
                throw new Error('Verification settings changed. Reload this page.')
            }
            setScan(result)
        } catch (e) {
            if (!(e instanceof Error && e.cause === 422)) toast.error(e instanceof Error ? e.message : 'Could not scan your ID.')
        } finally { setBusy(null) }
    }

    async function verifyFrames(frames: string[], receipt = scan?.receipt) {
        if (busy || !scan || proof || frames.length !== 3 || !idImageUrl) return
        setStep(4)
        setBusy('verify')
        try {
            const result = await post<Proof>('verify', {
                attempt: scan.attempt, receipt, id_image: idImageUrl, captures: frames,
                ...(attestation ? { attestation } : {}),
            })
            if (result.activation_eligible !== (mode !== 'local')) throw new Error('Verification settings changed. Reload this page.')
            setProof(result)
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
        try {
            const result = await connectVarial()
            if ('address' in result) setWallet(result.address)
            else if (result.error !== CONNECT_CANCELLED) toast.error(result.error)
        } catch { toast.error('Unable to connect wallet.') }
        finally { setBusy(null) }
    }

    async function finish() {
        if (busy || step !== 5 || !proof || !scan || !walletAddress) return
        setBusy('sign')
        try {
            const signed = await signChallenge(proof.message, walletAddress)
            if (!mounted.current) return
            if ('error' in signed) { toast.error(signed.error); return }
            setBusy('submit')
            const result = await post<{ activated: boolean }>('submit', {
                attempt: scan.attempt, wallet_address: walletAddress, wallet_signature: signed.signature,
            })
            if (!mounted.current) return
            if (result.activated !== proof.activation_eligible) throw new Error('Check your account status in Settings.')
            setActivated(result.activated)
            resetId()
            setStep(6)
            if (result.activated === true) {
                setUser(current => current && current.id === user?.id ? { ...current, role: 'User' } : current)
            }
        } catch (e) {
            resetId()
            toast.error(e instanceof Error ? e.message : 'Could not link your wallet. Check your status in Settings.')
        } finally { setBusy(null) }
    }

    return {
        step, maxStep, goToStep, busy, scan, scanIssue, proof, captures, mode, activated, importSignedCapture,
        canContinue: !busy && step < maxStep, advance: () => goToStep((step + 1) as KYCStep),
        back: () => goToStep((step - 1) as KYCStep), finish, scanId, compareFaces: () => verifyFrames(captures),
        cameraTarget, videoRef, openCamera, closeCamera, captureId: () => manualCapture.current?.(), documentGuide, guidance,
        idImageUrl, idFileName, idSource: idFileName ? 'upload' : 'camera', handleIdFile, resetId,
        walletAddress, walletConnecting: busy === 'wallet', connectWallet,
        disconnectWallet: () => { setWallet(null); void disconnectVarial() },
    }
}
