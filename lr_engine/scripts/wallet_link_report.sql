-- Wallets linked to each confirmed member and, for one member, the loan they
-- back. Read only. Run only on the dedicated Testnet database:
--
--   psql -X -qAt -f scripts/wallet_link_report.sql
--   psql -X -qAt -v member=<member hash> -f scripts/wallet_link_report.sql
--
-- The first form counts every member's links. The second covers one member and
-- adds their loans, payments and credit history. Export it before and after
-- switching or removing a wallet: only `exported_at`, the wallet counts and the
-- collateral's `linked` may differ.
--
-- Left out: names, emails, account IDs, labels, scores, payment references,
-- transaction hashes and whole addresses. The credit history is a count and a
-- checksum, enough to tell whether it changed.
\set ON_ERROR_STOP on
\if :{?member}
\else
\set member ''
\endif
BEGIN READ ONLY;
SET LOCAL TIME ZONE 'UTC';
WITH members AS (
    SELECT user_id, encode(member_hash, 'hex') AS member_hash, contract_id,
           count(DISTINCT address) FILTER (WHERE status = 'active') AS linked,
           count(*) FILTER (WHERE status = 'active' AND public_since IS NOT NULL) AS public,
           count(*) FILTER (WHERE status = 'disconnected') AS removed
      FROM public.wallet_identity_links
     WHERE :'member' IN ('', encode(member_hash, 'hex'))
     GROUP BY user_id, wallet_identity_links.member_hash, contract_id
)
SELECT jsonb_pretty(jsonb_strip_nulls(jsonb_build_object(
    'network', 'testnet',
    'source', 'database snapshot',
    'exported_at', now(),
    'members', COALESCE((
        SELECT jsonb_agg(jsonb_build_object(
            'member_hash', member_hash,
            'registry', contract_id,
            'wallets', jsonb_build_object('linked', linked, 'public', public, 'removed', removed)
        ) ORDER BY member_hash)
        FROM members
    ), '[]'::jsonb),
    'loans', (
        SELECT jsonb_agg(jsonb_build_object(
            'loan_id', l.id,
            'product', l.product,
            'status', l.status,
            'principal_centavos', l.principal,
            'outstanding_centavos', l.principal_outstanding,
            'collateral', (
                SELECT jsonb_build_object(
                    -- Shortened the way the app shows it.
                    'wallet', left(x.wallet_address, 5) || '...' || right(x.wallet_address, 4),
                    'linked', EXISTS (
                        SELECT FROM public.wallets w
                         WHERE w.address = x.wallet_address AND w.user_id = l.borrower_id
                           AND w.status = 'active'),
                    'linked_to_another_account', EXISTS (
                        SELECT FROM public.wallets w
                         WHERE w.address = x.wallet_address AND w.user_id <> l.borrower_id
                           AND w.status IN ('registering', 'active')),
                    'status', x.status,
                    'locked_stroops', x.locked_stroops)
                  FROM public.xlm_collateral x WHERE x.loan_id = l.id
            ),
            'payments', (
                SELECT jsonb_agg(jsonb_build_object(
                    'id', p.id,
                    'paid_at', to_timestamp(p.paid_at),
                    'amount_centavos', p.amount_received,
                    'principal_centavos', p.principal_paid,
                    'interest_centavos', p.interest_paid
                ) ORDER BY p.id)
                  FROM public.loan_payments p WHERE p.loan_id = l.id
            )
        ) ORDER BY l.created_at, l.id)
        FROM public.loans l JOIN members m ON m.user_id = l.borrower_id
       WHERE :'member' <> ''
    ),
    'credit_history', (
        SELECT jsonb_build_object(
            'changes', count(*),
            'checksum', md5(string_agg(g::text, ',' ORDER BY g.id)))
          FROM public.credit_score_log g JOIN members m ON m.user_id = g.user_id
         WHERE :'member' <> ''
        HAVING count(*) > 0
    )
)));
COMMIT;
