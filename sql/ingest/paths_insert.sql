-- The paths of a release, those not known yet. Sorted by the caller, as the blobs are.
-- $1 path[]
INSERT INTO path (path)
SELECT p.path FROM UNNEST($1::text[]) AS p (path)
ON CONFLICT (path) DO NOTHING
