import { useCallback, useEffect, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { ThemeContext, isTheme } from './useTheme'
import type { Theme } from './useTheme'

const STORAGE_KEY = 'theme'
/** The browser tab's logo, in the same colour as `--plr-logo`. */
const TAB_ICON: Record<Theme, string> = { blue: 'blue', light: 'black', dark: 'white' }

/** What public/theme-init.js already put on <html> before the first paint. */
function initialTheme(): Theme {
    if (typeof document !== 'undefined') {
        const set = document.documentElement.getAttribute('data-theme')
        if (isTheme(set)) return set
    }
    try {
        const stored = localStorage.getItem(STORAGE_KEY)
        if (isTheme(stored)) return stored
    } catch { /* storage blocked: fall back to the default */ }
    return 'blue'
}

type ViewTransitionDocument = Document & { startViewTransition?: (cb: () => void) => unknown }

function ThemeProvider({ children }: { children: ReactNode }) {
    const [theme, setThemeState] = useState<Theme>(initialTheme)

    useEffect(() => {
        document.documentElement.setAttribute('data-theme', theme)
        document.querySelector('link[rel="icon"]')?.setAttribute('href', `/pictures/logos/${TAB_ICON[theme]}.ico`)
        try { localStorage.setItem(STORAGE_KEY, theme) } catch { /* not persisted */ }
    }, [theme])

    // One soft cross-fade of the whole page: a view transition where the
    // browser has them, otherwise a short class that eases every colour.
    const setTheme = useCallback((next: Theme) => {
        if (next === document.documentElement.getAttribute('data-theme')) return
        const reduce = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
        const apply = () => {
            document.documentElement.setAttribute('data-theme', next)
            setThemeState(next)
        }
        const doc = document as ViewTransitionDocument
        if (!reduce && typeof doc.startViewTransition === 'function') {
            doc.startViewTransition(apply)
            return
        }
        const root = document.documentElement
        if (!reduce) {
            root.classList.add('plr-theming')
            window.setTimeout(() => root.classList.remove('plr-theming'), 500)
        }
        apply()
    }, [])

    const cycleTheme = useCallback(() => {
        const order: Theme[] = ['blue', 'light', 'dark']
        const now = (document.documentElement.getAttribute('data-theme') as Theme | null) ?? 'blue'
        setTheme(order[(order.indexOf(now) + 1) % order.length])
    }, [setTheme])

    const value = useMemo(() => ({ theme, setTheme, cycleTheme }), [theme, setTheme, cycleTheme])

    return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>
}

export default ThemeProvider
