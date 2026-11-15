-- A release's files, by path and content; both exist by now.
-- $1 release, $2 path[], $3 blake3[] (in step)
INSERT INTO release_file (release_id, path_id, blob_id)
SELECT $1, p.id, b.id
FROM UNNEST($2::text[], $3::bytea[]) AS f (path, blake3)
JOIN path p ON p.path = f.path
JOIN blob b ON b.blake3 = f.blake3
