-- The client a token is of, if it is in use, and whether its last use needs noting:
-- that is written at most once in $2 seconds, not on every request.
-- $1 token hash, $2 seconds
SELECT t.id, t.label,
       (t.last_used_at IS NULL OR t.last_used_at < now() - $2 * interval '1 second') AS stale
FROM api_token t
WHERE t.token_hash = $1 AND t.revoked_at IS NULL
