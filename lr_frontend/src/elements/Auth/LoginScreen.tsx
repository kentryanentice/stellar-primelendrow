import type { AuthState } from './types'
import { EyeIcon } from './icons'
import GoogleButton from './GoogleButton'

type LoginScreenProps = Pick<AuthState, 'login' | 'setLogin' | 'showLoginPw' | 'toggleLoginPw' | 'goForgot' | 'goRegister' | 'busy'>

export default function LoginScreen({ login, setLogin, showLoginPw, toggleLoginPw, goForgot, goRegister, busy }: LoginScreenProps) {
    return (
        <div className='auth-view'>
            <h1 className='auth-title'>Welcome back</h1>
            <p className='auth-sub'>Sign in to access your lending dashboard.</p>

            <label className='auth-label' htmlFor='login-email'>Email</label>
            <div className='auth-row-gap'>
                <input id='login-email' autoComplete='username' className='auth-input' value={login.email} onChange={e => setLogin({ ...login, email: e.target.value })} type='email' placeholder='you@company.com' required />
            </div>

            <label className='auth-label' htmlFor='login-password'>Password</label>
            <div className='auth-pw'>
                <input id='login-password' autoComplete='current-password' className='auth-input' value={login.password} onChange={e => setLogin({ ...login, password: e.target.value })} type={showLoginPw ? 'text' : 'password'} placeholder='Enter your password' required />
                <button className='auth-eye' type='button' onClick={toggleLoginPw} disabled={busy} aria-label='Toggle password'><EyeIcon off={showLoginPw} /></button>
            </div>

            <div className='auth-meta'>
                <button className='auth-link' type='button' onClick={goForgot} disabled={busy}>Forgot password?</button>
            </div>

            <button className='auth-btn' type='submit' disabled={busy}>{busy ? 'Please wait…' : 'Log In'}</button>

            <GoogleButton intent='login' disabled={busy} />

            <p className='auth-switch'>Don't have an account? <button className='auth-link' type='button' onClick={goRegister} disabled={busy}>Create one</button></p>
        </div>
    )
}
