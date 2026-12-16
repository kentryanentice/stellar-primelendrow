import { apiFetch } from '../apiFetch'

type User = {
    id: string
    username: string
    email: string
    role: string
    created_at: number
    expires_at: number
}

const API = import.meta.env.VITE_API_URL ?? ''
const enc = new TextEncoder()

const b64 = (x: ArrayBuffer | Uint8Array) => {
    const bytes = x instanceof Uint8Array ? x : new Uint8Array(x)
    return btoa(String.fromCharCode(...bytes))
}

/** Signs the payload with a fresh Ed25519 key and posts the envelope. */
async function signed(path: string, data: object) {
    const key = await crypto.subtle.generateKey({ name: 'Ed25519' } as AlgorithmIdentifier, true, ['sign', 'verify']) as CryptoKeyPair
    const body = enc.encode(JSON.stringify({ ...data, nonce: crypto.randomUUID(), ingress_expiry: Date.now() + 120000 }))
    const res = await apiFetch(`${API}${path}`, {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
            payload: b64(body),
            pubkey: b64(await crypto.subtle.exportKey('raw', key.publicKey)),
            signature: b64(await crypto.subtle.sign('Ed25519', key.privateKey, body)),
        }),
    })
    if (!res.ok) throw new Error(await res.text())
    return res
}

/** Login/verify establish a session, so the response carries a fresh CSRF token alongside the user. */
async function signedSession(path: string, data: object) {
    const res = await signed(path, data)
    return { user: await res.json() as User, csrfToken: res.headers.get('x-csrf-token') }
}

/** Signed in, or — on a browser that hasn't confirmed this account in 7 days — a code was emailed first. */
export type LoginResult = { user: User; csrfToken: string | null } | { challenge: string }

export async function loginRequest(email: string, password: string, theme: string): Promise<LoginResult> {
    const res = await signed('/auth/login', { email, password, theme })
    // 202: the password was right, but this browser has to enter the emailed code.
    if (res.status === 202) return { challenge: (await res.json() as { challenge: string }).challenge }
    return { user: await res.json() as User, csrfToken: res.headers.get('x-csrf-token') }
}
export const loginCodeRequest = (challenge: string, code: string) => signedSession('/auth/login/verify', { challenge, code })
export const loginResendRequest = (challenge: string, theme: string) => signed('/auth/login/resend', { challenge, theme })
export const registerRequest = (name: string, email: string, password: string, theme: string) => signed('/auth/register', { name, email, password, theme })
export const verifyRequest = (email: string, code: string) => signedSession('/auth/verify', { email, code })
export const resetRequest = (email: string, theme: string) => signed('/auth/password-reset/request', { email, theme })
export const resetConfirmRequest = (email: string, code: string, password: string) => signed('/auth/password-reset/confirm', { email, code, password })
