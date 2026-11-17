-- Where a content occurs: the files of releases that are it, at most $2 of them.
-- $1 blob, $2 limit
SELECT c.ecosystem::text, c.kind, c.slug, r.version, r.variant, r.revision, r.source, r.checked, p.path
FROM release_file f
JOIN release r ON r.id = f.release_id
JOIN component c ON c.id = r.component_id
JOIN path p ON p.id = f.path_id
WHERE f.blob_id = $1
ORDER BY c.ecosystem, c.kind, c.slug, r.version, r.variant, r.revision, p.path
LIMIT $2
