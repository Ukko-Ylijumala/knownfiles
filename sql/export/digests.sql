-- The BLAKE3 of every content a chosen release holds, each once, ascending.
-- $1 whether the releases that differed from their upstream's checksums count,
-- $2 the ecosystems that do (none: all), $3 the kinds that do (none: all)
SELECT encode(b.blake3, 'hex')
FROM blob b
WHERE b.id IN (
    SELECT f.blob_id
    FROM release_file f
    JOIN release r ON r.id = f.release_id
    JOIN component c ON c.id = r.component_id
    WHERE ($1 OR r.checked <> 'differed')
      AND (cardinality($2::text[]) = 0 OR c.ecosystem::text = ANY($2))
      AND (cardinality($3::text[]) = 0 OR c.kind = ANY($3))
)
ORDER BY b.blake3
