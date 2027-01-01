/**
 * The LR mark, in the theme's own colour (`--plr-logo`). The drawing has a
 * one-unit margin in a 16-unit square, which the viewBox leaves out.
 */
function Logo({ size }: { size: number }) {
    return (
        <svg
            className='plr-logo'
            viewBox='1 1 14 14'
            width={size}
            height={size}
            fill='none'
            strokeWidth='1.652476'
            strokeLinecap='round'
            strokeLinejoin='round'
            aria-hidden='true'
        >
            <path d='M1.826238 1.826238V14.173762H8.826238 M5.521286 10.478714V1.826238H10.673762A3.5 3.5 0 0 1 10.673762 8.826238H5.521286 M10.673762 8.826238L14.173762 14.173762' />
        </svg>
    )
}

export default Logo
