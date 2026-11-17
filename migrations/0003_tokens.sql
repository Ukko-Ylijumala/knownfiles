-- Step D: the API's clients. A client is a label and a token; the token itself is shown
-- once when it is made and never kept, only its SHA-256.

CREATE TABLE api_token (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    label        text NOT NULL,
    token_hash   bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    created_at   timestamptz NOT NULL DEFAULT now(),
    -- when a request last came with it, to the minute or so
    last_used_at timestamptz,
    revoked_at   timestamptz
);
-- One token in use per label: a revoked one stays as the record of it, and its label
-- can be given a new token.
CREATE UNIQUE INDEX api_token_label ON api_token (label) WHERE revoked_at IS NULL;
