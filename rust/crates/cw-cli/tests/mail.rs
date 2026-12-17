use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn reads_shared_mail_index_without_python() {
    let root = std::env::temp_dir().join(format!("cw-mail-{}", std::process::id()));
    let folder = root.join("crossweave/mail");
    fs::create_dir_all(&folder).unwrap();
    let db = rusqlite::Connection::open(folder.join("index.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE boxes(path);
      CREATE TABLE copies(id,path);
      CREATE TABLE messages(id,stamp,date,parent);
      CREATE VIRTUAL TABLE content USING fts5(subject,sender,recipients,attachments,body,han);
      INSERT INTO messages VALUES('one',unixepoch('2026-01-15'),'Jan 15',NULL),('two',unixepoch('2026-01-16'),'Jan 16','one');
      INSERT INTO content VALUES('MT7','alice','bob','test.pdf','测试','测 试'),('reply','bob','alice','','ok','');
      INSERT INTO copies VALUES('one','2026'),('two','2026');").unwrap();
    drop(db);
    let run = |args: &[&str]| -> Value {
        let result = Command::new(env!("CARGO_BIN_EXE_cw"))
            .env("XDG_CACHE_HOME", &root)
            .env("CW_PY_BIN", "/missing/python")
            .arg("mail")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    };
    assert_eq!(run(&["status"])["messages"], 2);
    assert_eq!(
        run(&[
            "search",
            "MT7 测试",
            "--sender",
            "Alice",
            "--recipient",
            "bob",
            "--since",
            "2026-01-01",
            "--before",
            "2026-02-01",
            "--attachment-type",
            "PDF"
        ])[0]["id"],
        "one"
    );
    assert_eq!(
        run(&["search", "MT7", "--before", "2026-01-01"]),
        serde_json::json!([])
    );
    assert_eq!(run(&["read", "one", "--offset", "1"])[0]["body"], "试");
    assert_eq!(run(&["thread", "two"])[1]["id"], "two");
    let events = run(&["timeline", "bob"]);
    assert_eq!(events[0]["id"], "one");
    assert_eq!(events[1]["in_reply_to"], "one");
    assert_eq!(events[1]["local_time"].as_str().unwrap().len(), 19);
    let history = run(&["contacts", "ALICE"]);
    assert_eq!(history[0]["id"], "two");
    assert_eq!(history[1]["id"], "one");
    fs::remove_dir_all(root).unwrap();
}
