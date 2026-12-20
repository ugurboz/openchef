-- OpenChef's own line in Chef's name (it waits for quota, it keeps failing, a request
-- waits): the user's message before it has no answer yet (D-122).
ALTER TABLE messages ADD COLUMN line INTEGER NOT NULL DEFAULT 0;
