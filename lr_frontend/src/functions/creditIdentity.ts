/** Public fields returned to the signed-in owner by GET /kyc/status. */
export type RegistryStatus = {
    pending: boolean
    last_failed: boolean
    current: boolean
    revision: number
    member_hash: string | null
    tx_hash: string | null
    expires_at: number | null
    contract_id: string | null
    ledger: number | null
}

export type KycStatusValue = 'none' | 'verifying' | 'registering' | 'approved' | 'rejected'

/** The owner's own GET /kyc/status: where the submission stands, no PII. */
export type KycStatus = {
    status: KycStatusValue
    registry: RegistryStatus | null
    enrollment_available: boolean
    submitted_at: number | null
    reviewed_at: number | null
    rejection_reason: string | null
}
