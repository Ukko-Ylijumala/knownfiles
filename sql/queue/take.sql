-- Take the jobs that are due, at most $1, each held for $2 seconds: a job still held
-- past that was abandoned and is taken again.
UPDATE fetch_job j
SET state = 'fetching', attempts = j.attempts + 1, next_try = now() + $2 * interval '1 second'
WHERE j.id IN (
    SELECT d.id FROM fetch_job d
    WHERE d.state IN ('pending', 'fetching') AND d.next_try <= now()
    ORDER BY d.next_try, d.id
    LIMIT $1
    FOR UPDATE SKIP LOCKED
)
RETURNING j.id, j.ecosystem::text, j.kind, j.slug, j.version, j.variant, j.attempts
