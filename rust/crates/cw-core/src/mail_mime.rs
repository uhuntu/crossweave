//! MIME parsing that mirrors Python's `email` package with `policy.default`.
//!
//! The mail index stores header and body text the way the original Python
//! implementation produced it, so index databases built by Python stay valid
//! and incremental updates do not mix two different text renderings.
use encoding_rs::Encoding;
use regex::bytes::Regex as BytesRegex;
use std::sync::OnceLock;

const SPECIALS: &str = "()<>@,:;.\\\"[]";
const TSPECIALS: &str = "()<>@,:;\\\"[]/?=";
const DAYNAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const MONTHNAMES: [&str; 24] = [
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Python's `str.isspace` for one character.
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python's `str.strip()` without arguments.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_isspace)
}

/// Python's `str.splitlines()` (line breaks are not kept).
pub fn py_splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if brk {
            out.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(_, '\n')) = iter.peek() {
                    iter.next();
                    end += 1;
                }
            }
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn is_wsp(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn quote_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `email.utils.unquote`.
fn unquote(s: &str) -> String {
    if s.len() > 1 {
        if s.starts_with('"') && s.ends_with('"') {
            return s[1..s.len() - 1]
                .replace("\\\\", "\\")
                .replace("\\\"", "\"");
        }
        if s.starts_with('<') && s.ends_with('>') {
            return s[1..s.len() - 1].to_string();
        }
    }
    s.to_string()
}

/// How undecodable bytes are handled, matching the two paths in Python.
#[derive(Clone, Copy, PartialEq)]
enum Errors {
    /// `bytes.decode(charset, "replace")`, used for message bodies.
    Replace,
    /// `decode(charset, "surrogateescape")` followed by `_sanitize`, used in headers.
    Escape,
}

fn latin1(data: &[u8]) -> String {
    data.iter().map(|&b| b as char).collect()
}

/// Python codec lookup reduced to the decoders that matter for mail.
enum Codec {
    Ascii,
    Latin1,
    Utf8,
    Utf16,
    Other(&'static Encoding),
    Unknown,
}

/// `encodings.normalize_encoding` plus the aliases Python ships, mapped to encoding_rs.
fn codec(charset: &str) -> Codec {
    let lower = charset.trim().to_lowercase();
    let mut key = String::new();
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() {
            key.push(c);
        }
    }
    let find = |label: &str| Encoding::for_label(label.as_bytes());
    let enc = match key.as_str() {
        "ascii" | "usascii" | "646" | "us" | "ansix341968" | "ansix341986" | "cp367"
        | "csascii" | "ibm367" | "iso646us" | "iso646irv1991" | "isoir6" => return Codec::Ascii,
        "latin1" | "latin" | "l1" | "iso88591" | "8859" | "cp819" | "iso885911987" | "isoir100"
        | "ibm819" | "csisolatin1" => return Codec::Latin1,
        "utf8" | "u8" | "utf" | "cp65001" | "utf8ucs2" | "utf8ucs4" => return Codec::Utf8,
        "utf16" | "u16" => return Codec::Utf16,
        "utf16le" => Some(encoding_rs::UTF_16LE),
        "utf16be" => Some(encoding_rs::UTF_16BE),
        "gbk" | "cp936" | "ms936" | "936" | "gb2312" | "chinese" | "euccn" | "eucgb2312cn"
        | "gb231280" | "gb23121980" | "isoir58" | "csiso58gb231280" => Some(encoding_rs::GBK),
        "gb18030" | "gb180302000" => Some(encoding_rs::GB18030),
        "big5" | "big5tw" | "csbig5" | "cp950" | "ms950" | "950" | "big5hkscs" | "hkscs" => {
            Some(encoding_rs::BIG5)
        }
        "shiftjis" | "sjis" | "csshiftjis" | "cp932" | "ms932" | "mskanji" | "932" => {
            Some(encoding_rs::SHIFT_JIS)
        }
        "eucjp" | "ujis" | "uujis" => Some(encoding_rs::EUC_JP),
        "iso2022jp" | "csiso2022jp" => Some(encoding_rs::ISO_2022_JP),
        "euckr" | "korean" | "ksc5601" | "ksc56011987" | "ksx1001" | "cseuckr" | "isoir149"
        | "cp949" | "ms949" | "uhc" | "949" => Some(encoding_rs::EUC_KR),
        "koi8r" => Some(encoding_rs::KOI8_R),
        "koi8u" => Some(encoding_rs::KOI8_U),
        "cp866" | "866" | "ibm866" => Some(encoding_rs::IBM866),
        _ => {
            let digits = |p: &str| {
                key.strip_prefix(p)
                    .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))
            };
            if let Some(n) = digits("windows")
                .or_else(|| digits("cp"))
                .filter(|n| n.len() == 4)
            {
                find(&format!("windows-{n}"))
            } else if let Some(n) = digits("iso8859").filter(|n| !n.is_empty()) {
                find(&format!("iso-8859-{n}"))
            } else {
                find(&lower).or_else(|| find(&lower.replace('_', "-")))
            }
        }
    };
    enc.map_or(Codec::Unknown, Codec::Other)
}

fn decode_charset(data: &[u8], charset: &str, errors: Errors) -> String {
    // Raw 8-bit charset names in headers reach Python's codec lookup as
    // surrogates, which always fails there.
    let charset = if errors == Errors::Escape && !charset.is_ascii() {
        ""
    } else {
        charset
    };
    match codec(charset) {
        Codec::Ascii => {
            if errors == Errors::Escape || data.is_ascii() {
                return String::from_utf8_lossy(data).into_owned();
            }
            data.iter()
                .map(|&b| if b < 0x80 { b as char } else { '\u{fffd}' })
                .collect()
        }
        Codec::Latin1 => latin1(data),
        Codec::Utf8 | Codec::Unknown => String::from_utf8_lossy(data).into_owned(),
        Codec::Utf16 => {
            // Python's utf-16 codec reads the byte order mark and drops it.
            let (enc, body) = match data {
                [0xfe, 0xff, rest @ ..] => (encoding_rs::UTF_16BE, rest),
                [0xff, 0xfe, rest @ ..] => (encoding_rs::UTF_16LE, rest),
                _ => (encoding_rs::UTF_16LE, data),
            };
            enc.decode_without_bom_handling(body).0.into_owned()
        }
        Codec::Other(enc) => enc.decode_without_bom_handling(data).0.into_owned(),
    }
}

/// `binascii.a2b_base64` in non-strict mode (CPython 3.14): padding never ends
/// decoding, it only satisfies the final length check.
fn a2b_base64(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let (mut quad, mut left, mut pads) = (0u8, 0u32, 0u8);
    for &c in data {
        if c == b'=' {
            pads = pads.saturating_add(1);
            continue;
        }
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        } as u32;
        pads = 0;
        match quad {
            0 => {
                left = v;
                quad = 1;
            }
            1 => {
                out.push(((left << 2) | (v >> 4)) as u8);
                left = v & 0xf;
                quad = 2;
            }
            2 => {
                out.push(((left << 4) | (v >> 2)) as u8);
                left = v & 3;
                quad = 3;
            }
            _ => {
                out.push(((left << 6) | v) as u8);
                quad = 0;
            }
        }
    }
    let complete = quad == 0 || (quad != 1 && quad as u32 + pads as u32 >= 4);
    complete.then_some(out)
}

fn strict_base64(data: &[u8]) -> bool {
    let body = data.iter().rposition(|&c| c != b'=').map_or(0, |i| i + 1);
    let pads = data.len() - body;
    data.len().is_multiple_of(4)
        && pads <= 2
        && data[..body]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/')
        && (pads == 0 || (body % 4) + pads == 4)
}

/// `email._encoded_words.decode_b`: the decoded bytes and whether a defect was found.
fn decode_b(encoded: &[u8]) -> (Vec<u8>, bool) {
    let pad_err = encoded.len() % 4;
    let mut padded = encoded.to_vec();
    if pad_err != 0 {
        padded.extend(std::iter::repeat_n(b'=', 4 - pad_err));
    }
    if strict_base64(&padded) {
        if let Some(out) = a2b_base64(&padded) {
            return (out, pad_err != 0);
        }
    }
    if let Some(out) = a2b_base64(encoded) {
        return (out, true);
    }
    let mut padded = encoded.to_vec();
    padded.extend_from_slice(b"==");
    if let Some(out) = a2b_base64(&padded) {
        return (out, true);
    }
    (encoded.to_vec(), true)
}

/// `binascii.a2b_qp(data, header=False)`.
fn a2b_qp(data: &[u8]) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] != b'=' {
            out.push(data[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= data.len() {
            break;
        }
        if data[i] == b'\n' || data[i] == b'\r' {
            if data[i] != b'\n' {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
            }
            if i < data.len() {
                i += 1;
            }
        } else if data[i] == b'=' {
            out.push(b'=');
            i += 1;
        } else if let (Some(a), Some(b)) = (hex(data[i]), data.get(i + 1).and_then(|&c| hex(c))) {
            out.push((a * 16 + b) as u8);
            i += 2;
        } else {
            out.push(b'=');
        }
    }
    out
}

/// Replace `=XX` escapes, keeping anything else (`_q_byte_subber`).
fn unhex(data: &[u8], prefix: u8) -> Vec<u8> {
    let hex = |i: usize| data.get(i).and_then(|&c| (c as char).to_digit(16));
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == prefix {
            if let (Some(a), Some(b)) = (hex(i + 1), hex(i + 2)) {
                out.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

fn q_decode(data: &[u8]) -> Vec<u8> {
    let spaced: Vec<u8> = data
        .iter()
        .map(|&c| if c == b'_' { b' ' } else { c })
        .collect();
    unhex(&spaced, b'=')
}

enum EwError {
    /// `HeaderParseError`: no closing `?=`.
    Parse,
    /// `_InvalidEwError`: the word has the wrong shape.
    Invalid,
}

/// `_header_value_parser.get_encoded_word`: decoded text and bytes consumed.
fn encoded_word(value: &str) -> Result<(String, usize), EwError> {
    let rest = &value[2..];
    let first = rest.find("?=").ok_or(EwError::Parse)?;
    let mut tok_end = first;
    let mut consumed = 2 + first + 2;
    let remstr = &rest[first + 2..];
    let hexd = |b: Option<&u8>| b.is_some_and(|c| c.is_ascii_hexdigit());
    let rb = remstr.as_bytes();
    if rb.len() > 1 && hexd(rb.first()) && hexd(rb.get(1)) && rest[..first].matches('?').count() < 2
    {
        match remstr.find("?=") {
            Some(q) => {
                tok_end = first + 2 + q;
                consumed = 2 + tok_end + 2;
            }
            None => {
                tok_end = rest.len();
                consumed = value.len();
            }
        }
    }
    let tok = &rest[..tok_end];
    let pieces: Vec<&str> = tok.split('?').collect();
    if pieces.len() != 3 {
        return Err(EwError::Invalid);
    }
    let charset = pieces[0].split('*').next().unwrap_or("");
    let raw = pieces[2].as_bytes();
    let bytes = match pieces[1].to_ascii_lowercase().as_str() {
        "q" => q_decode(raw),
        "b" => decode_b(raw).0,
        _ => return Err(EwError::Invalid),
    };
    Ok((decode_charset(&bytes, charset, Errors::Escape), consumed))
}

fn starts_rfc2047(tok: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"=\?[^?]*\?[qQbB]\?.*?\?=").unwrap())
        .is_match(tok)
}

/// `str(UnstructuredHeader)`: decode encoded words and keep other whitespace.
pub fn unstructured(value: &str) -> String {
    // (text, is_fws, is_encoded_word)
    let mut toks: Vec<(String, bool, bool)> = Vec::new();
    let mut i = 0;
    while i < value.len() {
        let rest = &value[i..];
        if rest.starts_with(is_wsp) {
            let n = rest.len() - rest.trim_start_matches(is_wsp).len();
            toks.push((rest[..n].to_string(), true, false));
            i += n;
            continue;
        }
        let mut valid_ew = true;
        if rest.starts_with("=?") {
            match encoded_word(rest) {
                Ok((text, used)) => {
                    let n = toks.len();
                    let have_ws = n == 0 || toks[n - 1].1;
                    if have_ws && n > 1 && toks[n - 2].2 {
                        toks[n - 1].0.clear();
                    }
                    toks.push((text, false, true));
                    i += used;
                    continue;
                }
                Err(EwError::Invalid) => valid_ew = false,
                Err(EwError::Parse) => {}
            }
        }
        let mut n = rest.find(is_wsp).unwrap_or(rest.len());
        if valid_ew && starts_rfc2047(&rest[..n]) {
            n = rest.find("=?").unwrap_or(n);
        }
        toks.push((rest[..n].to_string(), false, false));
        i += n;
    }
    toks.into_iter().map(|t| t.0).collect()
}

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

/// Python's `int()` on a short string.
pub fn py_int(s: &str) -> Option<i64> {
    let s = py_strip(s);
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i64 = 0;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        let d = c.to_digit(10)? as i64;
        value = value.checked_mul(10)?.checked_add(d)?;
    }
    Some(if neg { -value } else { value })
}

/// The fields of a datetime parsed from a mail Date header.
#[derive(Clone, Copy, Debug)]
pub struct MailDate {
    pub fields: [i64; 6],
    /// Offset east of UTC in seconds, or `None` for a naive time (`-0000`).
    pub offset: Option<i64>,
}

/// `email._parseaddr._parsedate_tz`.
fn parsedate_tz(data: &str) -> Option<([i64; 6], Option<i64>)> {
    let mut d: Vec<String> = data
        .split(py_isspace)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if d.is_empty() {
        return None;
    }
    if d[0].ends_with(',') || DAYNAMES.contains(&d[0].to_lowercase().as_str()) {
        d.remove(0);
    } else if let Some(i) = d[0].rfind(',') {
        d[0] = d[0][i + 1..].to_string();
    }
    if d.len() == 3 {
        let stuff: Vec<String> = d[0].split('-').map(str::to_string).collect();
        if stuff.len() == 3 {
            d = stuff.into_iter().chain(d[1..].iter().cloned()).collect();
        }
    }
    if d.len() == 4 {
        let s = d[3].clone();
        let i = s.find('+').or_else(|| s.find('-'));
        match i {
            Some(i) if i > 0 => {
                d[3] = s[..i].to_string();
                d.push(s[i..].to_string());
            }
            _ => d.push(String::new()),
        }
    }
    if d.len() < 5 {
        return None;
    }
    let (mut dd, mut mm, mut yy, mut tm, mut tz) = (
        d[0].clone(),
        d[1].clone(),
        d[2].clone(),
        d[3].clone(),
        d[4].clone(),
    );
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    mm = mm.to_lowercase();
    if !MONTHNAMES.contains(&mm.as_str()) {
        (dd, mm) = (mm, dd.to_lowercase());
        if !MONTHNAMES.contains(&mm.as_str()) {
            return None;
        }
    }
    let mut month = MONTHNAMES.iter().position(|m| *m == mm)? as i64 + 1;
    if month > 12 {
        month -= 12;
    }
    if dd.ends_with(',') {
        dd.pop();
    }
    if yy.find(':').is_some_and(|i| i > 0) {
        (yy, tm) = (tm, yy);
    }
    if yy.ends_with(',') {
        yy.pop();
        if yy.is_empty() {
            return None;
        }
    }
    if !yy.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        (yy, tz) = (tz, yy);
    }
    if tm.ends_with(',') {
        tm.pop();
    }
    let parts: Vec<&str> = tm.split(':').collect();
    let (thh, tmm, tss) = match parts.len() {
        2 => (parts[0], parts[1], "0"),
        3 => (parts[0], parts[1], parts[2]),
        1 if tm.contains('.') => {
            let dots: Vec<&str> = tm.split('.').collect();
            match dots.len() {
                2 => (dots[0], dots[1], "0"),
                3 => (dots[0], dots[1], dots[2]),
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut year = py_int(&yy)?;
    let (day, hour, minute, second) = (py_int(&dd)?, py_int(thh)?, py_int(tmm)?, py_int(tss)?);
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let tz = tz.to_uppercase();
    let named = [
        ("UT", 0),
        ("UTC", 0),
        ("GMT", 0),
        ("Z", 0),
        ("AST", -400),
        ("ADT", -300),
        ("EST", -500),
        ("EDT", -400),
        ("CST", -600),
        ("CDT", -500),
        ("MST", -700),
        ("MDT", -600),
        ("PST", -800),
        ("PDT", -700),
    ];
    let mut offset = match named.iter().find(|(n, _)| *n == tz) {
        Some((_, v)) => Some(*v as i64),
        None => {
            let v = py_int(&tz);
            if v == Some(0) && tz.starts_with('-') {
                None
            } else {
                v
            }
        }
    };
    if let Some(v) = offset.filter(|v| *v != 0) {
        let (sign, v) = if v < 0 { (-1, -v) } else { (1, v) };
        offset = Some(sign * ((v / 100) * 3600 + (v % 100) * 60));
    }
    Some(([year, month, day, hour, minute, second], offset))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `email.utils.parsedate_to_datetime`, returning `None` where Python raises.
pub fn parsedate_to_datetime(data: &str) -> Option<MailDate> {
    let (fields, offset) = parsedate_tz(data)?;
    let [y, m, d, hh, mm, ss] = fields;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let valid = (1..=9999).contains(&y)
        && (1..=12).contains(&m)
        && d >= 1
        && d <= dim[(m - 1) as usize]
        && (0..24).contains(&hh)
        && (0..60).contains(&mm)
        && (0..60).contains(&ss)
        && offset.is_none_or(|o| o.abs() < 86400);
    valid.then_some(MailDate { fields, offset })
}

impl MailDate {
    /// Seconds since the epoch for an aware time; naive times need local time.
    pub fn utc_timestamp(&self) -> Option<f64> {
        let [y, m, d, hh, mm, ss] = self.fields;
        let secs = days_from_civil(y, m, d) * 86400 + hh * 3600 + mm * 60 + ss;
        self.offset.map(|o| (secs - o) as f64)
    }

    /// `datetime.timestamp()` for a naive local time (CPython `local_to_seconds`, fold 0).
    #[cfg(unix)]
    pub fn local_timestamp(&self) -> Option<f64> {
        let [y, m, d, hh, mm, ss] = self.fields;
        let t = days_from_civil(y, m, d) * 86400 + hh * 3600 + mm * 60 + ss;
        let local = |u: i64| -> Option<i64> {
            let time = libc::time_t::try_from(u).ok()?;
            // SAFETY: localtime_r only writes to the provided tm struct.
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
                return None;
            }
            let (year, mon) = (tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1);
            Some(
                days_from_civil(year, mon, tm.tm_mday as i64) * 86400
                    + tm.tm_hour as i64 * 3600
                    + tm.tm_min as i64 * 60
                    + tm.tm_sec as i64,
            )
        };
        let a = local(t)? - t;
        let u1 = t - a;
        let t1 = local(u1)?;
        let b = if t1 == t {
            let u2 = u1 - 24 * 3600;
            let b = local(u2)? - u2;
            if a == b {
                return Some(u1 as f64);
            }
            b
        } else {
            t1 - u1
        };
        let u2 = t - b;
        if local(u2)? == t {
            return Some(u2 as f64);
        }
        if t1 == t {
            return Some(u1 as f64);
        }
        Some(u1.max(u2) as f64)
    }

    #[cfg(not(unix))]
    pub fn local_timestamp(&self) -> Option<f64> {
        None
    }

    /// `email.utils.format_datetime`.
    pub fn format(&self) -> String {
        let [y, m, d, hh, mm, ss] = self.fields;
        let weekday = (days_from_civil(y, m, d) + 3).rem_euclid(7) as usize;
        let zone = match self.offset {
            None => "-0000".to_string(),
            Some(o) => {
                let sign = if o < 0 { '-' } else { '+' };
                let o = o.abs();
                format!("{sign}{:02}{:02}", o / 3600, (o % 3600) / 60)
            }
        };
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} {zone}",
            ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][weekday],
            d,
            ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
                [(m - 1) as usize],
            y,
            hh,
            mm,
            ss
        )
    }

    /// The naive local time as `YYYY-MM-DD HH:MM:SS`.
    pub fn local_text(&self) -> String {
        let [y, m, d, hh, mm, ss] = self.fields;
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    }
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
fn mime_params(s: &str) -> Vec<(String, String)> {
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
fn mime_token(s: &str) -> (Option<String>, usize) {
    let i = skip_cfws(s, 0);
    let j = run(s, i, |c| TSPECIALS.contains(c) || is_wsp(c));
    if j == i {
        return (None, i);
    }
    (Some(s[i..j].to_lowercase()), skip_cfws(s, j))
}

fn params_part(s: &str) -> &str {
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
fn message_id(value: &str) -> String {
    match msg_id(value) {
        Some((id, _)) => close_delimiters(id),
        None => unstructured(value),
    }
}

/// `str(ReferencesHeader)`.
fn message_ids(value: &str) -> String {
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

/// One MIME part, with the structure Python's `FeedParser` builds.
pub struct Part {
    headers: Vec<(String, String)>,
    /// `Some` when Python's `is_multipart()` is true.
    pub children: Option<Vec<Part>>,
    payload: Vec<u8>,
    default_type: &'static str,
}

impl Part {
    fn raw(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.replace(['\r', '\n'], ""))
    }

    /// Python treats a message without headers as false (`len(msg) == 0`).
    pub fn has_headers(&self) -> bool {
        !self.headers.is_empty()
    }

    /// `str(msg.get(name, ""))` under `policy.default`.
    pub fn header(&self, name: &str) -> String {
        let Some(value) = self.raw(name) else {
            return String::new();
        };
        match name.to_ascii_lowercase().as_str() {
            "from" | "to" | "cc" | "bcc" | "reply-to" | "sender" | "resent-from" | "resent-to"
            | "resent-cc" | "resent-bcc" | "resent-sender" => address_list(&value),
            "date" | "resent-date" | "orig-date" => {
                if value.is_empty() {
                    return value;
                }
                parsedate_to_datetime(&value).map_or(value, |d| d.format())
            }
            "message-id" => message_id(&value),
            "in-reply-to" | "references" => message_ids(&value),
            _ => unstructured(&value),
        }
    }

    /// `get_content_type()`.
    pub fn content_type(&self) -> String {
        let Some(value) = self.raw("content-type") else {
            return self.default_type.to_string();
        };
        let ctype = value.split(';').next().unwrap_or("");
        let ctype = unstructured(py_strip(ctype)).to_lowercase();
        let ctype = py_strip(&ctype).to_string();
        if ctype.matches('/').count() != 1 {
            return "text/plain".into();
        }
        ctype
    }

    fn maintype(&self) -> String {
        self.content_type()
            .split('/')
            .next()
            .unwrap_or("")
            .to_string()
    }

    /// `get_param(name, header=header)` with the value unquoted once.
    pub fn param(&self, name: &str, header: &str) -> Option<String> {
        let value = self.raw(header)?;
        mime_params(params_part(&value))
            .into_iter()
            .find(|(k, _)| k.to_lowercase() == name.to_lowercase())
            .map(|(_, v)| v)
    }

    /// `get_filename()`.
    pub fn filename(&self) -> Option<String> {
        let name = self
            .param("filename", "content-disposition")
            .or_else(|| self.param("name", "content-type"))?;
        Some(py_strip(&unquote(&name)).to_string())
    }

    /// `get_filename()` treated as Python truthiness: missing or empty is `None`.
    pub fn named(&self) -> Option<String> {
        self.filename().filter(|n| !n.is_empty())
    }

    /// `is_attachment()`.
    pub fn is_attachment(&self) -> bool {
        self.raw("content-disposition")
            .is_some_and(|v| mime_token(&v).0.as_deref() == Some("attachment"))
    }

    fn boundary(&self) -> Option<String> {
        let b = self.param("boundary", "content-type")?;
        Some(unquote(&b).trim_end_matches(py_isspace).to_string())
    }

    fn cte(&self) -> String {
        match self.raw("content-transfer-encoding") {
            None => String::new(),
            Some(v) => mime_token(&v).0.unwrap_or_else(|| "7bit".into()),
        }
    }

    /// `walk()`: this part and all nested parts, depth first.
    pub fn walk(&self) -> Vec<&Part> {
        let mut out = vec![self];
        for child in self.children.iter().flatten() {
            out.extend(child.walk());
        }
        out
    }

    /// `get_payload(decode=True)`: `None` for multipart, plus a Base64 defect flag.
    pub fn decoded(&self) -> Option<(Vec<u8>, bool)> {
        if self.children.is_some() {
            return None;
        }
        Some(match self.cte().as_str() {
            "quoted-printable" => (a2b_qp(&self.payload), false),
            "base64" => {
                let joined: Vec<u8> = self
                    .payload
                    .split(|&c| c == b'\n' || c == b'\r')
                    .flatten()
                    .copied()
                    .collect();
                decode_b(&joined)
            }
            _ => (self.payload.clone(), false),
        })
    }

    /// `get_content()` for a text part, falling back to UTF-8 like `insert()` does.
    pub fn text(&self) -> String {
        let data = self.decoded().map(|d| d.0).unwrap_or_default();
        let charset = self
            .param("charset", "content-type")
            .unwrap_or_else(|| "ASCII".into());
        decode_charset(&data, &charset, Errors::Replace)
    }

    fn find_body<'a>(&'a self, out: &mut Vec<(usize, &'a Part)>) {
        if self.is_attachment() {
            return;
        }
        let ctype = self.content_type();
        let (main, sub) = ctype.split_once('/').unwrap_or(("text", "plain"));
        if main == "text" {
            match sub {
                "plain" => out.push((0, self)),
                "html" => out.push((1, self)),
                _ => {}
            }
            return;
        }
        let Some(children) = self.children.as_ref().filter(|_| main == "multipart") else {
            return;
        };
        if sub != "related" {
            for child in children {
                child.find_body(out);
            }
            return;
        }
        let start = self
            .param("start", "content-type")
            .filter(|s| !s.is_empty());
        let candidate = start
            .and_then(|s| {
                children
                    .iter()
                    .find(|c| c.raw("content-id").is_some() && c.header("content-id") == s)
            })
            .or(children.first());
        if let Some(c) = candidate {
            c.find_body(out);
        }
    }

    /// `get_body(preferencelist=("plain", "html"))`.
    pub fn body(&self) -> Option<&Part> {
        let mut found = Vec::new();
        self.find_body(&mut found);
        let best = found.iter().map(|f| f.0).min()?;
        found.into_iter().find(|f| f.0 == best).map(|f| f.1)
    }
}

enum Eof {
    Boundary(Vec<u8>),
    Blank,
}

fn boundary_match(line: &[u8], sep: &[u8]) -> Option<(bool, bool)> {
    let rest = line.strip_prefix(sep)?;
    let (end, rest) = match rest.strip_prefix(b"--") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let ws = rest
        .iter()
        .take_while(|c| **c == b' ' || **c == b'\t')
        .count();
    let tail = &rest[ws..];
    let linesep = !tail.is_empty();
    matches!(tail, b"" | b"\r\n" | b"\r" | b"\n").then_some((end, linesep))
}

fn starts_newline(line: &[u8]) -> bool {
    matches!(line.first(), Some(b'\r' | b'\n'))
}

fn strip_eol(data: &mut Vec<u8>) {
    if data.ends_with(b"\r\n") {
        data.truncate(data.len() - 2);
    } else if data.ends_with(b"\n") || data.ends_with(b"\r") {
        data.pop();
    }
}

struct Reader<'a> {
    lines: Vec<&'a [u8]>,
    pos: usize,
    back: Vec<&'a [u8]>,
    eof: Vec<Eof>,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut lines = Vec::new();
        let (mut start, mut i) = (0, 0);
        while i < data.len() {
            match data[i] {
                b'\n' => {
                    lines.push(&data[start..=i]);
                    start = i + 1;
                }
                b'\r' => {
                    if data.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    lines.push(&data[start..=i]);
                    start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        if start < data.len() {
            lines.push(&data[start..]);
        }
        Reader {
            lines,
            pos: 0,
            back: Vec::new(),
            eof: Vec::new(),
        }
    }

    fn readline(&mut self) -> Option<&'a [u8]> {
        let line = match self.back.pop() {
            Some(l) => l,
            None => {
                let l = *self.lines.get(self.pos)?;
                self.pos += 1;
                l
            }
        };
        let hit = self.eof.iter().rev().any(|m| match m {
            Eof::Boundary(sep) => boundary_match(line, sep).is_some(),
            Eof::Blank => starts_newline(line),
        });
        if hit {
            self.back.push(line);
            return None;
        }
        Some(line)
    }

    fn rest(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(line) = self.readline() {
            out.extend_from_slice(line);
        }
        out
    }
}

fn header_line(line: &[u8]) -> bool {
    if line.starts_with(b"From ") || matches!(line.first(), Some(b' ' | b'\t')) {
        return true;
    }
    let name = line
        .iter()
        .take_while(|c| matches!(c, 0x21..=0x39 | 0x3b..=0x7e))
        .count();
    line.get(name) == Some(&b':')
}

fn flush_header(part: &mut Part, lines: &mut Vec<&[u8]>) {
    if lines.is_empty() {
        return;
    }
    let first = lines[0];
    let colon = first.iter().position(|&c| c == b':').unwrap_or(first.len());
    let mut value: Vec<u8> = first[(colon + 1).min(first.len())..].to_vec();
    for line in &lines[1..] {
        value.extend_from_slice(line);
    }
    let lead = value
        .iter()
        .take_while(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
        .count();
    value.drain(..lead);
    while matches!(value.last(), Some(b'\r' | b'\n')) {
        value.pop();
    }
    let name = String::from_utf8_lossy(&first[..colon]).into_owned();
    part.headers
        .push((name, String::from_utf8_lossy(&value).into_owned()));
    lines.clear();
}

fn parse_headers<'a>(part: &mut Part, lines: &[&'a [u8]], reader: &mut Reader<'a>) {
    let mut current: Vec<&[u8]> = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        if matches!(line.first(), Some(b' ' | b'\t')) {
            if !current.is_empty() {
                current.push(line);
            }
            continue;
        }
        flush_header(part, &mut current);
        if line.starts_with(b"From ") {
            if n == lines.len() - 1 && n > 0 {
                reader.back.push(line);
                return;
            }
            continue;
        }
        if line.first() == Some(&b':') {
            continue;
        }
        current.push(line);
    }
    flush_header(part, &mut current);
}

fn last_created(part: &mut Part) -> Option<&mut Part> {
    if part.maintype() == "multipart" {
        return None;
    }
    if part.children.is_some() {
        return part
            .children
            .as_mut()
            .and_then(|c| c.last_mut())
            .and_then(last_created);
    }
    Some(part)
}

fn parse_part(reader: &mut Reader, default_type: &'static str) -> Part {
    let mut lines = Vec::new();
    while let Some(line) = reader.readline() {
        if !header_line(line) {
            if !starts_newline(line) {
                reader.back.push(line);
            }
            break;
        }
        lines.push(line);
    }
    let mut part = Part {
        headers: Vec::new(),
        children: None,
        payload: Vec::new(),
        default_type,
    };
    parse_headers(&mut part, &lines, reader);
    let ctype = part.content_type();
    if ctype == "message/delivery-status" {
        let mut children = Vec::new();
        loop {
            reader.eof.push(Eof::Blank);
            children.push(parse_part(reader, "text/plain"));
            reader.eof.pop();
            let _ = reader.readline();
            match reader.readline() {
                None => break,
                Some(line) => reader.back.push(line),
            }
        }
        part.children = Some(children);
        return part;
    }
    let main = part.maintype();
    if main == "message" {
        part.children = Some(vec![parse_part(reader, "text/plain")]);
        return part;
    }
    if main != "multipart" {
        part.payload = reader.rest();
        return part;
    }
    let Some(boundary) = part.boundary() else {
        part.payload = reader.rest();
        return part;
    };
    let child_type = if ctype == "multipart/digest" {
        "message/rfc822"
    } else {
        "text/plain"
    };
    let sep = [b"--".as_slice(), boundary.as_bytes()].concat();
    let mut preamble = Vec::new();
    let mut capturing = true;
    let mut closed = false;
    let mut children = Vec::new();
    while let Some(line) = reader.readline() {
        let Some((end, _)) = boundary_match(line, &sep) else {
            preamble.extend_from_slice(line);
            continue;
        };
        if end {
            closed = true;
            break;
        }
        if capturing {
            capturing = false;
            reader.back.push(line);
            continue;
        }
        loop {
            match reader.readline() {
                Some(l) if boundary_match(l, &sep).is_some() => continue,
                Some(l) => {
                    reader.back.push(l);
                    break;
                }
                None => break,
            }
        }
        reader.eof.push(Eof::Boundary(sep.clone()));
        let mut child = parse_part(reader, child_type);
        reader.eof.pop();
        // Python strips the line break before the boundary from the most recently
        // created part, which for message/* is the innermost last message.
        if let Some(last) = last_created(&mut child) {
            strip_eol(&mut last.payload);
        }
        children.push(child);
    }
    if capturing {
        part.payload = preamble;
        return part;
    }
    part.children = Some(children);
    if closed {
        let _ = reader.rest();
    }
    part
}

/// `mail.parse_message`: drop escaped envelope lines among the headers (in place),
/// then parse the message.
pub fn parse_message(data: &mut Vec<u8>) -> Part {
    static FROM: OnceLock<BytesRegex> = OnceLock::new();
    static GAP: OnceLock<BytesRegex> = OnceLock::new();
    let probe = &data[..data.len().min(4096)];
    if probe.windows(6).any(|w| w == b">From ") {
        let gap = GAP.get_or_init(|| BytesRegex::new(r"\r?\n\r?\n").unwrap());
        if let Some(m) = gap.find(data) {
            let end = m.start();
            let from = FROM.get_or_init(|| BytesRegex::new(r"(?m-u)^>+From [^\n]*\n").unwrap());
            let head = from.replace_all(&data[..end], &b""[..]).into_owned();
            data.splice(..end, head);
        }
    }
    let mut reader = Reader::new(data);
    parse_part(&mut reader, "text/plain")
}

/// `html.unescape`.
pub fn html_unescape(s: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if !s.contains('&') {
        return s.to_string();
    }
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"&(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\x0c <&#;]{1,32};?)").unwrap()
    });
    re.replace_all(s, |caps: &regex::Captures| {
        let body = &caps[1];
        if let Some(num) = body.strip_prefix('#') {
            let (digits, radix) = match num.strip_prefix(['x', 'X']) {
                Some(h) => (h, 16),
                None => (num, 10),
            };
            let digits = digits.trim_end_matches(';');
            let n = u64::from_str_radix(digits, radix).unwrap_or(u64::MAX);
            return numeric_charref(n);
        }
        let lookup = |name: &str| {
            htmlize::ENTITIES
                .get(format!("&{name}").as_bytes())
                .map(|v| String::from_utf8_lossy(v).into_owned())
        };
        if let Some(v) = lookup(body) {
            return v;
        }
        let chars: Vec<(usize, char)> = body.char_indices().collect();
        for x in (2..chars.len()).rev() {
            let cut = chars[x].0;
            if let Some(v) = lookup(&body[..cut]) {
                return v + &body[cut..];
            }
        }
        format!("&{body}")
    })
    .into_owned()
}

fn numeric_charref(n: u64) -> String {
    const CP1252: [u32; 32] = [
        0x20ac, 0x81, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160,
        0x2039, 0x0152, 0x8d, 0x017d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013,
        0x2014, 0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0x9d, 0x017e, 0x0178,
    ];
    match n {
        0 => return "\u{fffd}".into(),
        0x0d => return "\r".into(),
        0x80..=0x9f => {
            return char::from_u32(CP1252[(n - 0x80) as usize])
                .unwrap_or('\u{fffd}')
                .to_string()
        }
        0xd800..=0xdfff => return "\u{fffd}".into(),
        _ if n > 0x10ffff => return "\u{fffd}".into(),
        _ => {}
    }
    let invalid = matches!(n, 0x1..=0x8 | 0xe..=0x1f | 0x7f..=0x9f | 0xfdd0..=0xfdef | 0xb)
        || (n & 0xfffe) == 0xfffe;
    if invalid {
        return String::new();
    }
    char::from_u32(n as u32)
        .map(String::from)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_headers_like_python() {
        assert_eq!(
            unstructured("=?utf-8?q?hello_world?= =?utf-8?q?_again?=  tail  x"),
            "hello world again  tail  x"
        );
        assert_eq!(unstructured("abc=?utf-8?q?x?="), "abcx");
        assert_eq!(unstructured("=?gb2312?b?1cXI/Q==?="), "张三");
        assert_eq!(
            address_list("\"Smith, John\" <j@x>, b@y (Bob), \"A\\\"q\" <q@x>"),
            "\"Smith, John\" <j@x>, b@y, \"A\\\"q\" <q@x>"
        );
        assert_eq!(
            address_list("=?utf-8?b?5byg?= =?utf-8?b?5LiJ?= <z@x.cn>"),
            "张三 <z@x.cn>"
        );
        assert_eq!(address_list("just text"), "\"just text\"");
        assert_eq!(address_list("Team: a@b, C <c@d>;"), "Team: a@b, C <c@d>;");
        let date = parsedate_to_datetime("1 Jan 2026 12:00 +0800").unwrap();
        assert_eq!(date.format(), "Thu, 01 Jan 2026 12:00:00 +0800");
        assert_eq!(date.utc_timestamp(), Some(1767240000.0));
        assert!(parsedate_to_datetime("Thu, 32 Jan 2026 12:00:00 +0000").is_none());
    }

    #[test]
    fn decodes_parameters_like_python() {
        let params = |s: &str| mime_params(params_part(s));
        assert_eq!(
            params("attachment; filename=\"=?utf-8?b?5rWL6K+V?=.pdf\"")[0].1,
            "测试.pdf"
        );
        assert_eq!(
            params("attachment; filename*0*=utf-8''%E6%B5%8B; filename*1*=%E8%AF%95.pdf")[0].1,
            "测试.pdf"
        );
        assert_eq!(params("attachment; filename=report(1).pdf")[0].1, "report");
        assert!(params("attachment; filename==?utf-8?b?5rWL6K+V?=.pdf").is_empty());
        assert_eq!(
            params("multipart/mixed; boundary=----=_Part_0_1.2")[0].1,
            "----"
        );
        assert_eq!(
            html_unescape("a &amp; b &lt &#128; &notit; &#1;"),
            "a & b < € ¬it; "
        );
    }
}
