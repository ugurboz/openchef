-- The task's agent or model is Chef's choice, not the user's (D-108): when its pool runs
-- out the step goes on elsewhere. Tasks from before wait, as they always did.
ALTER TABLE tasks ADD COLUMN chef_pick INTEGER NOT NULL DEFAULT 0;
