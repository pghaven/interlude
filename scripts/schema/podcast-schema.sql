-- The podcast and Interlude schema, one line per table, column (with its collation when not the
-- type's default), constraint, index, trigger and owned sequence of every public table
-- whose name starts with podcast_ or interlude_, in a fixed order.
--
-- migrations/baseline-schema.txt is this query's output on a database built from the
-- baseline migration, and a database test keeps the two equal. The cutover runs the
-- same file against the production database and diffs the output with that snapshot:
--   psql -At -d <database> -f scripts/schema/podcast-schema.sql
SELECT line FROM (
    SELECT t.relname AS tbl, 0 AS kind, '' AS name, 'table ' || t.relname::text AS line
    FROM pg_class t
    JOIN pg_namespace n ON n.oid = t.relnamespace
    WHERE n.nspname = 'public' AND t.relkind = 'r' AND t.relname LIKE ANY (ARRAY['podcast\_%', 'interlude\_%'])
    UNION ALL
    SELECT t.relname, 1, a.attname,
           'column ' || t.relname::text || '.' || a.attname::text || ' '
           || format_type(a.atttypid, a.atttypmod)
           || CASE WHEN a.attnotnull THEN ' not null' ELSE ' null' END
           || coalesce(' default ' || pg_get_expr(d.adbin, d.adrelid), '')
           || CASE WHEN a.attcollation <> ty.typcollation
                   THEN ' collate ' || quote_ident(co.collname::text) ELSE '' END
    FROM pg_class t
    JOIN pg_namespace n ON n.oid = t.relnamespace
    JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped
    JOIN pg_type ty ON ty.oid = a.atttypid
    LEFT JOIN pg_collation co ON co.oid = a.attcollation
    LEFT JOIN pg_attrdef d ON d.adrelid = t.oid AND d.adnum = a.attnum
    WHERE n.nspname = 'public' AND t.relkind = 'r' AND t.relname LIKE ANY (ARRAY['podcast\_%', 'interlude\_%'])
    UNION ALL
    SELECT t.relname, 2, c.conname,
           'constraint ' || t.relname::text || ' ' || c.conname::text || ' ' || c.contype::text || ' '
           || pg_get_constraintdef(c.oid)
    FROM pg_class t
    JOIN pg_namespace n ON n.oid = t.relnamespace
    JOIN pg_constraint c ON c.conrelid = t.oid
    WHERE n.nspname = 'public' AND t.relkind = 'r' AND t.relname LIKE ANY (ARRAY['podcast\_%', 'interlude\_%'])
    UNION ALL
    SELECT i.tablename, 3, i.indexname, 'index ' || i.indexdef::text
    FROM pg_indexes i
    WHERE i.schemaname = 'public' AND i.tablename LIKE ANY (ARRAY['podcast\_%', 'interlude\_%'])
    UNION ALL
    SELECT t.relname, 4, tg.tgname, 'trigger ' || pg_get_triggerdef(tg.oid)
    FROM pg_trigger tg
    JOIN pg_class t ON t.oid = tg.tgrelid
    JOIN pg_namespace n ON n.oid = t.relnamespace
    WHERE n.nspname = 'public' AND t.relname LIKE ANY (ARRAY['podcast\_%', 'interlude\_%']) AND NOT tg.tgisinternal
    UNION ALL
    SELECT t.relname, 5, s.relname,
           'sequence ' || s.relname::text || ' ' || format_type(sq.seqtypid, NULL)
           || ' start ' || sq.seqstart::text || ' increment ' || sq.seqincrement::text
           || ' owned by ' || t.relname::text || '.' || a.attname::text
    FROM pg_class s
    JOIN pg_sequence sq ON sq.seqrelid = s.oid
    JOIN pg_depend dep ON dep.classid = 'pg_class'::regclass AND dep.objid = s.oid
                      AND dep.refclassid = 'pg_class'::regclass AND dep.deptype IN ('a', 'i')
    JOIN pg_class t ON t.oid = dep.refobjid
    JOIN pg_namespace n ON n.oid = t.relnamespace
    JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = dep.refobjsubid
    WHERE n.nspname = 'public' AND t.relname LIKE ANY (ARRAY['podcast\_%', 'interlude\_%'])
) s
ORDER BY tbl COLLATE "C", kind, name COLLATE "C";
