-- A release as the next revision of its name.
-- $1 component, $2 version, $3 variant, $4 source, $5 archive name, $6 format, $7 size,
-- $8 blake3, $9 sha256, $10 sha1, $11 md5, $12 root, $13 file count, $14 skipped count
INSERT INTO release (
    component_id, version, variant, revision, source,
    archive_name, archive_format, archive_size,
    archive_blake3, archive_sha256, archive_sha1, archive_md5,
    archive_root, file_count, skipped_count
)
SELECT $1, $2, $3, COALESCE(max(r.revision), 0) + 1, $4,
       $5, $6, $7, $8, $9, $10, $11, $12, $13, $14
FROM release r
WHERE r.component_id = $1 AND r.version = $2 AND r.variant = $3
RETURNING id, revision
