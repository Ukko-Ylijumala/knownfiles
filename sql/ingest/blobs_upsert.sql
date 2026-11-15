-- The contents of a release, those not known yet. All of them are in the store by now,
-- so one known without its content gets marked. The caller sorts by digest: two
-- ingests then lock rows in one order.
-- $1 blake3[], $2 sha256[], $3 md5[], $4 size[]
INSERT INTO blob (blake3, sha256, md5, size, stored)
SELECT b.blake3, b.sha256, b.md5, b.size, true
FROM UNNEST($1::bytea[], $2::bytea[], $3::bytea[], $4::bigint[]) AS b (blake3, sha256, md5, size)
ON CONFLICT (blake3) DO UPDATE SET stored = true WHERE NOT blob.stored
