-- A release's files with the digests upstreams publish. $1 release
SELECT p.path, encode(b.md5, 'hex'), encode(b.sha256, 'hex')
FROM release_file f
JOIN path p ON p.id = f.path_id
JOIN blob b ON b.id = f.blob_id
WHERE f.release_id = $1
