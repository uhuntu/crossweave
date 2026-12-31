CREATE TABLE session (
    id TEXT PRIMARY KEY, directory TEXT, title TEXT, title_source TEXT,
    time_title_updated INTEGER, time_created INTEGER, time_updated INTEGER,
    parent_id TEXT);
CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER, data TEXT);
CREATE TABLE part (
    id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, sequence INTEGER, data TEXT);
INSERT INTO session VALUES
    ('z1', '/w', NULL, NULL, 0, 1700000000000, 1700000001000, NULL);
INSERT INTO message VALUES ('zm1', 'z1', 1, '{"role":"user"}');
INSERT INTO message VALUES ('zm2', 'z1', 2, '{"role":"assistant"}');
INSERT INTO part VALUES
    ('zp1', 'zm1', 'z1', 1, '{"type":"text","text":"Zcode prompt"}');
INSERT INTO part VALUES
    ('zp0', 'zm2', 'z1', 1, '{"type":"reasoning","text":"Internal note"}'),
    ('zp2', 'zm2', 'z1', 2, '{"type":"text","text":"Zcode reply"}');
