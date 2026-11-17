-- Every token ever made, those in use first, by label. The dates say their time zone,
-- which is the connection's.
SELECT t.label,
       to_char(t.created_at, 'YYYY-MM-DD HH24:MI TZ'),
       to_char(t.last_used_at, 'YYYY-MM-DD HH24:MI TZ'),
       to_char(t.revoked_at, 'YYYY-MM-DD HH24:MI TZ')
FROM api_token t
ORDER BY (t.revoked_at IS NOT NULL), t.label, t.id
