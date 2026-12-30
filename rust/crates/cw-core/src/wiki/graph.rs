//! Inverted index of project-qualified citations on active memory pages.
mod hybrid;
use super::{knowledge, OWN_MARKER};
use crate::ask::{front_matter, CatalogEntry};
pub(super) use hybrid::embed;
use regex::Regex;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Default)]
struct Evidence {
    body: String,
    // A generated bullet includes section, fact and project-qualified source links.
    lines: BTreeSet<String>,
    sources: BTreeMap<String, String>,
}

static SOURCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\[([^\[\]|/\n]+/[^\[\]|/\n]+)\|[^\[\]|\n]+\]\]").unwrap());
impl Evidence {
    fn parse(text: &str) -> Self {
        let (_, body) = front_matter(text);
        // An edited or missing boundary cannot safely delimit generated input.
        let Some((body, _)) = body.split_once(OWN_MARKER) else {
            return Self::default();
        };
        let mut evidence = Self {
            body: body.to_owned(),
            ..Self::default()
        };
        for line in body.lines().filter(|l| l.starts_with("- **")) {
            for cap in SOURCE.captures_iter(line) {
                evidence.lines.insert(line.to_owned());
                evidence
                    .sources
                    .entry(cap[1].to_owned())
                    .or_insert_with(|| line.to_owned());
            }
        }
        evidence
    }
}

#[derive(Default)]
struct Graph {
    nodes: BTreeMap<usize, Evidence>,
    by_source: BTreeMap<String, Vec<usize>>,
}

struct Hit {
    id: usize,
    parent: usize,
    depth: usize,
    shared_facts: usize,
    shared_notes: usize,
    source: String,
}

impl Graph {
    fn load(entries: &[CatalogEntry]) -> std::io::Result<Self> {
        let mut graph = Self::default();
        for (id, entry) in entries.iter().enumerate() {
            if !matches!(entry.kind.as_str(), "entity" | "concept") {
                continue;
            }
            let evidence = Evidence::parse(&fs::read_to_string(&entry.path)?);
            if evidence.body.is_empty() {
                continue;
            }
            for source in evidence.sources.keys() {
                graph.by_source.entry(source.clone()).or_default().push(id);
            }
            graph.nodes.insert(id, evidence);
        }
        Ok(graph)
    }

    fn excerpt(&self, hit: &Hit) -> &str {
        let target = &self.nodes[&hit.id];
        target
            .lines
            .intersection(&self.nodes[&hit.parent].lines)
            .next()
            .unwrap_or(&target.sources[&hit.source])
    }

    // Breadth first, retaining the strongest incoming edge for each new node.
    // Breaking ties by catalog order makes identical queries reproducible.
    fn expand(&self, seeds: &[usize], depth: usize, limit: usize) -> Vec<Hit> {
        let mut seen: BTreeSet<_> = seeds.iter().copied().collect();
        let mut frontier = seeds.to_vec();
        let mut hits = Vec::new();
        for hop in 1..=depth {
            let mut best = BTreeMap::<usize, Hit>::new();
            for &parent in &frontier {
                let Some(from) = self.nodes.get(&parent) else {
                    continue;
                };
                let mut candidates = BTreeMap::<usize, (&str, usize)>::new();
                for source in from.sources.keys() {
                    for &id in &self.by_source[source] {
                        if !seen.contains(&id) {
                            candidates.entry(id).or_insert((source, 0)).1 += 1;
                        }
                    }
                }
                for (id, (source, shared_notes)) in candidates {
                    let shared_facts = from.lines.intersection(&self.nodes[&id].lines).count();
                    if best.get(&id).is_some_and(|old| {
                        (old.shared_facts, old.shared_notes) >= (shared_facts, shared_notes)
                    }) {
                        continue;
                    }
                    best.insert(
                        id,
                        Hit {
                            id,
                            parent,
                            depth: hop,
                            shared_facts,
                            shared_notes,
                            source: source.to_owned(),
                        },
                    );
                }
            }
            let mut next: Vec<_> = best.into_values().collect();
            next.sort_by_key(|h| (Reverse(h.shared_facts), Reverse(h.shared_notes), h.id));
            next.truncate(limit - hits.len());
            if next.is_empty() {
                break;
            }
            frontier = next.iter().map(|h| h.id).collect();
            seen.extend(frontier.iter().copied());
            hits.extend(next);
            if hits.len() == limit {
                break;
            }
        }
        hits
    }
}

struct Retrieval {
    direct: Vec<(usize, usize)>,
    ranks: HashMap<usize, hybrid::Rank>,
    related: Vec<Hit>,
}

impl Graph {
    fn retrieve(
        &self,
        entries: &[CatalogEntry],
        query: &str,
        mut ranks: HashMap<usize, hybrid::Rank>,
        graph_only: bool,
        depth: usize,
        limit: usize,
    ) -> Retrieval {
        let query = query.trim().to_lowercase();
        let mut direct = Vec::new();
        for (&id, node) in &self.nodes {
            let title = entries[id].title.to_lowercase();
            let rank = if title == query {
                0
            } else if title.contains(&query) {
                1
            } else if !graph_only && node.body.to_lowercase().contains(&query) {
                2
            } else {
                continue;
            };
            direct.push((rank, id));
        }
        direct.sort();
        if graph_only && direct.first().is_some_and(|d| d.0 == 0) {
            direct.retain(|d| d.0 == 0);
        }
        let mut roots: Vec<_> = direct.iter().map(|d| d.1).collect();
        let mut extra: Vec<_> = ranks
            .keys()
            .copied()
            .filter(|id| !roots.contains(id))
            .collect();
        extra.sort_by(|a, b| {
            ranks[b]
                .score
                .total_cmp(&ranks[a].score)
                .then_with(|| a.cmp(b))
        });
        // Only the strongest nonliteral matches seed expansion, limiting fan-out.
        let initial = if roots.is_empty() { 3.min(limit) } else { 0 };
        roots.extend(extra.iter().take(initial));
        let mut related = self.expand(&roots, depth, limit);
        for (i, hit) in related.iter().enumerate() {
            if let Some(rank) = ranks.get_mut(&hit.id) {
                rank.score += 1.0 / (61 + i) as f64;
            }
        }
        extra.sort_by(|a, b| {
            ranks[b]
                .score
                .total_cmp(&ranks[a].score)
                .then_with(|| a.cmp(b))
        });
        extra.truncate(limit);
        related.retain(|hit| !extra.contains(&hit.id));
        related.truncate(limit - extra.len());
        direct.extend(extra.into_iter().map(|id| (3, id)));
        let score = |id: &usize| ranks.get(id).map_or(0., |r| r.score);
        direct.sort_by(|(ra, a), (rb, b)| {
            ra.cmp(rb)
                .then_with(|| score(b).total_cmp(&score(a)))
                .then_with(|| a.cmp(b))
        });
        Retrieval {
            direct,
            ranks,
            related,
        }
    }
}

pub(super) fn search(
    vault: &Path,
    query: &str,
    graph_only: bool,
    depth: usize,
    limit: usize,
    semantic: bool,
) -> std::io::Result<()> {
    let entries = knowledge::catalog(vault);
    let graph = Graph::load(&entries)?;
    let ranks = if graph_only {
        HashMap::new()
    } else {
        hybrid::rank(vault, &entries, &graph, query, semantic)
    };
    let results = graph.retrieve(&entries, query, ranks, graph_only, depth, limit);
    let query = query.trim().to_lowercase();
    if results.direct.is_empty() {
        println!("No matching memory pages. Run cw memory ingest to index project overviews.");
        return Ok(());
    }
    for (rank, id) in results.direct {
        let item = &entries[id];
        let mut signals = Vec::new();
        if let Some(r) = results.ranks.get(&id) {
            if r.keyword {
                signals.push("FTS".to_string());
            }
            if let Some(score) = r.cosine {
                signals.push(format!("cosine {score:.3}"));
            }
        }
        let why = if signals.is_empty() {
            String::new()
        } else {
            format!(" ({})", signals.join(", "))
        };
        println!(
            "{} · {} · {}{why}",
            item.kind,
            item.title,
            item.path.display()
        );
        if !graph_only {
            for line in graph.nodes[&id]
                .body
                .lines()
                .filter(|l| l.starts_with("- ") && (rank != 2 || l.to_lowercase().contains(&query)))
                .take(if rank == 3 { 3 } else { usize::MAX })
            {
                println!("{line}");
            }
        }
    }
    for hit in results.related {
        let item = &entries[hit.id];
        println!(
            "+{} {} → {} · {} · {} (shared facts: {}, notes: {}, via [[{}]])",
            hit.depth,
            entries[hit.parent].title,
            item.kind,
            item.title,
            item.path.display(),
            hit.shared_facts,
            hit.shared_notes,
            hit.source
        );
        if !graph_only {
            println!("{}", graph.excerpt(&hit));
        }
    }
    Ok(())
}

pub(crate) fn priorities(
    vault: &Path,
    entries: &[CatalogEntry],
    question: &str,
    semantic: bool,
) -> Vec<usize> {
    let Ok(graph) = Graph::load(entries) else {
        return Vec::new();
    };
    let ranks = hybrid::rank(vault, entries, &graph, question, semantic);
    graph
        .retrieve(entries, question, ranks, false, 0, 8)
        .direct
        .into_iter()
        .map(|(_, id)| id)
        .take(8)
        .collect()
}

// Ask uses one-based catalog IDs. Never displace a page chosen by the judge.
pub(crate) fn related_excerpts(
    entries: &[CatalogEntry],
    picked: &mut Vec<usize>,
    max: usize,
) -> HashMap<usize, String> {
    let mut excerpts = HashMap::new();
    let limit = max.saturating_sub(picked.len()).min(2);
    if limit == 0
        || !picked
            .iter()
            .any(|&n| matches!(entries[n - 1].kind.as_str(), "entity" | "concept"))
    {
        return excerpts;
    }
    let Ok(graph) = Graph::load(entries) else {
        return excerpts;
    };
    let seeds: Vec<_> = picked.iter().map(|n| n - 1).collect();
    for hit in graph.expand(&seeds, 1, limit) {
        let n = hit.id + 1;
        picked.push(n);
        // Include the evidence for this edge, never unrelated manual annotations.
        excerpts.insert(n,format!("Related to E{} through [[{}]] (shared evidence alone does not establish causation).\n{}",hit.parent+1,hit.source,graph.excerpt(&hit)));
    }
    excerpts
}

// Share fact IDs between nodes instead of serializing every pair of pages
// connected to a popular source. No client-supplied path is opened.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub(crate) fn web_snapshot(vault: &Path) -> std::io::Result<serde_json::Value> {
    use serde_json::json;
    let entries = knowledge::catalog(vault);
    let graph = Graph::load(&entries)?;
    let mut nodes = Vec::new();
    let mut facts = Vec::new();
    let mut ids = HashMap::new();
    for (id, evidence) in &graph.nodes {
        let entry = &entries[*id];
        let mut refs = Vec::new();
        for line in &evidence.lines {
            let index = ids.entry(line).or_insert_with(|| {
                let sources: Vec<_> = SOURCE
                    .captures_iter(line)
                    .map(|m| m[1].to_owned())
                    .collect();
                let clean = SOURCE.replace_all(line, "");
                let (section, text) = clean
                    .trim_start_matches("- **")
                    .split_once("** · ")
                    .unwrap_or(("", clean.trim()));
                facts.push(json!({"section":section,"text":text.trim(),"sources":sources}));
                facts.len() - 1
            });
            refs.push(*index);
        }
        if !refs.is_empty() {
            nodes.push(json!({"title":entry.title,"kind":entry.kind,"facts":refs}));
        }
    }
    Ok(json!({"nodes":nodes,"facts":facts}))
}
