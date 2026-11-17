-- The releases not yet held against their upstream's checksums.
SELECT r.id, c.ecosystem::text, c.kind, c.slug, r.version, r.variant
FROM release r
JOIN component c ON c.id = r.component_id
WHERE r.checked = 'unchecked'
ORDER BY c.ecosystem, c.kind, c.slug, r.version, r.variant, r.revision
