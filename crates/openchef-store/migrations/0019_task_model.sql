-- The model Chef chose for a task, as `runtime:model` (D-092). None leaves the
-- agent's own model.
ALTER TABLE tasks ADD COLUMN model_pin TEXT;
