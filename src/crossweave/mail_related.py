"""Local bilingual query expansion and ranked search over the mail index."""
from __future__ import annotations

import http.client
import json
import re
from functools import lru_cache

# Domain terms whose literal translations differ from controller terminology.
_ALIASES = (
    ("rain mode", "rain immunity", "rainmode", "雨水模式", "雨天模式", "防雨模式"),
    ("ghost touch", "false touch", "phantom touch", "误触", "誤觸"),
    ("max finger count", "maximum finger count", "最大触摸点数", "最大觸控點數"),
)


@lru_cache(maxsize=64)
def expand(query):
    """Use a loopback-only connection without proxy settings or redirects."""
    conn = http.client.HTTPConnection("127.0.0.1", 11434, timeout=75)
    try:
        group = {"type": "array", "items": {"type": "string"}, "minItems": 4, "maxItems": 5}
        request = {
            "model": "qwen3:8b", "stream": False, "think": False,
            "options": {"temperature": 0, "num_predict": 256, "num_ctx": 1024},
            "format": {"type": "object", "properties": {"english": group, "chinese": group},
                       "required": ["english", "chinese"]},
            "system": ("Return technical search synonyms and names of features addressing the issue. "
                       "english: 5 short English phrases, e.g. installer hangs, installation stuck, "
                       "setup freezes. chinese: 5 Chinese terms, 2-4 characters each. "
                       "Use only one language per item, no slashes or explanations."),
            "prompt": query,
        }
        conn.request("POST", "/api/generate", json.dumps(request), {"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError("Local model unavailable")
        groups = json.loads(json.loads(response.read(65536))["response"])
        words = groups["english"] + groups["chinese"]
        if not isinstance(words, list):
            raise ValueError("Expected a list")
        suggestions = [term.strip() for s in words[:10] if isinstance(s, str)
                       for term in re.split(r"[/／]", s) if 2 <= len(term.strip()) <= 64]
        if not suggestions:
            raise ValueError("No local suggestions")
        return suggestions[:12]
    finally:
        conn.close()


def related(db, query, limit, offset):
    from .mail import _HAN

    query = query.strip()
    if not 1 <= len(query) <= 512:
        raise ValueError("Enter 1–512 characters")
    terms = [query]
    if re.search(r"(水|雨|wet|rain)", query, re.I) and re.search(r"触|觸|touch|屏", query, re.I):
        terms.extend(_ALIASES[0])
    for group in _ALIASES:
        if any(word in query.lower() for word in group):
            terms.extend(group)
    try:
        terms.extend(expand(query))
        mode = "local_query_expansion"
    except (OSError, http.client.HTTPException, KeyError, ValueError, TypeError):
        mode = "keyword_fallback"

    # Keep model output out of SQL and quote each FTS literal independently.
    clauses = {}
    for term in terms:
        tokens = re.findall(r"[a-zA-Z0-9]+|"+_HAN.pattern, term.lower())
        parts = []
        for token in tokens:
            if _HAN.fullmatch(token):
                parts.append('han : "' + " ".join(token) + '"')
            else:
                parts.append('"' + token + '"')
        if parts and len(parts) <= 24:
            clauses.setdefault(" AND ".join(parts), term)
    if not clauses:
        raise ValueError("No searchable words")
    match = " OR ".join(f"({part})" for part in clauses)
    sql = """SELECT id,date,subject,sender,
        snippet(content,4,'[',']','…',40) AS excerpt
        FROM content JOIN messages ON messages.rowid=content.rowid
        WHERE content MATCH ?
        ORDER BY bm25(content,8,0,0,2,1,1), stamp DESC,id LIMIT ? OFFSET ?"""
    rows = db.execute(sql, (match, max(1, min(limit, 50)), max(0, offset)))
    return {"mode": mode, "terms": list(clauses.values()), "results": [dict(r) for r in rows]}
