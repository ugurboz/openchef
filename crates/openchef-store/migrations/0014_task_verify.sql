-- A pipeline's own verification command (`--verify`, #287): the planner's hint, and
-- run on the integrated work after the last step. A `run` keeps it on its step.
ALTER TABLE tasks ADD COLUMN verify TEXT;

-- The user approved the pipeline's plan themselves, with its verification commands on
-- screen (#309): those commands then run without the planner-command check.
ALTER TABLE tasks ADD COLUMN plan_approved_by_user INTEGER NOT NULL DEFAULT 0;
