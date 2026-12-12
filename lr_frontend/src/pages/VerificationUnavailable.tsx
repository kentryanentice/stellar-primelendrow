import { Link } from 'react-router-dom'

export default function VerificationUnavailable() {
    return (
        <main className='kyc'>
            <div className='kyc-wrap'>
                <h1 className='kyc-title'>Identity verification unavailable</h1>
                <p className='kyc-lede'>This preview does not collect identity documents or verify accounts.</p>
                <Link to='/dashboard'>Return to dashboard</Link>
            </div>
        </main>
    )
}
