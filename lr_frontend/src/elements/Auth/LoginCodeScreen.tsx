import type { AuthState } from './types'
import { MailIcon } from './icons'

type LoginCodeScreenProps = Pick<AuthState,
    'login' | 'otp' | 'otpRefs' | 'onOtpChange' | 'onOtpKey' | 'onOtpPaste' | 'resendIn' | 'resendLoginCode' | 'canVerify' | 'busy' | 'goLogin'
>

/** Shown after a correct password on a browser that hasn't confirmed this account in 7 days. */
export default function LoginCodeScreen({ login, otp, otpRefs, onOtpChange, onOtpKey, onOtpPaste, resendIn, resendLoginCode, canVerify, busy, goLogin }: LoginCodeScreenProps) {
    return (
        <div className='auth-view is-verify'>
            <div className='auth-mail'><MailIcon /></div>
            <h1 className='auth-title'>Confirm it’s you</h1>
            <p className='auth-sub'>Enter the 9-digit code we sent to<br /><b>{login.email}</b></p>

            <div className='auth-otp'>
                {otp.map((value, i) => (
                    <input
                        key={i}
                        className='auth-otp-box'
                        ref={el => { otpRefs.current[i] = el }}
                        value={value}
                        onChange={e => onOtpChange(i, e.target.value)}
                        onKeyDown={e => onOtpKey(i, e)}
                        onPaste={onOtpPaste}
                        inputMode='numeric'
                        autoComplete='one-time-code'
                        maxLength={1}
                        aria-label={`Digit ${i + 1}`}
                    />
                ))}
            </div>

            <div className='auth-resend'>
                <span>{resendIn ? `Resend code in ${resendIn}s` : 'Didn’t get it?'}</span>
                <button className='auth-link' type='button' onClick={resendLoginCode} disabled={!!resendIn || busy}>Resend code</button>
            </div>

            <button className='auth-btn' type='submit' disabled={busy || !canVerify}>{busy ? 'Please wait…' : 'Sign In'}</button>

            <p className='auth-switch'>Not you? <button className='auth-link' type='button' onClick={goLogin} disabled={busy}>Use a different account</button></p>
        </div>
    )
}
