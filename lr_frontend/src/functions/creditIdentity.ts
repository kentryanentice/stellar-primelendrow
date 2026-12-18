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
