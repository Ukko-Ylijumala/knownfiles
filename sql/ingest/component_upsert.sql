-- The component's id, made if new. The no-op update locks the row, so two ingests of
-- one component take their turns and each sees the other's revisions.
-- $1 ecosystem, $2 kind, $3 slug
INSERT INTO component (ecosystem, kind, slug)
VALUES ($1::ecosystem, $2, $3)
ON CONFLICT (ecosystem, kind, slug) DO UPDATE SET slug = EXCLUDED.slug
RETURNING id
