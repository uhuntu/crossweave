use super::{
    decode_charset, encoded_word, is_wsp, py_isspace, quote_string, unhex, unstructured, Errors,
};

const SPECIALS: &str = "()<>@,:;.\\\"[]";
const TSPECIALS: &str = "()<>@,:;\\\"[]/?=";

fn skip_comment(s: &str, mut i: usize) -> usize {
    let b = s.as_bytes();
    let mut depth = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    b.len()
}

fn skip_cfws(s: &str, mut i: usize) -> usize {
    let b = s.as_bytes();
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' => i += 1,
            b'(' => i = skip_comment(s, i),
            _ => break,
        }
    }
    i
}

/// Parse a quoted string starting at `s[i] == '"'`; returns content and the end index.
fn quoted_string(s: &str, i: usize) -> (String, usize) {
    // (text, is_fws, is_encoded_word)
    let mut toks: Vec<(String, bool, bool)> = Vec::new();
    let mut j = i + 1;
    while j < s.len() {
        let rest = &s[j..];
        if rest.starts_with('"') {
            j += 1;
            return (toks.into_iter().map(|t| t.0).collect(), j);
        }
        if rest.starts_with(is_wsp) {
            let n = rest.len() - rest.trim_start_matches(is_wsp).len();
            toks.push((rest[..n].to_string(), true, false));
            j += n;
            continue;
        }
        if rest.starts_with("=?") {
            if let Ok((text, used)) = encoded_word(rest) {
                let n = toks.len();
                if n > 1 && toks[n - 1].1 && toks[n - 2].2 {
                    toks[n - 1].0.clear();
                }
                toks.push((text, false, true));
                j += used;
                continue;
            }
        }
        let mut text = String::new();
        let mut chars = rest.char_indices();
        let mut end = rest.len();
        while let Some((k, c)) = chars.next() {
            if c == '"' || is_wsp(c) {
                end = k;
                break;
            }
            if c == '\\' {
                if let Some((_, n)) = chars.next() {
                    text.push(n);
                }
                continue;
            }
            text.push(c);
        }
        toks.push((text, false, false));
        j += end;
    }
    (toks.into_iter().map(|t| t.0).collect(), s.len())
}

#[derive(Debug)]
enum Tok {
    Ws,
    Atom(String, bool),
    Quoted(String),
    Sp(char),
    Literal(String),
}

fn address_tokens(s: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().unwrap_or(' ');
        if is_wsp(c) || c == '(' {
            i = skip_cfws(s, i);
            if !matches!(toks.last(), Some(Tok::Ws)) {
                toks.push(Tok::Ws);
            }
        } else if c == '"' {
            let (text, end) = quoted_string(s, i);
            toks.push(Tok::Quoted(text));
            i = end;
        } else if c == '[' {
            let end = rest.find(']').map_or(s.len(), |k| i + k + 1);
            toks.push(Tok::Literal(s[i..end].to_string()));
            i = end;
        } else if "<>@,:;.".contains(c) {
            toks.push(Tok::Sp(c));
            i += 1;
        } else if SPECIALS.contains(c) {
            i += 1;
        } else {
            if rest.starts_with("=?") {
                if let Ok((text, used)) = encoded_word(rest) {
                    toks.push(Tok::Atom(text, true));
                    i += used;
                    continue;
                }
            }
            let n = rest
                .find(|c: char| is_wsp(c) || SPECIALS.contains(c))
                .unwrap_or(rest.len());
            toks.push(Tok::Atom(rest[..n].to_string(), false));
            i += n;
        }
    }
    toks
}

fn phrase_value(toks: &[Tok]) -> String {
    let mut out = String::new();
    let (mut started, mut pending, mut last_ew) = (false, false, false);
    for tok in toks {
        let (text, ew) = match tok {
            Tok::Ws => {
                pending = true;
                continue;
            }
            Tok::Atom(t, ew) => (t.as_str(), *ew),
            Tok::Quoted(t) => (t.as_str(), false),
            Tok::Sp('.') => (".", false),
            _ => continue,
        };
        if started && pending && !(last_ew && ew) {
            out.push(' ');
        }
        out.push_str(text);
        (started, pending, last_ew) = (true, false, ew);
    }
    out
}

fn addr_spec(toks: &[Tok]) -> (String, String) {
    let at = toks.iter().position(|t| matches!(t, Tok::Sp('@')));
    let (local, domain) = match at {
        Some(k) => (&toks[..k], &toks[k + 1..]),
        None => (toks, &toks[toks.len()..]),
    };
    let mut lp = String::new();
    let (mut started, mut pending, mut last_dot) = (false, false, false);
    for tok in local {
        match tok {
            Tok::Ws => pending = true,
            Tok::Sp('.') => {
                lp.push('.');
                (started, pending, last_dot) = (true, false, true);
            }
            Tok::Atom(t, _) | Tok::Quoted(t) | Tok::Literal(t) => {
                if started && pending && !last_dot {
                    lp.push(' ');
                }
                lp.push_str(t);
                (started, pending, last_dot) = (true, false, false);
            }
            _ => {}
        }
    }
    let mut dom = String::new();
    for tok in domain {
        match tok {
            Tok::Sp('.') => dom.push('.'),
            Tok::Atom(t, _) | Tok::Quoted(t) | Tok::Literal(t) => dom.push_str(t),
            _ => {}
        }
    }
    let dom: String = dom.split(py_isspace).collect();
    (lp, dom)
}

fn address_str(display: &str, local: &str, domain: &str) -> String {
    let dot_atom_ends = |c: char| (SPECIALS.contains(c) && c != '.') || is_wsp(c);
    let lp = if local.contains(dot_atom_ends) {
        quote_string(local)
    } else {
        local.to_string()
    };
    let spec = if !domain.is_empty() {
        format!("{lp}@{domain}")
    } else if lp.is_empty() {
        "<>".to_string()
    } else {
        lp
    };
    let disp = if display.contains(|c| SPECIALS.contains(c)) {
        quote_string(display)
    } else {
        display.to_string()
    };
    if disp.is_empty() {
        return spec;
    }
    format!("{disp} <{}>", if spec == "<>" { "" } else { &spec })
}

fn mailbox(toks: &[Tok], i: &mut usize, in_group: bool) -> Option<String> {
    let stop = |t: &Tok| matches!(t, Tok::Sp(',')) || (in_group && matches!(t, Tok::Sp(';')));
    let start = *i;
    let n = toks.len();
    let mut j = start;
    while j < n && !stop(&toks[j]) && !matches!(toks[j], Tok::Sp('<') | Tok::Sp('@')) {
        j += 1;
    }
    let result = if j < n && matches!(toks[j], Tok::Sp('<')) {
        let display = phrase_value(&toks[start..j]);
        let mut k = j + 1;
        while k < n && matches!(toks[k], Tok::Ws) {
            k += 1;
        }
        if k < n && matches!(toks[k], Tok::Sp('@')) {
            while k < n && !matches!(toks[k], Tok::Sp(':') | Tok::Sp('>')) {
                k += 1;
            }
            if k < n && matches!(toks[k], Tok::Sp(':')) {
                k += 1;
            }
        }
        let a = k;
        while k < n && !matches!(toks[k], Tok::Sp('>')) && !stop(&toks[k]) {
            k += 1;
        }
        let (local, domain) = addr_spec(&toks[a..k]);
        while k < n && !stop(&toks[k]) {
            k += 1;
        }
        *i = k;
        Some(address_str(&display, &local, &domain))
    } else {
        let mut k = start;
        while k < n && !stop(&toks[k]) {
            k += 1;
        }
        *i = k;
        let (local, domain) = addr_spec(&toks[start..k]);
        (!local.is_empty() || !domain.is_empty()).then(|| address_str("", &local, &domain))
    };
    if *i == start {
        *i += 1;
    }
    result
}

/// `str(AddressHeader)`: the address list in Python's normalized form.
pub fn address_list(value: &str) -> String {
    let toks = address_tokens(value);
    let n = toks.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if matches!(toks[i], Tok::Ws | Tok::Sp(',')) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n
            && matches!(
                toks[j],
                Tok::Ws | Tok::Atom(..) | Tok::Quoted(_) | Tok::Sp('.')
            )
        {
            j += 1;
        }
        if j < n && matches!(toks[j], Tok::Sp(':')) {
            let display = phrase_value(&toks[i..j]);
            i = j + 1;
            let mut members = Vec::new();
            loop {
                while i < n && matches!(toks[i], Tok::Ws | Tok::Sp(',')) {
                    i += 1;
                }
                if i >= n {
                    break;
                }
                if matches!(toks[i], Tok::Sp(';')) {
                    i += 1;
                    break;
                }
                if let Some(mb) = mailbox(&toks, &mut i, true) {
                    members.push(mb);
                }
            }
            let disp = if display.contains(|c| SPECIALS.contains(c)) {
                quote_string(&display)
            } else {
                display
            };
            let list = members.join(", ");
            let list = if list.is_empty() {
                list
            } else {
                format!(" {list}")
            };
            out.push(format!("{disp}:{list};"));
        } else if let Some(mb) = mailbox(&toks, &mut i, false) {
            out.push(mb);
        }
    }
    out.join(", ")
}


struct RawParam {
    name: String,
    section: u32,
    extended: bool,
    charset: Option<String>,
    value: String,
}

fn attr_end(c: char) -> bool {
    TSPECIALS.contains(c) || "*'%".contains(c) || is_wsp(c)
}

fn ext_attr_end(c: char) -> bool {
    c != '%' && attr_end(c)
}

fn run(s: &str, i: usize, end: impl Fn(char) -> bool) -> usize {
    i + s[i..].find(end).unwrap_or(s.len() - i)
}

/// `get_value`: a quoted string or extended attribute text.
fn param_value(s: &str, i: usize) -> Option<(String, usize)> {
    let i = skip_cfws(s, i);
    if i >= s.len() {
        return None;
    }
    let (text, j) = if s[i..].starts_with('"') {
        quoted_string(s, i)
    } else {
        let j = run(s, i, ext_attr_end);
        if j == i {
            return None;
        }
        (s[i..j].to_string(), j)
    };
    Some((text, skip_cfws(s, j)))
}

/// `get_parameter`; `None` where Python raises `HeaderParseError`.
fn parameter(s: &str, i: usize) -> Option<(RawParam, usize)> {
    let mut i = skip_cfws(s, i);
    let j = run(s, i, attr_end);
    if j == i {
        return None;
    }
    let mut param = RawParam {
        name: s[i..j].to_string(),
        section: 0,
        extended: false,
        charset: None,
        value: String::new(),
    };
    i = skip_cfws(s, j);
    if i >= s.len() || s[i..].starts_with(';') {
        return Some((param, i));
    }
    if s[i..].starts_with('*') {
        let digits = run(s, i + 1, |c| !c.is_ascii_digit());
        if digits > i + 1 {
            param.section = s[i + 1..digits].parse().unwrap_or(u32::MAX);
            i = digits;
        }
        if i >= s.len() {
            return None;
        }
        if s[i..].starts_with('*') {
            param.extended = true;
            i += 1;
        }
    }
    if !s[i..].starts_with('=') {
        return None;
    }
    i = skip_cfws(s, i + 1);
    let mut token = None;
    if !s[i..].starts_with('\'') {
        let (text, j) = param_value(s, i)?;
        token = Some(text);
        i = j;
    }
    if (!param.extended || param.section > 0) && !s[i..].starts_with('\'') {
        param.value = token.unwrap_or_default();
        return Some((param, i));
    }
    if i >= s.len() {
        param.value = token.unwrap_or_default();
        return Some((param, i));
    }
    param.charset = Some(token.unwrap_or_default());
    if !s[i..].starts_with('\'') {
        return None;
    }
    i += 1;
    if !s[i..].starts_with('\'') {
        i = run(s, i, attr_end);
        if !s[i..].starts_with('\'') {
            return None;
        }
    }
    i += 1;
    let (text, j) = param_value(s, i)?;
    param.value = text;
    Some((param, j))
}

/// Skip `get_invalid_parameter` text up to the next top-level `;`.
fn skip_invalid(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s[i..].starts_with(';') {
        if s[i..].starts_with('"') {
            i = quoted_string(s, i).1;
        } else if s[i..].starts_with('(') {
            i = skip_comment(s, i);
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    i
}

fn percent_decode(s: &str) -> Vec<u8> {
    unhex(s.as_bytes(), b'%')
}

/// `MimeParameters.params`: decoded parameters in first-seen order.
pub(super) fn mime_params(s: &str) -> Vec<(String, String)> {
    let mut raw: Vec<RawParam> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        match parameter(s, i) {
            Some((param, j)) => {
                raw.push(param);
                i = j;
            }
            None => {
                let j = skip_cfws(s, i);
                if j >= s.len() {
                    break;
                }
                i = if s[j..].starts_with(';') {
                    j
                } else {
                    skip_invalid(s, j)
                };
            }
        }
        if i < s.len() && !s[i..].starts_with(';') {
            i = skip_invalid(s, i);
        }
        if i < s.len() {
            i += 1;
        }
    }
    let mut groups: Vec<(String, Vec<RawParam>)> = Vec::new();
    for param in raw {
        match groups.iter_mut().find(|g| g.0 == param.name) {
            Some(g) => g.1.push(param),
            None => groups.push((param.name.clone(), vec![param])),
        }
    }
    let mut out = Vec::new();
    for (name, mut parts) in groups {
        parts.sort_by_key(|p| p.section);
        if !parts[0].extended && parts.len() > 1 && parts[1].section == 0 {
            parts.truncate(1);
        }
        let charset = parts[0]
            .charset
            .clone()
            .unwrap_or_else(|| "us-ascii".into());
        let mut value = String::new();
        let mut index = 0;
        for part in &parts {
            if part.section != index && !part.extended {
                continue;
            }
            index += 1;
            if part.extended {
                value.push_str(&decode_charset(
                    &percent_decode(&part.value),
                    &charset,
                    Errors::Escape,
                ));
            } else {
                value.push_str(&part.value);
            }
        }
        out.push((name, value));
    }
    out
}

/// Skip a leading MIME token (`get_token`) and return it with the end index.
pub(super) fn mime_token(s: &str) -> (Option<String>, usize) {
    let i = skip_cfws(s, 0);
    let j = run(s, i, |c| TSPECIALS.contains(c) || is_wsp(c));
    if j == i {
        return (None, i);
    }
    (Some(s[i..j].to_lowercase()), skip_cfws(s, j))
}

pub(super) fn params_part(s: &str) -> &str {
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with(';') {
            return &s[i + 1..];
        }
        if s[i..].starts_with('"') {
            i = quoted_string(s, i).1;
        } else if s[i..].starts_with('(') {
            i = skip_comment(s, i);
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    ""
}

fn atom_end(c: char) -> bool {
    SPECIALS.contains(c) || is_wsp(c)
}

/// `get_dot_atom_text`: the end index, or `None` where Python raises.
fn dot_atom_text(s: &str, i: usize) -> Option<usize> {
    let mut i = i;
    if s[i..].chars().next().is_none_or(atom_end) {
        return None;
    }
    let mut last_dot = false;
    while s[i..].chars().next().is_some_and(|c| !atom_end(c)) {
        i = run(s, i, atom_end);
        last_dot = false;
        if s[i..].starts_with('.') {
            i += 1;
            last_dot = true;
        }
    }
    (!last_dot).then_some(i)
}

/// Skip a run of `get_obs_local_part` words up to a phrase-ending special.
fn obs_local_part(s: &str, i: usize) -> Option<usize> {
    let mut j = i;
    while j < s.len() {
        let rest = &s[j..];
        if rest.starts_with('"') {
            j = quoted_string(s, j).1;
        } else if rest.starts_with('(') {
            j = skip_comment(s, j);
        } else if rest.starts_with(|c| ")<>@,:;[]".contains(c)) {
            break;
        } else {
            j += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    (j > i).then_some(j)
}

fn no_fold_literal(s: &str, i: usize) -> Option<usize> {
    if !s[i..].starts_with('[') {
        return None;
    }
    let end = s[i..].find(']')?;
    let inner = &s[i + 1..i + end];
    (!inner.contains(['[', '\\']) && !inner.contains(is_wsp)).then_some(i + end + 1)
}

/// `get_domain` as used for an obsolete msg-id right side.
fn obs_domain(s: &str, i: usize) -> Option<usize> {
    let mut j = skip_cfws(s, i);
    if j >= s.len() {
        return None;
    }
    if s[j..].starts_with('[') {
        let end = s[j..].find(']').map_or(s.len(), |k| j + k + 1);
        return Some(skip_cfws(s, end));
    }
    let atom = |j: usize| {
        let k = skip_cfws(s, j);
        let e = run(s, k, atom_end);
        (e > k).then(|| skip_cfws(s, e))
    };
    j = match dot_atom_text(s, j) {
        Some(e) => skip_cfws(s, e),
        None => atom(j)?,
    };
    if s[j..].starts_with('@') {
        return None;
    }
    while s[j..].starts_with('.') {
        j = atom(j + 1)?;
    }
    Some(j)
}

/// `get_msg_id`: the rendered msg-id and the index after it.
fn msg_id(s: &str) -> Option<(String, usize)> {
    let mut i = skip_cfws(s, 0);
    if !s[i..].starts_with('<') {
        return None;
    }
    i += 1;
    i = dot_atom_text(s, i).or_else(|| obs_local_part(s, i))?;
    if !s[i..].starts_with('@') {
        let mut out = s[..i].to_string();
        if s[i..].starts_with('>') {
            out.push('>');
            i += 1;
        }
        return Some((out, i));
    }
    i += 1;
    i = dot_atom_text(s, i)
        .or_else(|| no_fold_literal(s, i))
        .or_else(|| obs_domain(s, i))?;
    let mut out = s[..i].to_string();
    if s[i..].starts_with('>') {
        i += 1;
    }
    out.push('>');
    let end = skip_cfws(s, i);
    out.push_str(&s[i..end]);
    Some((out, end))
}

/// Python renders unterminated comments and quoted strings with their closing
/// delimiters, and such a token always runs to the end of the value.
fn close_delimiters(mut text: String) -> String {
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for c in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' if depth == 0 => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted && depth > 0 => depth -= 1,
            _ => {}
        }
    }
    if quoted {
        text.push('"');
    }
    text.extend(std::iter::repeat_n(')', depth));
    text
}

/// `str(MessageIDHeader)`.
pub(super) fn message_id(value: &str) -> String {
    match msg_id(value) {
        Some((id, _)) => close_delimiters(id),
        None => unstructured(value),
    }
}

/// `str(ReferencesHeader)`.
pub(super) fn message_ids(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix(',') {
            out.push(' ');
            rest = r;
            continue;
        }
        match msg_id(rest) {
            Some((id, end)) => {
                out.push_str(&close_delimiters(id));
                rest = &rest[end..];
            }
            None => {
                out.push_str(&unstructured(rest));
                break;
            }
        }
    }
    out
}

