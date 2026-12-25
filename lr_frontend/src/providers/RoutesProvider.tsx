import { lazy, Suspense } from 'react'
import { BrowserRouter, Routes, Route, Navigate, Outlet } from 'react-router-dom'
import { seoConfigTypes } from '../types/SEOTypes'

import ThemeProvider from './ThemeProvider'
import SEOProvider from './SEOProvider'
import { SessionProvider } from './SessionProvider'
import AccessProvider from './AccessProvider'
import { ToastProvider } from './ToastProvider'
import AppShell from '../elements/AppShell'
import Landing from '../pages/Landing'
import Auth from '../pages/Auth'
import Dashboard from '../pages/Dashboard'
import Settings from '../pages/Settings'
import Admin from '../pages/Admin'

// OCR/face-match SDKs are ~1.4MB — split out so only /kyc visitors pay for it
const KYC = lazy(() => import('#verification'))
// Lending pulls the PayPal bootstrap and (lazily, deeper) the Stellar SDK —
// same treatment, only /lending visitors pay for it
const Lending = lazy(() => import('../pages/Lending'))
// Borrow pulls the wallet kit and the PayPal bootstrap, same as Lending
const Borrow = lazy(() => import('../pages/Borrow'))
// Pay pulls the PayPal bootstrap (repayment) — split out the same way
const Pay = lazy(() => import('../pages/Pay'))
// The public loan book — mostly visited signed out, so none of the app's
// weight should ride along with it
const Records = lazy(() => import('../pages/Records'))
// One credit identity's public wallets, opened from a shared link
const Identity = lazy(() => import('../pages/Identity'))

// shared across every page behind the sidebar so the Sidebar (and its
// collapsed/active state) survives client-side navigation instead of
// unmounting and remounting — which was replaying its mount-in animations
// (flicker) on every page change
function AppShellLayout() {
    return (
        <AppShell>
            <Outlet />
        </AppShell>
    )
}

function RoutesProvider() {
    return (
        <ThemeProvider>
            <ToastProvider>
                <BrowserRouter>
                    <SessionProvider>
                        <AccessProvider>
                            <Routes>
                                <Route path='/' element={<> <SEOProvider {...seoConfigTypes} /> <Landing /> </>} />
                                <Route path='/auth' element={<> <SEOProvider {...seoConfigTypes} /> <Auth /> </>} />
                                <Route path='/records' element={<> <SEOProvider {...seoConfigTypes} /> <Suspense fallback={<div className='loader' />}><Records /></Suspense> </>} />
                                <Route path='/records/:loanId' element={<> <SEOProvider {...seoConfigTypes} /> <Suspense fallback={<div className='loader' />}><Records /></Suspense> </>} />
                                <Route path='/identity/:memberHash' element={<> <SEOProvider {...seoConfigTypes} title='Credit identity - PrimeLendRow' noindex /> <Suspense fallback={<div className='loader' />}><Identity /></Suspense> </>} />
                                <Route path='/verification' element={<> <SEOProvider {...seoConfigTypes} /> <Suspense fallback={<div className='loader' />}><KYC /></Suspense> </>} />
                                <Route element={<AppShellLayout />}>
                                    <Route path='/dashboard' element={<> <SEOProvider {...seoConfigTypes} /> <Dashboard /> </>} />
                                    <Route path='/lending' element={<> <SEOProvider {...seoConfigTypes} /> <Suspense fallback={<div className='loader' />}><Lending /></Suspense> </>} />
                                    <Route path='/borrow' element={<> <SEOProvider {...seoConfigTypes} /> <Suspense fallback={<div className='loader' />}><Borrow /></Suspense> </>} />
                                    <Route path='/pay' element={<> <SEOProvider {...seoConfigTypes} /> <Suspense fallback={<div className='loader' />}><Pay /></Suspense> </>} />
                                    <Route path='/settings' element={<> <SEOProvider {...seoConfigTypes} /> <Settings /> </>} />
                                    <Route path='/admin' element={<> <SEOProvider {...seoConfigTypes} /> <Admin /> </>} />
                                </Route>
                                <Route path='*' element={<Navigate to='/auth' replace />} />
                            </Routes>
                        </AccessProvider>
                    </SessionProvider>
                </BrowserRouter>
            </ToastProvider>
        </ThemeProvider>
    )
}

export default RoutesProvider
