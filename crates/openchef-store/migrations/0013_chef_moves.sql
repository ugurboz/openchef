-- Chef's moves between agents (D-062, D-063): a successor taking over, a step down the
-- economy ladder, coming back home. Chef works for every task, so a move is not a
-- task's; a task's report lists the moves made while it ran (#167).
CREATE TABLE chef_moves (
    id         INTEGER PRIMARY KEY,
    at         TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('successor', 'ladder_step', 'back_home')),
    from_agent TEXT NOT NULL,
    to_agent   TEXT NOT NULL,
    why        TEXT NOT NULL
) STRICT;

CREATE INDEX chef_moves_at ON chef_moves (at);
