import { useCallback, useEffect, useState } from 'react'
import { useToast } from '../../providers/useToast'
import { CONNECT_CANCELLED, connectVarial, currentWallet, type ConnectResult } from './wallet'

const REREAD_MS = 3000

/**
 * The account the member's wallet app is on, for display. A wallet doesn't
 * tell the page when the member switches accounts, so it is read again every
 * few seconds while it is on screen. `wallet` is undefined until the first
 * read and null when there is nothing to show without asking for access.
 */
export default function useConnectedWallet() {
    const toast = useToast()
    const [wallet, setWallet] = useState<ConnectResult | null>()
    const [connecting, setConnecting] = useState(false)

    useEffect(() => {
        let stopped = false
        let timer: ReturnType<typeof setTimeout> | undefined
        const read = async () => {
            const found = await currentWallet().catch(() => null)
            if (stopped) return
            setWallet(found)
            timer = setTimeout(read, REREAD_MS)
        }
        void read()
        return () => {
            stopped = true
            clearTimeout(timer)
        }
    }, [])

    const connect = useCallback(async () => {
        setConnecting(true)
        const result = await connectVarial()
        if ('address' in result) setWallet(result)
        else if (result.error !== CONNECT_CANCELLED) toast.error(result.error)
        setConnecting(false)
    }, [toast])

    return { wallet, connect, connecting }
}
