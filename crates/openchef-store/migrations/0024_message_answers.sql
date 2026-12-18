-- The short answers Chef offers under a question (#575): the TUI shows them as
-- buttons, and a click sends one as the user's message.
ALTER TABLE messages ADD COLUMN answers TEXT NOT NULL DEFAULT '[]';
