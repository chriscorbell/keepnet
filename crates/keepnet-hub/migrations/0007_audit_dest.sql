-- The audit log's `target` filter (a path, everything inside it, and what was
-- renamed, moved or copied onto it) needs indexed lookups, not a scan.
--
-- `dest` is where a successful rename, move or copy put the item
-- (`node:/wire/path`); NULL for every other row.
ALTER TABLE audit_log ADD COLUMN dest TEXT;

CREATE INDEX audit_target_idx ON audit_log(target);
CREATE INDEX audit_dest_idx ON audit_log(dest);

-- Rows written before the column existed.
--
-- A rename's detail is `to <new name>`; the item stays in its folder, so the
-- destination is the target up to and including its last `/`, plus the name.
-- (`rtrim(t, replace(t, '/', ''))` strips every trailing character that
-- isn't a `/`.)
UPDATE audit_log
SET dest = rtrim(target, replace(target, '/', '')) || substr(detail, 4)
WHERE action = 'file.rename'
  AND result = 'ok'
  AND substr(detail, 1, 3) = 'to '
  AND length(detail) > 3;

-- A move's or copy's detail is `to <node:/dest> (<conflict>)`. The suffix is
-- one of the conflict modes, which never contain " (": `ask`, `skip`,
-- `keep_both`, `replace` (the form before the detail said what happened to an
-- item in the way) or `replace; any existing item went to the trash`.
UPDATE audit_log
SET dest = substr(detail, 4, length(detail) - 3 - length(' (ask)'))
WHERE dest IS NULL AND result = 'ok' AND action IN ('file.move', 'file.copy')
  AND substr(detail, 1, 3) = 'to '
  AND substr(detail, -length(' (ask)')) = ' (ask)';

UPDATE audit_log
SET dest = substr(detail, 4, length(detail) - 3 - length(' (skip)'))
WHERE dest IS NULL AND result = 'ok' AND action IN ('file.move', 'file.copy')
  AND substr(detail, 1, 3) = 'to '
  AND substr(detail, -length(' (skip)')) = ' (skip)';

UPDATE audit_log
SET dest = substr(detail, 4, length(detail) - 3 - length(' (keep_both)'))
WHERE dest IS NULL AND result = 'ok' AND action IN ('file.move', 'file.copy')
  AND substr(detail, 1, 3) = 'to '
  AND substr(detail, -length(' (keep_both)')) = ' (keep_both)';

UPDATE audit_log
SET dest = substr(detail, 4, length(detail) - 3 - length(' (replace)'))
WHERE dest IS NULL AND result = 'ok' AND action IN ('file.move', 'file.copy')
  AND substr(detail, 1, 3) = 'to '
  AND substr(detail, -length(' (replace)')) = ' (replace)';

UPDATE audit_log
SET dest = substr(detail, 4,
        length(detail) - 3 - length(' (replace; any existing item went to the trash)'))
WHERE dest IS NULL AND result = 'ok' AND action IN ('file.move', 'file.copy')
  AND substr(detail, 1, 3) = 'to '
  AND substr(detail, -length(' (replace; any existing item went to the trash)'))
      = ' (replace; any existing item went to the trash)';
