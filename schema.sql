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
CREATE TABLE IF NOT EXISTS public.guha_state (
    installation text PRIMARY KEY,
    revision bigint NOT NULL CHECK (revision > 0),
    state jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS public.guha_events (
    installation text NOT NULL,
    source_id text NOT NULL,
    sequence bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
    fingerprint text NOT NULL,
    reply jsonb NOT NULL,
    facts jsonb NOT NULL,
    stored_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    sheet_verified_at timestamptz,
    PRIMARY KEY (installation, source_id)
);
COMMIT;
