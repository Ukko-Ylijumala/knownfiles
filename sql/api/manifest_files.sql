-- A release's files with their sizes and every digest: its manifest. $1 release
SELECT p.path, b.size, encode(b.blake3, 'hex'), encode(b.sha256, 'hex'), encode(b.md5, 'hex')
FROM release_file f
JOIN path p ON p.id = f.path_id
JOIN blob b ON b.id = f.blob_id
WHERE f.release_id = $1
