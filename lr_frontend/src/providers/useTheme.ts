import { createContext, useContext } from 'react'

/** The three looks from the design: PrimeLendRow (blue), Light and Dark. */
export type Theme = 'blue' | 'light' | 'dark'

export const THEMES: { key: Theme; label: string }[] = [
    { key: 'blue', label: 'PrimeLendRow' },
    { key: 'light', label: 'Light' },
    { key: 'dark', label: 'Dark' },
]

export const isTheme = (v: unknown): v is Theme => v === 'blue' || v === 'light' || v === 'dark'

export type ThemeApi = {
    theme: Theme
    setTheme: (t: Theme) => void
    /** Blue → Light → Dark → Blue: the phone header's single button. */
    cycleTheme: () => void
}

export const ThemeContext = createContext<ThemeApi | null>(null)

export function useTheme() {
    const ctx = useContext(ThemeContext)
    if (!ctx) throw new Error('useTheme must be used within ThemeProvider')
    return ctx
}
