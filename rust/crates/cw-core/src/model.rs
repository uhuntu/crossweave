use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const ID_SHOW: usize = 20;

#[derive(Debug, Clone)]
pub struct RemoteSession {
    pub tool: String,
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub ts: f64,
    pub machine: String,
    pub ssh: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LightRecord {
    pub tool: String,
    pub id: String,
    pub ts: f64,
    pub started: Option<f64>,
    pub path: Option<PathBuf>,
    pub dir: Option<PathBuf>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub extra_home: Option<String>,
}

impl LightRecord {
    pub fn new(tool: impl Into<String>, id: impl Into<String>, ts: f64) -> Self {
        Self {
            tool: tool.into(),
            id: id.into(),
            ts,
            started: None,
            path: None,
            dir: None,
            cwd: None,
            title: None,
            name: None,
            extra_home: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRow {
    pub tool: String,
    pub full_id: String,
    pub when: String,
    pub short_id: String,
    pub cwd: String,
    pub title: String,
}

impl ResolvedRow {
    pub fn short_id_for(id: &str) -> String {
        id.chars().take(ID_SHOW).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopicMember {
    pub tool: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListCacheEntry {
    pub tool: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_home: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_members: Option<Vec<TopicMember>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
}

pub fn list_cache_entry(
    row: &ResolvedRow,
    members: Option<&[ResolvedRow]>,
    extra_home: Option<&str>,
) -> ListCacheEntry {
    let topic_members = members.and_then(|m| {
        if m.len() > 1 {
            Some(
                m.iter()
                    .map(|item| TopicMember {
                        tool: item.tool.clone(),
                        id: item.full_id.clone(),
                    })
                    .collect(),
            )
        } else {
            None
        }
    });

    ListCacheEntry {
        tool: row.tool.clone(),
        id: row.full_id.clone(),
        cwd: (!row.cwd.is_empty()).then(|| row.cwd.clone()),
        title: (!row.title.is_empty()).then(|| row.title.clone()),
        when: (!row.when.is_empty()).then(|| row.when.clone()),
        extra_home: extra_home
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        topic_members,
        machine: None,
        ssh: None,
    }
}
