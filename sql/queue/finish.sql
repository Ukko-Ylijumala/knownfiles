-- What became of a job. $1 id, $2 state, $3 error, $4 seconds until it is due again
UPDATE fetch_job
SET state = $2::fetch_state, last_error = $3, next_try = now() + $4 * interval '1 second'
WHERE id = $1
