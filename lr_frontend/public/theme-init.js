// Puts the saved theme on <html> before the first paint, so a Light or Dark
// visitor never sees a flash of Blue. A file rather than an inline script:
// the CSP (public/_headers) only allows scripts from 'self'.
(function () {
    try {
        var t = localStorage.getItem('theme')
        if (t !== 'light' && t !== 'dark') t = 'blue'
        document.documentElement.setAttribute('data-theme', t)
    } catch (e) {
        document.documentElement.setAttribute('data-theme', 'blue')
    }
})()
