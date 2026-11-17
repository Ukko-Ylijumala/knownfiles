-- Make one release's job due again, from its first attempt, if it was given up on or its
-- release was not published. $1 ecosystem, $2 kind, $3 slug, $4 version, $5 variant
UPDATE fetch_job
SET state = 'pending', attempts = 0, next_try = now(), last_error = NULL
WHERE ecosystem = $1::ecosystem AND kind = $2 AND slug = $3 AND version = $4 AND variant = $5
  AND state IN ('failed', 'unpublished')
