-- Pick a deterministic current account for installations upgraded from the
-- old priority-based schema. New accounts are selected automatically by the
-- account service, so this only fills the initial gap.

UPDATE accounts
SET is_selected = 1
WHERE id IN (
    SELECT a.id
    FROM accounts a
    WHERE a.is_active = 1
      AND NOT EXISTS (
          SELECT 1 FROM accounts b
          WHERE b.platform = a.platform AND b.is_selected = 1
      )
      AND a.id = (
          SELECT c.id FROM accounts c
          WHERE c.platform = a.platform AND c.is_active = 1
          ORDER BY c.created_at ASC, c.id ASC
          LIMIT 1
      )
);
