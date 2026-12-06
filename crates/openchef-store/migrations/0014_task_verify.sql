-- A pipeline's own verification command (`--verify`, #287): the planner's hint, and
-- run on the integrated work after the last step. A `run` keeps it on its step.
ALTER TABLE tasks ADD COLUMN verify TEXT;
