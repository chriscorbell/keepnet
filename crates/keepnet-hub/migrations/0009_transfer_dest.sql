-- Copies and moves between nodes now record where each item ended up in
-- `audit_log.dest` (see 0007), so a copied file's Activity shows the transfer.
-- This fills the rows written before that.
--
-- A transfer row's target is `<source node>:<source path> -> <dest node>:<dest
-- dir>`, and its item's final path (which may be a renamed "name (2)") is only
-- in the job's records. Dismissed jobs are deleted, so a row whose job is gone
-- keeps no `dest`.
--
-- A row is matched to its item by the whole target, the action (a job's kind
-- is `copy` or `move`) and a done item with a `dest`. Copying the same source
-- into the same folder twice matches two items, and which row is which can't
-- be told apart; so the row is filled only when every candidate agrees on one
-- final path and there are as many candidates as successful rows with that
-- action and target (a row whose own job was dismissed must not take the
-- final path of another job's item). Otherwise it stays NULL. Transfer rows
-- are few, so a lookup per row is cheap.
UPDATE audit_log
SET dest = (
    SELECT min(dn.name || ':' || i.dest)
    FROM transfer_items i
    JOIN transfer_jobs j ON j.id = i.job_id
    JOIN nodes sn ON sn.id = j.source_node_id
    JOIN nodes dn ON dn.id = j.dest_node_id
    WHERE i.status = 'done'
      AND i.dest IS NOT NULL
      AND 'transfer.' || j.kind = audit_log.action
      AND sn.name || ':' || i.source || ' -> ' || dn.name || ':' || j.dest_dir
          = audit_log.target
)
WHERE dest IS NULL
  AND result = 'ok'
  AND action IN ('transfer.copy', 'transfer.move')
  AND (
    SELECT count(DISTINCT dn.name || ':' || i.dest)
    FROM transfer_items i
    JOIN transfer_jobs j ON j.id = i.job_id
    JOIN nodes sn ON sn.id = j.source_node_id
    JOIN nodes dn ON dn.id = j.dest_node_id
    WHERE i.status = 'done'
      AND i.dest IS NOT NULL
      AND 'transfer.' || j.kind = audit_log.action
      AND sn.name || ':' || i.source || ' -> ' || dn.name || ':' || j.dest_dir
          = audit_log.target
  ) = 1
  AND (
    SELECT count(*)
    FROM transfer_items i
    JOIN transfer_jobs j ON j.id = i.job_id
    JOIN nodes sn ON sn.id = j.source_node_id
    JOIN nodes dn ON dn.id = j.dest_node_id
    WHERE i.status = 'done'
      AND i.dest IS NOT NULL
      AND 'transfer.' || j.kind = audit_log.action
      AND sn.name || ':' || i.source || ' -> ' || dn.name || ':' || j.dest_dir
          = audit_log.target
  ) = (
    SELECT count(*)
    FROM audit_log a2
    WHERE a2.action = audit_log.action
      AND a2.target = audit_log.target
      AND a2.result = 'ok'
  );
