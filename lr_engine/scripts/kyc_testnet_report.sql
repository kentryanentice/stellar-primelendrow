-- Run only on the dedicated Testnet database. A database snapshot alone
-- cannot prove a live transaction. Check each transaction against Stellar.
\set ON_ERROR_STOP on
BEGIN READ ONLY;
SET LOCAL TIME ZONE 'UTC';
SELECT jsonb_build_object(
    'network', 'testnet',
    'registry', t.contract_id,
    'source', 'database snapshot',
    'verifier', 'testnet',
    'issuer_verified', false,
    'exported_at', now(),
    'confirmed_members', (SELECT count(*) FROM public.credit_identities
                          WHERE revision > 0 AND contract_id=t.contract_id),
    'active_wallets', (SELECT count(*) FROM public.wallets w
                       JOIN public.credit_identities c ON c.user_id=w.user_id
                       WHERE w.status='active' AND c.revision>0 AND c.contract_id=t.contract_id),
    'jobs', COALESCE((
        SELECT jsonb_agg(jsonb_build_object(
            'state', j.state,
            'target_revision', j.expected_revision + 1,
            'verified_at', j.verified_at,
            'expires_at', j.expires_at,
            'id_type', CASE WHEN j.receipt::jsonb->>'doc_type' IN ('philsys','passport','drivers-license')
                            THEN j.receipt::jsonb->>'doc_type' END,
            'face_threshold', (j.receipt::jsonb->>'face_threshold')::real,
            'confirmation', CASE WHEN j.state='confirmed' THEN jsonb_build_object(
                'member_hash', encode(j.member_hash,'hex'),
                'revision', j.expected_revision + 1,
                'tx_hash', j.tx_hash,
                'ledger', j.ledger,
                'explorer', 'https://stellar.expert/explorer/testnet/tx/' || j.tx_hash
            ) END
        ) ORDER BY j.verified_at, j.expected_revision)
        FROM public.identity_registry_jobs j
        WHERE j.contract_id=t.contract_id
    ), '[]'::jsonb),
    'rejections', COALESCE((
        SELECT jsonb_agg(jsonb_build_object(
            'event_id', r.event_id,
            'rejected_at', r.rejected_at,
            'stage', r.stage,
            'reason', r.reason,
            'id_type', r.id_type,
            'face_threshold', r.face_threshold,
            'confirmed_revision_at_rejection', r.confirmed_revision,
            'confirmed_expiry_at_rejection', r.confirmed_expiry,
            'attempt_has_registry_job', EXISTS (
                SELECT FROM public.identity_registry_jobs j WHERE j.attempt_id=r.attempt_id
            )
        ) ORDER BY r.event_id)
        FROM public.kyc_testnet_rejections r
    ), '[]'::jsonb)
) FROM public.kyc_testnet_registry t;
COMMIT;
