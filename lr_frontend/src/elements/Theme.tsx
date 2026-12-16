import { useEffect, useState } from 'react'
import { Link, useLocation } from 'react-router-dom'
import ThemeSwitcher from './ThemeSwitcher'

function Header() {
    const { pathname } = useLocation()
    const isLanding = pathname === '/'
    const [scrolled, setScrolled] = useState(false)

    useEffect(() => {
        if (!isLanding) return

        const onScroll = () => setScrolled(window.scrollY > 24)
        onScroll()
        window.addEventListener('scroll', onScroll, { passive: true })
        return () => window.removeEventListener('scroll', onScroll)
    }, [isLanding])

    const logoSrc = '/pictures/primelendrow.webp'

    return (
        <header className={`site-header${isLanding ? ' site-header--landing' : ''}${isLanding && scrolled ? ' site-header--scrolled' : ''}`}>
            <Link to="/" className="site-header__brand" aria-label="PrimeLendRow home">
                <img src={logoSrc} alt="" />
                <span className="site-header__brand-text">Prime<span>LendRow</span></span>
            </Link>
            <nav className="site-header__actions" aria-label="Primary">
                <Link to="/records" className="site-header__link">Loan records</Link>
                <Link to="/auth" className="site-header__cta">Get Started</Link>
                <ThemeSwitcher className="site-header__theme" />
                <ThemeSwitcher variant="cycle" className="site-header__theme-cycle" />
            </nav>
        </header>
    )
}

export default Header
