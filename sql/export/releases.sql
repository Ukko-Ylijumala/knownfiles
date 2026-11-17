-- How many releases an export takes its contents from, and how many it leaves out for
-- having differed from their upstream's checksums. The parameters are the export's.
SELECT count(*) FILTER (WHERE $1 OR r.checked <> 'differed'),
       count(*) FILTER (WHERE NOT $1 AND r.checked = 'differed')
FROM release r
JOIN component c ON c.id = r.component_id
WHERE (cardinality($2::text[]) = 0 OR c.ecosystem::text = ANY($2))
  AND (cardinality($3::text[]) = 0 OR c.kind = ANY($3))
