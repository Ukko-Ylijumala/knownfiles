-- The releases to hold against their upstream's checksums again: those not yet checked,
-- and those that did not match when they were.
SELECT r.id, c.ecosystem::text, c.kind, c.slug, r.version, r.variant
FROM release r
JOIN component c ON c.id = r.component_id
WHERE r.checked IN ('unchecked', 'differed', 'subset')
ORDER BY c.ecosystem, c.kind, c.slug, r.version, r.variant, r.revision
