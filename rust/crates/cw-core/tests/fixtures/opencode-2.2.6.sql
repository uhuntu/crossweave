CREATE TABLE session_v2 (
    id TEXT PRIMARY KEY, directory TEXT NOT NULL, title TEXT, version TEXT NOT NULL,
    time_created INTEGER, time_updated INTEGER, parent_id TEXT, time_archived INTEGER
);
CREATE TABLE session_message (
    id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES session_v2(id),
    type TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, UNIQUE(session_id, seq)
);
INSERT INTO session_v2 VALUES
    ('op1', '/w', NULL, '2.2.6', 1700000000000, 1700000001000, NULL, NULL);
INSERT INTO session_message VALUES
    ('m2', 'op1', 'assistant', 2, '{"content":[{"type":"text","text":"Opencode reply"}]}'),
    ('m1', 'op1', 'user', 1, '{"text":"Opencode prompt"}');
