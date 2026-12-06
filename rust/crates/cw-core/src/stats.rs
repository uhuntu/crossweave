use std::collections::HashMap;

use crate::common::{now_epoch_secs, relative_time, StorePaths, TOOLS};
use crate::stores::gather_light_records;

pub fn cmd_stats(paths: &StorePaths, argv: &[String]) -> i32 {
    let mut tool_filter: Option<&str> = None;
    let mut i = 0usize;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--tool" {
            let Some(val) = argv.get(i + 1) else {
                eprintln!("cw stats: --tool requires a value");
                return 1;
            };
            let Some(&matched) = TOOLS.iter().find(|&&t| t == val.as_str()) else {
                eprintln!("cw stats: --tool must be one of {}", TOOLS.join(", "));
                return 1;
            };
            tool_filter = Some(matched);
            i += 2;
        } else {
            eprintln!("cw stats: unknown option '{a}'");
            return 1;
        }
    }

    let light = gather_light_records(paths, tool_filter, true);
    let total = light.len();
    if total == 0 {
        println!("No sessions found.");
        return 0;
    }

    let mut by_tool: HashMap<&str, usize> = HashMap::new();
    let mut by_cwd: HashMap<String, usize> = HashMap::new();
    let mut oldest_ts: Option<f64> = None;
    let mut newest_ts: Option<f64> = None;

    for r in &light {
        if let Some(&tool_key) = TOOLS.iter().find(|&&t| t == r.tool.as_str()) {
            *by_tool.entry(tool_key).or_insert(0) += 1;
        }
        let cwd = r
            .cwd
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("?")
            .to_string();
        *by_cwd.entry(cwd).or_insert(0) += 1;

        oldest_ts = Some(match oldest_ts {
            Some(prev) => prev.min(r.ts),
            None => r.ts,
        });
        newest_ts = Some(match newest_ts {
            Some(prev) => prev.max(r.ts),
            None => r.ts,
        });
    }

    let now = now_epoch_secs();
    println!("Total sessions: {total}");
    println!("By tool:");
    for &tool in TOOLS {
        if let Some(&count) = by_tool.get(tool) {
            println!("  {tool:<9} {count}");
        }
    }
    println!("Oldest:  {}", relative_time(oldest_ts.unwrap_or(0.0), now));
    println!("Newest:  {}", relative_time(newest_ts.unwrap_or(0.0), now));
    println!("Top directories:");
    let mut cwd_items: Vec<(String, usize)> = by_cwd.into_iter().collect();
    cwd_items.sort_by(|(cwd_a, n_a), (cwd_b, n_b)| n_b.cmp(n_a).then_with(|| cwd_a.cmp(cwd_b)));
    for (cwd, n) in cwd_items.into_iter().take(5) {
        println!("  ({n}) {cwd}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn stats_cli_validation_and_empty() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("cw_stats_test_{nanos}"));
        fs::create_dir_all(&tmp).unwrap();
        let paths = StorePaths::for_home(&tmp);

        assert_eq!(cmd_stats(&paths, &["--tool".into()]), 1);
        assert_eq!(cmd_stats(&paths, &["--tool".into(), "bogus".into()]), 1);
        assert_eq!(cmd_stats(&paths, &["--wat".into()]), 1);
        assert_eq!(cmd_stats(&paths, &[]), 0);

        let _ = fs::remove_dir_all(&tmp);
    }
}
