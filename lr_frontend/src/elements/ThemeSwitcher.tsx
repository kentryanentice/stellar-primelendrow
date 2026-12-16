import { useRef } from 'react'
import type { KeyboardEvent } from 'react'
import { THEMES, useTheme } from '../providers/useTheme'
import type { Theme } from '../providers/useTheme'

/* The design's three marks: a droplet for PrimeLendRow (blue), a sun for
   Light, a moon for Dark. */
function ThemeIcon({ theme, size = 14 }: { theme: Theme; size?: number }) {
    const common = {
        'aria-hidden': true,
        width: size,
        height: size,
        viewBox: '0 0 24 24',
        fill: 'none',
        stroke: 'currentColor',
        strokeWidth: 1.8,
        strokeLinecap: 'round' as const,
        strokeLinejoin: 'round' as const,
    }
    if (theme === 'light') {
        return (
            <svg {...common}>
                <circle cx='12' cy='12' r='4' />
                <path d='M12 2.5v2M12 19.5v2M4.6 4.6l1.4 1.4M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4 6 18M18 6l1.4-1.4' />
            </svg>
        )
    }
    if (theme === 'dark') {
        return (
            <svg {...common}>
                <path d='M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z' />
            </svg>
        )
    }
    return (
        <svg {...common}>
            <path d='M12 3.5c3 3.6 5.5 6.7 5.5 10a5.5 5.5 0 0 1-11 0c0-3.3 2.5-6.4 5.5-10z' />
        </svg>
    )
}

type Props = {
    /** `segmented`: the three-button pill (desktop headers). `cycle`: one 44px button that steps through them (phones). */
    variant?: 'segmented' | 'cycle'
    className?: string
}

function ThemeSwitcher({ variant = 'segmented', className = '' }: Props) {
    const { theme, setTheme, cycleTheme } = useTheme()
    const refs = useRef<(HTMLButtonElement | null)[]>([])

    if (variant === 'cycle') {
        const now = THEMES.find(t => t.key === theme) ?? THEMES[0]
        const next = THEMES[(THEMES.indexOf(now) + 1) % THEMES.length]
        return (
            <button
                type='button'
                className={`theme-cycle ${className}`.trim()}
                onClick={cycleTheme}
                aria-label={`Theme: ${now.label}. Switch to ${next.label}.`}
                title={now.label}
            >
                <ThemeIcon theme={theme} size={18} />
            </button>
        )
    }

    // Arrow keys move between the three, like any radio group.
    const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
        if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(e.key)) return
        e.preventDefault()
        const step = e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 1
        const i = (THEMES.findIndex(t => t.key === theme) + step + THEMES.length) % THEMES.length
        setTheme(THEMES[i].key)
        refs.current[i]?.focus()
    }

    return (
        <div className={`theme-switch ${className}`.trim()} role='radiogroup' aria-label='Theme' onKeyDown={onKey}>
            {THEMES.map((t, i) => (
                <button
                    key={t.key}
                    ref={el => { refs.current[i] = el }}
                    type='button'
                    role='radio'
                    className={`theme-switch-b${theme === t.key ? ' is-on' : ''}`}
                    aria-checked={theme === t.key}
                    aria-label={t.key === 'blue' ? 'PrimeLendRow theme' : `${t.label} theme`}
                    title={t.label}
                    tabIndex={theme === t.key ? 0 : -1}
                    onClick={() => setTheme(t.key)}
                >
                    <ThemeIcon theme={t.key} />
                </button>
            ))}
        </div>
    )
}

export { ThemeIcon }
export default ThemeSwitcher
