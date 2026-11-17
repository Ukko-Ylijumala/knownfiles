-- The jobs that are not done, the ones due first.
SELECT j.ecosystem::text, j.kind, j.slug, j.version, j.variant, j.state::text, j.attempts, j.last_error
FROM fetch_job j
WHERE j.state <> 'done'
ORDER BY j.state, j.next_try, j.id
