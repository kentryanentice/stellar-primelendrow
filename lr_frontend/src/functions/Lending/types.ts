/**
 * Wire types for the lending endpoints — a 1:1 replica of what lr_engine
 * serves (api/lending). The frontend never computes money from these; it
 * displays the engine's numbers verbatim (the UI is a window, never a
 * calculator). All peso amounts are whole centavos; all XLM amounts are
 * stroops; all rates are monthly basis points.
 */

export type Band = {
    min_score: number
    max_score: number
    cap: number
    secured_bps: number
    guarantor_bps: number
}

export type PolicyParams = {
    bands: Band[]
    deposit_ltv_pct: number
    xlm_min_collateral_pct: number
    xlm_liquidation_pct: number
    guarantor_cap_multiple: number
    guarantors_max: number
    /** Guarantor loans: the share of the principal the borrower must carry
     *  themselves, from their own deposit and/or their own XLM, before any
     *  guarantor is asked for anything. Policy data — read, never assumed. */
    borrower_cover_min_pct: number
    term_months: { min: number; max: number }
    min_deposit: number
    min_loan: number
    interest_split: InterestSplit
    deposit_limits: DepositLimits
    payment_fees: { paypal: RailFees; stripe: RailFees }
}

/** One payment rail's fees as the provider charges them (engine 043). */
export type RailFees = {
    /** Receiving: basis points of the amount charged, plus a fixed fee. */
    receive_bps: number
    receive_fixed: number
    /** Paying out: basis points of the amount, capped (0 = no cap). */
    payout_bps: number
    payout_cap: number
}

/** One row of the deposit-limit table (engine 042), whole centavos. Its own
 *  score cutoffs, which may differ from the pricing bands. */
export type DepositLimitTier = {
    min_score: number
    max_score: number
    per_deposit: number
    /** Gross deposits in any rolling 24 hours. */
    daily: number
    /** Gross deposits in any rolling 30 days. */
    monthly: number
    /** Balance cap reachable through deposits (earned interest is exempt). */
    max_balance: number
}

export type DepositLimits = {
    tiers: DepositLimitTier[]
    /** Below the lowest tier: this percent of the lowest tier's limits. */
    below_floor_pct: number
}

/** The caller's own deposit limits right now, computed by the engine for
 *  their score. `used_*` and `balance` include deposits started but not
 *  finished; `allowance` is the largest deposit the engine will start. */
export type DepositStatus = {
    limits: { per_deposit: number; daily: number; monthly: number; max_balance: number }
    used_24h: number
    used_30d: number
    balance: number
    allowance: number
}

/** One row of the score → guarantor-share table. `share` is percent of the
 *  whole interest payment, carved out of the risk band. */
export type GuarantorTier = {
    min_score: number
    max_score: number
    share: number
}

/** Where collected interest lands, in percent. platform + reserve +
 *  depositors + risk_band === 100; the recovery fund keeps whatever of the
 *  risk band the guarantor tier doesn't take. */
export type InterestSplit = {
    platform: number
    reserve: number
    depositors: number
    risk_band: number
    guarantor_cap: number
    guarantor_tiers: GuarantorTier[]
}

/** One public price feed's contribution to the agreed XLM/PHP rate. */
export type PriceSource = {
    name: string
    centavos_per_xlm: number
    /** 'XLM/PHP' when quoted directly, 'XLM/USD x USD/PHP' when derived. */
    leg: string
    deviation_bps: number
    /** false = further than the engine's band from the median, so excluded. */
    used: boolean
}

/**
 * The XLM->PHP conversion behind every collateral number, with the evidence
 * for it. The engine agrees this from several independent public feeds and
 * refuses to issue a collateral loan when fewer than two of them agree —
 * `live: false` means no agreement was reached and this is the last rate on
 * record, safe to display and never enough to borrow against.
 */
export type FxQuote = {
    centavos_per_xlm: number
    /** Unix seconds the feeds were read. */
    as_of: number
    method: string
    usd_php_centavos: number | null
    sources: PriceSource[]
    failures: { name: string; reason: string }[]
    live: boolean
}

export type LotBadge = 'available' | 'lent' | 'collateral' | 'pledged'

/** How a lot came to exist (046) — the badge is only what it's doing now. */
export type LotOrigin =
    | 'deposit' | 'interest' | 'overpayment' | 'withdrawal_refund' | 'settlement' | 'seizure_surplus' | 'loan_proceeds'

export type Lot = {
    id: string
    amount: number
    badge: LotBadge
    backing_loan: string | null
    origin: LotOrigin
    created_at: number
}

/** POST /pool/deposits — the caller's own lots, paginated (fixed page size). */
export type LotsPage = {
    items: Lot[]
    total: number
    page: number
    page_size: number
    total_pages: number
}

/** Every way money moves for a member: pesos in and out of the pool, XLM in
 *  and out of the vault. State changes that shift no coins (mark_repaid,
 *  mark_defaulted) are not transactions and stay in the custody record. */
export type TransactionKind =
    | 'deposit'
    | 'withdrawal'
    /** A withdrawal the provider refused, given back. Pesos IN, like a
     *  deposit — it's the reversal of the withdrawal above it, not a new one. */
    | 'withdrawal_refund'
    | 'collateral_lock'
    | 'collateral_release'
    | 'collateral_seize'
    /** A deposit taken to cover a default — the member's own, or a pledge
     *  they made for somebody else's loan (030). */
    | 'deposit_seized'
    /** The member's share of a repayment's depositor interest — every member
     *  earns on their deposit balance — paid in as a withdrawable lot (039). */
    | 'interest_earned'
    /** A guarantor's tier-based share of a repayment on a loan they back (039). */
    | 'guarantor_earned'

/**
 * Where a movement got to. Withdrawals carry their PayPal payout's own status
 * (`Payout['status']`); the rest are settled the moment they're recorded —
 * `completed` for a captured deposit, `recorded` for a withdrawal made before
 * the payout rail existed, `confirmed`/`queued` for on-chain collateral.
 */
export type TransactionStatus =
    | Payout['status']
    | 'completed'
    | 'recorded'
    | 'confirmed'
    | 'queued'

export type Transaction = {
    id: string
    kind: TransactionKind
    /** The unit `amount` is in: centavos for php, stroops for xlm. */
    asset: 'php' | 'xlm'
    /** Always positive — `kind` says which way it went. */
    amount: number
    status: TransactionStatus
    /** A PayPal capture/transfer id, or a Stellar transaction hash. */
    reference: string | null
    loan_id: string | null
    at: number
    /** Deposits: what was paid in before the provider's fee (`amount` is what
     *  was credited). Null for other kinds. */
    paid: number | null
    /** Withdrawals: what reached the member after the payout fee (`amount` is
     *  what left their balance). Null for other kinds. */
    received: number | null
    /** The payment provider's fee on this movement, when there was one. */
    fee: number | null
}

/** POST /pool/transactions — the caller's movements, paginated. */
export type TransactionsPage = {
    items: Transaction[]
    total: number
    page: number
    page_size: number
    total_pages: number
}

/** What a movement IS, in a word or two. Shared by the transaction record
 *  (Lend) and the dashboard's activity feed so one movement is never named
 *  two different ways. */
export const TRANSACTION_KIND_LABEL: Record<TransactionKind, string> = {
    deposit: 'Deposit',
    withdrawal: 'Withdrawal',
    // Named for what it is rather than "Deposit", so it reads as the partner
    // of the failed withdrawal above it instead of looking like fresh money.
    withdrawal_refund: 'Withdrawal returned',
    collateral_lock: 'Collateral locked',
    collateral_release: 'Collateral released',
    collateral_seize: 'Collateral seized',
    deposit_seized: 'Deposit seized',
    interest_earned: 'Interest earned',
    guarantor_earned: 'Guarantor interest',
}

/** The status pill's colour, as the `.lending-tx-status` modifier. */
export type TransactionTone = 'is-good' | 'is-progress' | 'is-warn'

/**
 * Short enough for a table cell, unlike the sentence-length PAYOUT_LABEL the
 * money rail uses — a member scanning a list wants the state, not the
 * explanation. `is-warn` is reserved for the states that need them to do
 * something (accept it in PayPal, ask again).
 */
export const TRANSACTION_STATUS_META: Record<TransactionStatus, { label: string; cls: TransactionTone }> = {
    completed: { label: 'Completed', cls: 'is-good' },
    paid: { label: 'Paid out', cls: 'is-good' },
    confirmed: { label: 'Confirmed', cls: 'is-good' },
    sent: { label: 'Sent', cls: 'is-progress' },
    pending: { label: 'Queued', cls: 'is-progress' },
    queued: { label: 'Queued', cls: 'is-progress' },
    recorded: { label: 'Recorded', cls: 'is-progress' },
    unclaimed: { label: 'Unclaimed', cls: 'is-warn' },
    returned: { label: 'Returned', cls: 'is-warn' },
    failed: { label: 'Failed', cls: 'is-warn' },
}

export type PoolResponse = {
    pool: {
        total_deposits: number
        cash_available: number
        /** The platform fee, reserve and recovery fund: cash the platform
         *  holds, but held rather than lent, so not in `cash_available`. */
        pool_funds: number
        /** Borrowers' loan proceeds still in their balances: held for them,
         *  so in neither the pool size nor cash available. */
        proceeds_waiting: number
        out_on_loans: number
        active_loans: number
        utilization_pct: number
        /** The same share in basis points, for one-decimal display. */
        utilization_bps: number
        /** Every recorded repayment split, summed. `parts` sums to `total`. */
        interest: { total: number; payments: number; parts: InterestParts }
    }
    me: {
        deposits_total?: number
        proceeds_total?: number
        available: number
        lent: number
        collateral: number
        pledged: number
        /** The part of `available` that is the member's own loan proceeds:
         *  withdrawable, but not part of their stake in the pool. */
        proceeds: number
        score: number
        /** What the caller has been paid from repayments' interest, by why. */
        interest_earned: { total: number; as_depositor: number; as_guarantor: number; payments: number }
        /** Deposit limits for the caller's score tier, and what's left. */
        deposit_limits: DepositStatus | null
    }
    params: {
        policy: PolicyParams
        /** The agreed rate alone; `fx` is the same number with its provenance. */
        fx_centavos_per_xlm: number
        fx: FxQuote
        collateral_contract: string | null
        paypal_ready: boolean
        /** The card rail is switched on. False hides every Stripe control. */
        stripe_ready: boolean
        /** The published worked example, split by the engine. */
        split_example: SplitExample
    }
}

/** Where one interest payment lands, whole centavos. The engine guarantees
 *  the parts sum to the interest they came from. */
export type InterestParts = {
    platform: number
    reserve: number
    depositors: number
    guarantor: number
    recovery_fund: number
}

export type TierExample = GuarantorTier & { parts: InterestParts }

export type SplitExample = {
    interest: number
    no_guarantor: InterestParts
    tiers: TierExample[]
}

export type Product = 'deposit_backed' | 'xlm_collateral' | 'guarantor'

export type ProductQuote = {
    product: Product
    eligible: boolean
    reason: string | null
    rate_bps: number
    max_amount: number
    required_deposit: number | null
    required_stroops: number | null
    required_pledges: number | null
    /** guarantor: the least the borrower must carry themselves. */
    cover_required: number | null
    /** guarantor: how much of that their withdrawable deposit could absorb —
     *  already capped by what they actually have. */
    cover_max_from_deposit: number | null
    /** guarantor: stroops to lock if the whole cover is carried in XLM, at the
     *  policy ratio. The engine's number; the screen never derives it. */
    cover_stroops_if_all_xlm: number | null
}

export type QuoteResponse = {
    policy_id: number
    score: number
    band_cap: number | null
    eligible: boolean
    products: ProductQuote[]
    schedule_preview: { installment: number; principal_due: number; interest_due: number }[] | null
    total_interest: number | null
    /** The conversion `required_stroops` was computed at. */
    fx: FxQuote
}

/**
 * The pinned rate in the shape the vault contract takes it. The wallet
 * submits these three numbers with the lock and the contract measures the
 * dollar leg against a public SEP-40 feed (Reflector), refusing a stale feed,
 * an out-of-band quote, or a peso rate the two legs don't support — so
 * nothing here is worth a client tampering with.
 */
export type PinnedQuote = {
    /** Whole centavos one XLM is worth: the rate the collateral is valued at. */
    priced_centavos_per_xlm: number | null
    /** USD per XLM scaled 1e8 — the leg the on-chain feed checks. */
    priced_usd_per_xlm_e8: number | null
    /** Whole centavos one USD is worth — the leg it was crossed through. */
    priced_usd_php_centavos: number | null
}

export type ApplyResponse = PinnedQuote & {
    loan_id: string
    status: 'active' | 'pending'
    rate_bps: number
    /** Whole centavos, as recorded by the engine — what the lock covers. */
    principal: number
    required_stroops: number | null
    /** The principal the coins stand behind — the whole loan on an
     *  `xlm_collateral` product, the borrower's coin share on a guarantor loan.
     *  The vault measures its ratio against this, so the lock submits it
     *  instead of `principal` (034). */
    collateral_principal_centavos: number | null
    collateral_contract: string | null
    /** xlm_collateral: when the rate was read, and how it was reconciled. */
    priced_at: number | null
    price_method: string | null
    /** The collateral ratio the contract enforces, in basis points. */
    collateral_ratio_bps: number | null
    /** guarantor: how the engine settled the backing — the policy floor, the
     *  two legs the borrower actually carries, and what the guarantors must
     *  pledge between them. Null on the other products. */
    cover_required: number | null
    cover_deposit: number | null
    cover_xlm: number | null
    guarantor_gap: number | null
    /** Only from an engine with a loan registry: see `Reservation`. */
    reservation?: Reservation
    message: string
}

/**
 * Where a loan stands with the loan registry contract, which has to take a new
 * loan before its XLM is locked or it is paid out. Missing altogether where the
 * engine has no registry, and on a loan the registry never took.
 */
export type Reservation = {
    /** `missing` = an application from before the registry, which can only be
     *  cancelled and made again. */
    state: 'waiting' | 'reserved' | 'refused' | 'missing'
    /** What the borrower should do about it, in the engine's words. */
    message?: string
}

/** Where a loan can be looked up on Stellar, once the loan registry has it. */
export type RecordedLoan = {
    contract_id: string
    /** What put it there: its reservation, or its copy if it is older than the
     *  registry. */
    tx_hash: string
}

/** POST /loans/progress — a new application, while its borrower waits. */
export type LoanProgress = {
    status: Loan['status']
    reservation?: Reservation
    /** The next step isn't the borrower's: ask again soon. */
    waiting: boolean
    /** Why the loan could be paid out and wasn't. */
    message?: string
}

/**
 * GET /paypal/account — the PayPal account loan proceeds are paid to.
 * Connected through "Log in with PayPal", so the destination is an account
 * PayPal itself identified; the member never types one.
 */
export type PaypalAccount = {
    connected: boolean
    /** "j•••@gmail.com" — enough to recognise, never the full address. */
    email_masked: string | null
    verified: boolean
    connected_at: number | null
    /** False when this deployment has no PayPal credentials at all. */
    paypal_ready: boolean
}

/**
 * GET /stripe/account — the Stripe connected account payouts are sent to.
 *
 * Three states, not two, and the distinction matters. PayPal linking is
 * instant; Stripe onboarding is a form the member can abandon and that Stripe
 * may take time to clear afterwards. `onboarding` is "started, can't be paid
 * yet" — showing it as connected is how someone finds out at withdrawal.
 */
export type StripeAccount = {
    /** True only when money can actually arrive. */
    connected: boolean
    /** Started but not payable — offer "Finish setting up", not "Connect". */
    onboarding: boolean
    /** "j•••@gmail.com" — enough to recognise, never the full address. */
    email_masked: string | null
    /** Stripe's own word on whether it will accept a transfer to this account. */
    payouts_enabled: boolean
    connected_at: number | null
    /** False when this deployment has no Stripe credentials at all. */
    stripe_ready: boolean
}

/**
 * A transfer of money out to a member.
 *
 * `sent` means the provider accepted it, not that it arrived — only `paid` moves
 * the books. `unclaimed` means the recipient hasn't accepted it yet; PayPal
 * returns those to us after 30 days.
 */
export type Payout = {
    id: string
    loan_id: string | null
    /** Why money is leaving: disbursed loan proceeds, or a depositor taking
     *  back withdrawable balance. Both ride the same rail (029). */
    kind: 'loan_proceeds' | 'deposit_withdrawal'
    /** Which rail carried it. Pinned when the payout was created, so it stays
     *  true even after the member relinks or the deployment switches rails. */
    provider: 'paypal' | 'stripe'
    /** The member's claim: the proceeds or the withdrawal requested. */
    amount: number
    /** The provider's payout fee, deducted from `amount` (engine 043). */
    fee: number
    /** What actually reaches the member: `amount - fee`. */
    sent: number
    /** `unclaimed` only ever occurs on the PayPal rail — a Stripe transfer has
     *  nothing for a recipient to accept. */
    status: 'pending' | 'sent' | 'paid' | 'unclaimed' | 'returned' | 'failed'
    batch_id: string | null
    transaction_id: string | null
    created_at: number
    settled_at: number | null
    /** Why it's stuck or came back, in plain words. */
    note: string | null
}

/**
 * One movement of collateral in or out of the vault. `queued` means the
 * engine has recorded the intent but nobody has signed it yet (the borrower
 * for a return, an administrator for a seizure) — a claim about us, not about
 * the chain, and shown as such.
 */
export type CollateralMovement = {
    kind: 'lock' | 'mark_repaid' | 'release' | 'mark_defaulted' | 'seize'
    status: 'confirmed' | 'queued'
    tx_hash: string | null
    at: number | null
    /** A seizure is priced again at the day's checked quote; a lock uses the pinned one. */
    quote_php_per_xlm_centavos: number | null
    quote_usd_per_xlm_e8: number | null
    quote_php_per_usd_centavos: number | null
}

/** One public feed's contribution to the rate a position was struck at. */
export type CollateralPriceSource = {
    name: string
    centavos_per_xlm: number
    /** 'XLM/PHP' when quoted directly, 'XLM/USD x USD/PHP' when derived. */
    leg: string
    deviation_bps: number
    /** false = outside the engine's 5% band, so excluded from the median. */
    used: boolean
}

/**
 * GET /loans/{id}/collateral — the custody record: the position, the price it
 * was struck at with the feeds behind it, and every on-chain movement with
 * its transaction hash. Everything here is checkable against the ledger.
 */
export type CollateralRecord = {
    loan_id: string
    principal: number
    loan_status: Loan['status']
    /** The vault contract the record should be checked against. */
    contract_id: string | null
    wallet_address: string
    required_stroops: number
    locked_stroops: number
    status: 'pending' | 'locked' | 'released' | 'seized' | 'cancelled'
    collateral_ratio_bps: number
    created_at: number
    /** When the lock was verified on-chain; null while still pending. */
    locked_at: number | null
    /** Worth of the locked coins at the LIVE rate — display only. */
    value_centavos: number | null
    health_pct: number | null
    liquidatable: boolean
    price: {
        centavos_per_xlm: number | null
        usd_per_xlm_e8: number | null
        usd_php_centavos: number | null
        priced_at: number | null
        sources_used: number
        sources: CollateralPriceSource[]
    }
    movements: CollateralMovement[]
}

export type ScheduleRow = {
    installment: number
    due_at: number
    principal_due: number
    interest_due: number
    principal_paid: number
    interest_paid: number
    status: 'scheduled' | 'paid' | 'late' | 'defaulted'
}

export type Loan = {
    id: string
    product: Product
    principal: number
    rate_bps: number
    term_months: number
    /** `reconciling` = defaulted, but reopened by an administrator so it can be
     *  settled; it pays through the ordinary repay flow. `reconciled` = it was
     *  settled, the credit penalty was returned, and the borrower can apply
     *  again. Both are kept distinct from `closed` on purpose — a loan that
     *  defaulted and was made good is not the same credit fact as one repaid on
     *  time, and the ledger keeps both events either way (033). */
    status: 'pending' | 'active' | 'closed' | 'defaulted' | 'reconciling' | 'reconciled' | 'declined' | 'cancelled'
    /** What a `reconciling` loan still needs before it can be marked settled;
     *  0 otherwise. This is NOT the unpaid schedule — settling a default means
     *  repaying what guarantors and the reserve fund are still short, not
     *  every remaining month, and not the borrower's own deposit that was
     *  already seized to cover it (033). Engine-computed; never summed here. */
    arrears: number
    principal_outstanding: number
    disbursed_at: number | null
    closed_at: number | null
    created_at: number
    /** The credit identity the loan was taken under. Null when the borrower had
     *  none, missing on an engine from before it was added (062). */
    member_hash?: string | null
    /** Only from an engine with a loan registry: see `Reservation`. */
    reservation?: Reservation
    recorded?: RecordedLoan
    schedule: ScheduleRow[]
    collateral: (PinnedQuote & {
        wallet_address: string
        /** The vault this position was opened in, which a later loan may not share. */
        contract_id: string
        /** The loan is over and its XLM is still in the vault. */
        return_due: boolean
        /** The borrower can sign that return; otherwise an administrator does. */
        can_claim: boolean
        required_stroops: number
        /** The principal these coins stand behind — the whole loan on an
         *  `xlm_collateral` product, the borrower's coin share on a guarantor
         *  loan. Submitted to the vault instead of `loan.principal`: the
         *  contract checks its ratio against this number, so passing the full
         *  principal for a guarantor coin leg is refused every time (034). */
        lock_tx_hash?: string | null
        principal_centavos: number
        locked_stroops: number
        status: 'pending' | 'locked' | 'released' | 'seized' | 'cancelled'
        health_pct: number | null
        liquidatable: boolean
        /** Pinned at issuance; null on positions created before the oracle. */
        priced_at: number | null
        collateral_ratio_bps: number | null
    }) | null
    guarantors: { username: string; pledge_amount: number; status: string }[]
}

export type Payment = {
    id: number
    loan_id: string
    product: Product
    amount_received: number
    arrears_paid?: number
    interest_paid: number
    principal_paid: number
    excess: number
    paid_at: number
    /** The payment-provider fee paid on top of `amount_received`. */
    fee_paid: number
    /** Where to look the payment up on Stellar. Only from an engine with a loan
     *  registry that has the loan. No `tx_hash` until it's confirmed. */
    recorded?: { contract_id: string; tx_hash: string | null }
}

export type Invite = {
    can_withdraw?: boolean
    id: string
    loan_id: string
    borrower: string
    product: Product
    amount: number
    rate_bps: number
    term_months: number
    pledge_amount: number
    status: 'invited' | 'accepted' | 'declined' | 'released' | 'seized' | 'cancelled'
    created_at: number
}

export const PRODUCT_LABEL: Record<Product, string> = {
    deposit_backed: 'Deposit-backed loan',
    xlm_collateral: 'XLM-collateral loan',
    guarantor: 'Guarantor loan',
}

/** Where the member's money has actually got to, in their words. Shared by
 *  every card that shows a transfer (loan proceeds on Borrow, withdrawals on
 *  Lend) so one rail never gets described two different ways. */
/**
 * Provider-neutral on purpose. Money now leaves over either rail, and a member
 * who connected Stripe should not be told about PayPal — "your account" is
 * both accurate for everyone and the thing they actually care about. Where a
 * screen genuinely needs to name the provider, `Payout['provider']` says which.
 */
export const PAYOUT_LABEL: Record<Payout['status'], string> = {
    pending: 'Queued — we’ll keep trying',
    sent: 'Sent — it usually lands within minutes',
    paid: 'Paid to your account',
    unclaimed: 'Waiting for you to accept it',
    returned: 'Came back to us',
    failed: 'Couldn’t be sent',
}

/** How to name a rail when a screen does need to. */
export const PROVIDER_LABEL: Record<Payout['provider'], string> = {
    paypal: 'PayPal',
    stripe: 'Stripe',
}

/** The states worth pulling the member's eye to. */
export const PAYOUT_ALERT = new Set<Payout['status']>(['unclaimed', 'returned', 'failed'])

/**
 * Does this transfer still need the member to do something about it?
 *
 * Status alone used to answer this, and for loan proceeds it still does: a
 * failed payout means the borrower's money is sitting in a promise they have
 * to ask for again, which is worth an alarm.
 *
 * A **withdrawal** that fails is different, because the engine now undoes it —
 * the deposit goes straight back to `available` (see `withdraw::refund_if_failed`).
 * By the time the member reads the row, there is nothing left for them to do,
 * and rendering resolved history in alarm red teaches people to distrust the
 * colour. The row stays visible — it really happened, and the reason still
 * tells them why — but it reads as a record, not a warning.
 */
export const payoutNeedsAttention = (payout: Payout): boolean => {
    if (!PAYOUT_ALERT.has(payout.status)) return false
    // Refused or returned withdrawals are already back in the balance.
    if (payout.kind === 'deposit_withdrawal') {
        return payout.status !== 'failed' && payout.status !== 'returned'
    }
    return true
}
