import { X, CheckCircle, XCircle, User, Maximize2 } from 'lucide-react'
import type { AdminState } from './types'
import { idTypeLabel, formatDate, scoreVerdict } from '../../functions/Admin/AdminFunctions'
import { truncateAddress } from '../../functions/Wallet/wallet'
import ImageLightbox from './ImageLightbox'
import ConfirmDecisionModal from './ConfirmDecisionModal'
import ReviewPanelSkeleton from './ReviewPanelSkeleton'

type ReviewPanelProps = Pick<AdminState,
    'detail' | 'detailLoading' | 'detailError' | 'closeReview' |
    'lightboxOpen' | 'openLightbox' | 'closeLightbox' |
    'rejecting' | 'setRejecting' | 'reason' | 'setReason' | 'deciding' | 'decide' |
    'confirmingApprove' | 'openApproveConfirm' | 'closeApproveConfirm' | 'closeRejectConfirm'
>

export default function ReviewPanel({
    detail, detailLoading, detailError, closeReview,
    lightboxOpen, openLightbox, closeLightbox,
    rejecting, setRejecting, reason, setReason, deciding, decide,
    confirmingApprove, openApproveConfirm, closeApproveConfirm, closeRejectConfirm,
}: ReviewPanelProps) {
    return (
        <div className='admin-panel'>
            {detailLoading ? (
                <ReviewPanelSkeleton />
            ) : detailError || !detail ? (
                <p className='admin-muted admin-status-block'>Couldn’t load this submission. Please try again.</p>
            ) : (
                <>
                    <div className='admin-panel-head'>
                        <div className='admin-panel-head-text'>
                            <span className='admin-panel-eyebrow'>Submission review</span>
                            <div className='admin-panel-name-row'>
                                <h2>{detail.first_name} {detail.middle_name ? `${detail.middle_name} ` : ''}{detail.last_name}</h2>
                                <span className='admin-panel-type'>{idTypeLabel(detail.id_type)}</span>
                            </div>
                        </div>
                        <button type='button' className='admin-panel-close' aria-label='Back to queue' onClick={closeReview}>
                            <X />
                        </button>
                        <div className='admin-panel-accent-line' />
                    </div>

                    <div className='admin-panel-scroll'>
                        {/* comparison row: captured selfie, score ring, submitted ID */}
                        <div className='admin-compare'>
                            <button type='button' className='admin-compare-photo' onClick={openLightbox}>
                                {detail.selfie_image_url
                                    ? <img src={detail.selfie_image_url} alt='Submitted selfie' />
                                    : <div className='admin-compare-placeholder'><User aria-hidden='true' /></div>}
                                <span className={`admin-compare-tag${detail.liveness_passed ? ' is-live' : ''}`}>
                                    {detail.liveness_passed ? 'DEVICE CHECK PASSED · REVIEW SELFIE' : 'SELFIE — REVIEW'}
                                </span>
                                <span className='admin-compare-expand'><Maximize2 aria-hidden='true' /></span>
                                <span className='admin-compare-caption'>Captured on device</span>
                            </button>

                            <div className='admin-compare-ring-wrap'>
                                {(() => {
                                    const verdict = scoreVerdict(detail.face_match_score)
                                    const pct = detail.face_match_score ?? 0
                                    return (
                                        <>
                                            <div
                                                className={`admin-compare-ring ${verdict.cls}`}
                                                style={{ background: `conic-gradient(var(--ring-color) ${pct}%, rgba(255,255,255,.09) ${pct}%)` }}
                                            >
                                                <div className='admin-compare-ring-inner'>
                                                    <span className='admin-compare-ring-value'>{detail.face_match_score != null ? `${detail.face_match_score}%` : '—'}</span>
                                                    <span className='admin-compare-ring-label'>face match</span>
                                                </div>
                                            </div>
                                            <span className={`admin-verdict ${verdict.cls}`}>{verdict.label}</span>
                                        </>
                                    )
                                })()}
                            </div>

                            <div className='admin-compare-id'>
                                <span className='admin-compare-id-tag'>Submitted ID</span>
                                <div className='admin-compare-id-head'>
                                    <span className='admin-compare-id-dot' />
                                    <div>
                                        <p className='admin-compare-id-eyebrow'>Government-issued ID</p>
                                        <p className='admin-compare-id-type'>{idTypeLabel(detail.id_type)}</p>
                                    </div>
                                </div>
                                <div className='admin-compare-id-body'>
                                    <button type='button' className='admin-compare-id-photo' onClick={openLightbox}>
                                        {detail.id_image_url
                                            ? <img src={detail.id_image_url} alt='Submitted ID portrait' />
                                            : <User aria-hidden='true' />}
                                        <span className='admin-compare-expand'><Maximize2 aria-hidden='true' /></span>
                                    </button>
                                    <div className='admin-compare-id-fields'>
                                        <div><span>Surname</span><p>{detail.last_name}</p></div>
                                        <div><span>Given names</span><p>{detail.first_name} {detail.middle_name ?? ''}</p></div>
                                        <div><span>ID number</span><p>{detail.id_number}</p></div>
                                    </div>
                                </div>
                            </div>
                        </div>

                        {/* signal tiles — only the two signals we actually compute */}
                        <p className='lending-muted'>The applicant’s device reported these results. Compare the ID and selfie yourself before deciding.</p>
                        <div className='admin-signals'>
                            <div className='admin-signal'>
                                <div className='admin-signal-head'>
                                    <span>Device face match</span>
                                    <span className={`admin-signal-dot ${scoreVerdict(detail.face_match_score).cls}`} />
                                </div>
                                <p className={`admin-signal-value ${scoreVerdict(detail.face_match_score).cls}`}>
                                    {detail.face_match_score != null ? `${detail.face_match_score}%` : '—'}
                                </p>
                            </div>
                            <div className='admin-signal'>
                                <div className='admin-signal-head'>
                                    <span>Device liveness</span>
                                    <span className={`admin-signal-dot${detail.liveness_passed ? ' is-strong' : ' is-review'}`} />
                                </div>
                                <p className={`admin-signal-value${detail.liveness_passed ? ' is-strong' : ' is-review'}`}>
                                    {detail.liveness_passed ? 'Passed' : 'Needs review'}
                                </p>
                            </div>
                        </div>

                        {/* details grid — only fields we actually have on file */}
                        <div className='admin-detail-fields'>
                            <div><dt>Date of birth</dt><dd>{detail.dob}</dd></div>
                            <div><dt>ID number</dt><dd>{detail.id_number}</dd></div>
                            <div><dt>Wallet address</dt><dd title={detail.wallet_address ?? undefined}>{detail.wallet_address ? truncateAddress(detail.wallet_address) : '—'}</dd></div>
                            <div><dt>Submitted</dt><dd>{formatDate(detail.created_at)}</dd></div>
                            {detail.reviewed_at != null && <div><dt>Reviewed</dt><dd>{formatDate(detail.reviewed_at)}</dd></div>}
                        </div>
                    </div>

                    <div className='admin-panel-actions'>
                        <div className='admin-actions-row is-decide'>
                            <button type='button' className='admin-btn-approve' disabled={deciding} onClick={openApproveConfirm}>
                                <CheckCircle /> Approve
                            </button>
                            <button type='button' className='admin-btn-reject' disabled={deciding} onClick={() => setRejecting(true)}>
                                <XCircle /> Reject
                            </button>
                        </div>
                    </div>

                    <ConfirmDecisionModal
                        detail={detail} deciding={deciding} decide={decide}
                        confirmingApprove={confirmingApprove} closeApproveConfirm={closeApproveConfirm}
                        rejecting={rejecting} closeRejectConfirm={closeRejectConfirm} reason={reason} setReason={setReason}
                    />
                    <ImageLightbox detail={detail} lightboxOpen={lightboxOpen} closeLightbox={closeLightbox} />
                </>
            )}
        </div>
    )
}
