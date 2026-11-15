-- The release of this key that was read from this very archive, if there is one.
-- $1 ecosystem, $2 kind, $3 slug, $4 version, $5 variant, $6 archive blake3
SELECT r.id, r.revision, r.file_count
FROM release r
JOIN component c ON c.id = r.component_id
WHERE c.ecosystem = $1::ecosystem AND c.kind = $2 AND c.slug = $3
  AND r.version = $4 AND r.variant = $5
  AND r.archive_blake3 = $6
ORDER BY r.revision DESC
LIMIT 1
