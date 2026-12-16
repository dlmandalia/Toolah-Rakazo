BEGIN;
CREATE TABLE IF NOT EXISTS public.booking_results (
    platform text NOT NULL,
    event_key text NOT NULL,
    source_id text NOT NULL,
    message jsonb NOT NULL,
    outcome jsonb NOT NULL,
    engine_started_at timestamptz NOT NULL,
    engine_finished_at timestamptz NOT NULL,
    stored_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (platform, event_key)
);
CREATE TABLE IF NOT EXISTS public.ledger_membership (
    platform text NOT NULL,
    event_key text NOT NULL,
    book text,
    seq bigint,
    PRIMARY KEY (platform, event_key)
);
CREATE INDEX IF NOT EXISTS ledger_membership_book ON public.ledger_membership (book, platform, seq);
COMMIT;
