-- The release a key names, as it is served. Of the archives seen under one name
-- (revisions) the one that stands best against the upstream's checksums, and of
-- equals the newest: an archive that differed never displaces one that matched.
-- $1 ecosystem, $2 kind, $3 slug, $4 version, $5 variant
SELECT r.id, r.revision, r.source, r.checked
FROM release r
JOIN component c ON c.id = r.component_id
WHERE c.ecosystem = $1::ecosystem AND c.kind = $2 AND c.slug = $3
  AND r.version = $4 AND r.variant = $5
ORDER BY CASE r.checked WHEN 'matched' THEN 0 WHEN 'subset' THEN 1 WHEN 'differed' THEN 3 ELSE 2 END,
         r.revision DESC
LIMIT 1
