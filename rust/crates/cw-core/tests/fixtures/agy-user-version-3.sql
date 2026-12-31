PRAGMA user_version = 3;
CREATE TABLE conversation_summaries (
    conversation_id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '',
    preview TEXT NOT NULL DEFAULT '', step_count INTEGER NOT NULL DEFAULT 0,
    last_modified_time DATETIME NOT NULL, workspace_uris TEXT NOT NULL,
    parent_conversation_id TEXT NOT NULL DEFAULT '', nesting_depth INTEGER NOT NULL DEFAULT 0,
    last_user_input_time DATETIME NOT NULL, raw_summary BLOB
);
INSERT INTO conversation_summaries
    (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, last_user_input_time)
VALUES ('agy1', 'Agy Stored Title', 'Agy preview', 1, '2026-02-01T08:00:00Z',
        '["file:///w"]', '2026-02-01T07:59:00Z');
