use super::{extract_bracket_citations, replace_bracket_citations, HashSet, OWN_MARKER};

struct Fact<'a> {
    section: &'a str,
    text: String,
    sources: HashSet<usize>,
}

fn facts(body: &str, count: usize) -> Result<Vec<Fact<'_>>, String> {
    let mut section = "";
    let mut result = Vec::new();
    if body.contains(OWN_MARKER) || body.contains("## 来源 / Notes") {
        return Err("generated page contains a reserved boundary".into());
    }
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(title) = line.strip_prefix("## ") {
            section = title.trim();
            continue;
        }
        let Some(item) = ["- ", "* ", "+ "]
            .into_iter()
            .find_map(|prefix| line.strip_prefix(prefix))
        else {
            return Err(format!("expected a heading or cited bullet: {line}"));
        };
        let sources = extract_bracket_citations(item, 'N');
        let text = replace_bracket_citations(item, 'N', |_, _| String::new());
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if section.is_empty()
            || text.is_empty()
            || sources.is_empty()
            || sources.iter().any(|n| !(1..=count).contains(n))
            || text.contains("[N")
            || item.contains("|N")
        {
            return Err(format!("invalid fact or note citation: {line}"));
        }
        result.push(Fact {
            section,
            text,
            sources,
        });
    }
    if result.is_empty() {
        return Err("no cited facts".into());
    }
    Ok(result)
}

pub(super) fn validate(
    previous: Option<&str>,
    candidate: &str,
    count: usize,
    changed: &HashSet<usize>,
) -> Result<(), String> {
    if candidate.contains("[CONFLICT]") {
        return Err("judge reported conflicting evidence".into());
    }
    let new = facts(candidate, count)?;
    let Some(previous) = previous else {
        return Ok(());
    };
    let old = facts(previous, count)?;
    let mut replacements = new
        .iter()
        .filter(|n| {
            matches!(n.section, "Current state" | "现状" | "Open" | "还没解决")
                && !n.sources.is_disjoint(changed)
                && !old.iter().any(|o| o.text == n.text)
        })
        .collect::<Vec<_>>();
    for fact in &old {
        if new
            .iter()
            .any(|n| n.text == fact.text && fact.sources.is_subset(&n.sources))
        {
            continue;
        }
        // Status can advance and open items can close with fresh evidence.
        if matches!(fact.section, "Current state" | "现状" | "Open" | "还没解决") {
            if let Some(index) = replacements
                .iter()
                .position(|n| !n.sources.is_disjoint(&fact.sources))
            {
                replacements.swap_remove(index);
                continue;
            }
        }
        return Err(format!("lost or changed fact or evidence: {}", fact.text));
    }
    for fact in &new {
        if fact.sources.is_disjoint(changed)
            && !old
                .iter()
                .any(|o| o.text == fact.text && fact.sources.is_subset(&o.sources))
        {
            return Err(format!("new claim without updated evidence: {}", fact.text));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_valid_evidence_on_every_fact() {
        for bad in [
            "missing",
            "zero [N0]",
            "unknown [N1][N3]",
            "bad [Nx][N1]",
            "lost [[gone|N1]][N1]",
            "[CONFLICT] unresolved [N2]",
        ] {
            let body = format!("## Summary\n- ok [N1]\n- {bad}");
            assert!(validate(None, &body, 2, &HashSet::new()).is_err(), "{bad}");
        }
    }

    #[test]
    fn protect_durable_facts_and_sources() {
        let old = "## Key decisions\n- Keep Rust [N2][N3]";
        let check = |s: &str| validate(Some(old), s, 3, &HashSet::from([1]));
        assert!(check("## Key decisions\n- Keep Rust [N2]").is_err());
        assert!(check("## Key decisions\n- Drop Rust [N1][N2][N3]").is_err());
        assert!(check(&format!("{old}\n- New [N2]")).is_err());
        assert!(check(&format!("{old}\n- New [N1]")).is_ok());
    }

    #[test]
    fn require_distinct_evidence_for_each_status_replacement() {
        let old = "## Open\n- A [N2]\n- B [N3]";
        let check = |s: &str| validate(Some(old), s, 3, &HashSet::from([1]));
        assert!(check("## Current state\n- Done [N1][N2][N3]").is_err());
        assert!(check("## Current state\n- A done [N1][N2]\n- B done [N1]").is_err());
        assert!(check("## Current state\n- A done [N1][N2]\n- B done [N1][N3]").is_ok());
    }
}
