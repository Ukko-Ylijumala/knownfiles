-- Ask for a release: queued if it never was, and noted as asked again if it was.
-- $1 ecosystem, $2 kind, $3 slug, $4 version, $5 variant
INSERT INTO fetch_job (ecosystem, kind, slug, version, variant)
VALUES ($1::ecosystem, $2, $3, $4, $5)
ON CONFLICT (ecosystem, kind, slug, version, variant)
DO UPDATE SET last_asked = now()
RETURNING state::text
