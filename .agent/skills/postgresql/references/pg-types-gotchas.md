# PostgreSQL Data Types & Gotchas (Reference)

## Gotchas
- **Identifiers**: unquoted identifiers fold to lowercase -> use `snake_case`.
- **Unique + NULL**: standard `UNIQUE` allows multiple `NULL`s -> use `NULLS NOT DISTINCT` (PG15+) or `.HasFilter("\"deleted_date\" IS NULL")` for Cogain soft-delete.
- **FK Indexes**: PostgreSQL does NOT auto-index FK columns -> create indexes explicitly.
- **No silent coercions**: precision/length overflow errors immediately.
- **Identity/Sequence gaps**: normal after rollbacks/concurrency — never renumber.
- **MVCC & Heap**: no clustered PK by default; updates/deletes leave dead tuples.

## Data Types Reference
- **IDs**: `UUID` (`gen_random_uuid()` / app-assigned) or `BIGINT GENERATED ALWAYS AS IDENTITY`.
- **Money**: `NUMERIC(p,s)` — never `float`/`double`.
- **Time**: `TIMESTAMPTZ` for timestamps, `DATE` for date-only, `INTERVAL` for durations.
- **Strings**: `TEXT` (or `VARCHAR(n)` / `CHECK (LENGTH(col) <= n)`); `BYTEA` for binary; `LOWER(col)` expression index for case-insensitive lookup.
- **JSONB**: preferred over `JSON`; index with `GIN` only for genuinely semi-structured attributes.
- **Full-text**: `TSVECTOR` / `TSQUERY` with explicit language (`to_tsvector('english', col)`) + `GIN`.
