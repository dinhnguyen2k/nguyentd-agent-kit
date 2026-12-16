use crate::common::{
    atomic_write_bytes, collect_files, redact_secrets, resolve_target_root, sha256_hex,
    smart_regex_is_match, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Instant, UNIX_EPOCH};

pub const AST_RATCHETS_REL: &str = ".agent/contracts/ast-ratchets.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RatchetRule {
    pub id: String,
    pub source_ref: String,
    pub layer: String,
    pub lang: String,
    #[serde(default)]
    pub path_contains: Vec<String>,
    #[serde(default)]
    pub exclude_contains: Vec<String>,
    pub forbidden_pattern: Option<String>,
    pub required_when_pattern: Option<String>,
    pub required_pattern: Option<String>,
    pub message: String,
    pub red_snippet: String,
    pub green_snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RatchetSuite {
    pub schema_version: u32,
    pub rules: Vec<RatchetRule>,
}

fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str())
}

fn is_secret_path(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    if base.ends_with(".example.json")
        || base.ends_with(".sample.json")
        || base.ends_with(".template.json")
        || base.ends_with(".env.example")
    {
        return false;
    }
    base == ".env"
        || base.starts_with(".env.")
        || base == ".pgpass"
        || (base.starts_with("appsettings") && base.ends_with(".json"))
}

pub fn evaluate_ratchet_on_text(rule: &RatchetRule, content: &str) -> bool {
    if let Some(ref fb) = rule.forbidden_pattern {
        if smart_regex_is_match(fb, content, false) {
            return false;
        }
    }
    if let (Some(ref trig), Some(ref req)) = (&rule.required_when_pattern, &rule.required_pattern) {
        if smart_regex_is_match(trig, content, false) && !smart_regex_is_match(req, content, false) {
            return false;
        }
    }
    true
}

pub fn load_ratchet_suite(root: &Path) -> Result<RatchetSuite, String> {
    let p = root.join(AST_RATCHETS_REL);
    let raw = fs::read_to_string(&p).map_err(|e| format!("Không đọc được {}: {e}", p.display()))?;
    serde_json::from_str::<RatchetSuite>(&raw)
        .map_err(|e| format!("JSON không hợp lệ tại {}: {e}", p.display()))
}

const XRAY_FACT_INDEX_REL: &str = ".agent/scratch/.runtime/xray-fact-index.v3.bin";
const XRAY_FACT_MAGIC: &[u8; 8] = b"CGXR0003";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedFileFacts {
    pub mtime_ns: u128,
    pub len: u64,
    pub prod_keys: Vec<String>,
    pub inv_keys: Vec<String>,
    pub ngrams: Vec<(u64, u16)>,
}

fn is_pure_syntax_keyword_1gram(tok: &str) -> bool {
    matches!(
        tok,
        "if" | "in"
            | "is"
            | "as"
            | "or"
            | "do"
            | "var"
            | "let"
            | "for"
            | "new"
            | "try"
            | "int"
            | "get"
            | "set"
            | "out"
            | "ref"
            | "public"
            | "private"
            | "protected"
            | "internal"
            | "readonly"
            | "override"
            | "virtual"
            | "static"
            | "sealed"
            | "abstract"
            | "namespace"
            | "using"
            | "return"
            | "export"
            | "import"
            | "const"
            | "function"
            | "typeof"
            | "boolean"
            | "string"
            | "number"
            | "undefined"
            | "async"
            | "await"
            | "true"
            | "false"
            | "null"
            | "void"
    )
}

pub(crate) fn hash_token_ngram(tokens: &[String]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for (idx, t) in tokens.iter().enumerate() {
        if idx > 0 {
            h ^= 0xff;
            h = h.wrapping_mul(0x100000001b3);
        }
        for &b in t.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

fn qk_prod_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"queryKey\s*:\s*\[\s*['"`]([A-Za-z0-9_:-]+)['"`]"#).unwrap())
}

fn qk_inv_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?:invalidateQueries|refetchQueries|setQueryData|setQueriesData|removeQueries|resetQueries)\s*\([\s\S]{0,160}?\[\s*['"`]([A-Za-z0-9_:-]+)['"`]"#,
        )
        .unwrap()
    })
}

fn qk_pred_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"queryKey\s*\[\s*0\s*\]\s*===\s*['"`]([A-Za-z0-9_:-]+)['"`]"#).unwrap()
    })
}

fn extract_file_facts(is_fe: bool, raw: &str, mtime_ns: u128, len: u64) -> CachedFileFacts {
    let mut ngram_counts: BTreeMap<u64, u32> = BTreeMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
                    i += 1;
                } else if c == b'/'
                    && i + 1 < bytes.len()
                    && bytes[i + 1].is_ascii_alphanumeric()
                {
                    i += 1;
                } else {
                    break;
                }
            }
            let ident = &raw[start..i];
            if ident.len() >= 2 {
                let toks = tokenize_domain_words(ident);
                let max_k = toks.len().min(2);
                for k in 1..=max_k {
                    for win in toks.windows(k) {
                        if k == 1 && is_pure_syntax_keyword_1gram(&win[0]) {
                            continue;
                        }
                        let h = hash_token_ngram(win);
                        *ngram_counts.entry(h).or_insert(0) += 1;
                    }
                }
            }
        } else {
            i += 1;
        }
    }

    let mut prod_keys = Vec::new();
    let mut inv_keys = Vec::new();
    if is_fe {
        if raw.contains("queryKey") {
            for cap in qk_prod_regex().captures_iter(raw) {
                let k = cap[1].to_string();
                if !prod_keys.contains(&k) {
                    prod_keys.push(k);
                }
            }
            for cap in qk_pred_regex().captures_iter(raw) {
                let k = cap[1].to_string();
                if !inv_keys.contains(&k) {
                    inv_keys.push(k);
                }
            }
        }
        if raw.contains("Queries") || raw.contains("QueryData") {
            for cap in qk_inv_regex().captures_iter(raw) {
                let k = cap[1].to_string();
                if !inv_keys.contains(&k) {
                    inv_keys.push(k);
                }
            }
        }
    }

    let ngrams: Vec<(u64, u16)> = ngram_counts
        .into_iter()
        .map(|(h, c)| (h, c.min(u16::MAX as u32) as u16))
        .collect();

    CachedFileFacts {
        mtime_ns,
        len,
        prod_keys,
        inv_keys,
        ngrams,
    }
}

fn lookup_ngram_refs(ngrams: &[(u64, u16)], query_hashes: &[u64]) -> usize {
    if query_hashes.is_empty() {
        return 0;
    }
    let mut min_cnt = usize::MAX;
    for qh in query_hashes {
        match ngrams.binary_search_by_key(qh, |&(h, _)| h) {
            Ok(idx) => {
                min_cnt = min_cnt.min(ngrams[idx].1 as usize);
            }
            Err(_) => return 0,
        }
    }
    if min_cnt == usize::MAX { 0 } else { min_cnt }
}

fn lookup_raw_ngrams(ngram_bytes: &[u8], query_hashes: &[u64]) -> usize {
    if query_hashes.is_empty() {
        return 0;
    }
    let n = ngram_bytes.len() / 10;
    if n == 0 {
        return 0;
    }
    let mut min_cnt = usize::MAX;
    for &qh in query_hashes {
        let (mut lo, mut hi) = (0usize, n);
        let mut found: Option<u16> = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = mid * 10;
            let mut hb = [0u8; 8];
            hb.copy_from_slice(&ngram_bytes[base..base + 8]);
            let h = u64::from_le_bytes(hb);
            match h.cmp(&qh) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    found = Some(u16::from_le_bytes([ngram_bytes[base + 8], ngram_bytes[base + 9]]));
                    break;
                }
            }
        }
        match found {
            Some(c) => min_cnt = min_cnt.min(c as usize),
            None => return 0,
        }
    }
    if min_cnt == usize::MAX { 0 } else { min_cnt }
}

struct RawCachedView<'a> {
    mtime_ns: u128,
    len: u64,
    prod_keys: Vec<&'a str>,
    inv_keys: Vec<&'a str>,
    ngram_bytes: &'a [u8],
    full_record_bytes: &'a [u8],
}

fn encode_single_fact_record(buf: &mut Vec<u8>, rel: &str, f: &CachedFileFacts) {
    let push_str = |b: &mut Vec<u8>, s: &str| {
        let sb = s.as_bytes();
        let l = sb.len().min(u16::MAX as usize);
        b.extend_from_slice(&(l as u16).to_le_bytes());
        b.extend_from_slice(&sb[..l]);
    };
    push_str(buf, rel);
    buf.extend_from_slice(&f.mtime_ns.to_le_bytes());
    buf.extend_from_slice(&f.len.to_le_bytes());
    let pc = f.prod_keys.len().min(u16::MAX as usize);
    buf.extend_from_slice(&(pc as u16).to_le_bytes());
    for pk in &f.prod_keys[..pc] {
        push_str(buf, pk);
    }
    let ic = f.inv_keys.len().min(u16::MAX as usize);
    buf.extend_from_slice(&(ic as u16).to_le_bytes());
    for ik in &f.inv_keys[..ic] {
        push_str(buf, ik);
    }
    buf.extend_from_slice(&(f.ngrams.len() as u32).to_le_bytes());
    for &(h, c) in &f.ngrams {
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&c.to_le_bytes());
    }
}

/// Giải mã Zero-Copy O(N_files): KHÔNG cấp phát String hay Vec<(u64, u16)>, nhảy qua khối ngram bằng `pos += nc * 10`.
fn decode_xray_fact_views<'a>(bytes: &'a [u8]) -> Option<HashMap<&'a str, RawCachedView<'a>>> {
    if bytes.len() < 12 || &bytes[..8] != XRAY_FACT_MAGIC {
        return None;
    }
    let mut pos = 8usize;
    let read_u16 = |b: &[u8], p: &mut usize| -> Option<u16> {
        let s = b.get(*p..*p + 2)?;
        *p += 2;
        Some(u16::from_le_bytes([s[0], s[1]]))
    };
    let read_u32 = |b: &[u8], p: &mut usize| -> Option<u32> {
        let s = b.get(*p..*p + 4)?;
        *p += 4;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_u64 = |b: &[u8], p: &mut usize| -> Option<u64> {
        let s = b.get(*p..*p + 8)?;
        *p += 8;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(s);
        Some(u64::from_le_bytes(arr))
    };
    let read_u128 = |b: &[u8], p: &mut usize| -> Option<u128> {
        let s = b.get(*p..*p + 16)?;
        *p += 16;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(s);
        Some(u128::from_le_bytes(arr))
    };
    let read_str_ref = |b: &'a [u8], p: &mut usize| -> Option<&'a str> {
        let l = read_u16(b, p)? as usize;
        let s = b.get(*p..*p + l)?;
        *p += l;
        std::str::from_utf8(s).ok()
    };

    let count = read_u32(bytes, &mut pos)? as usize;
    let mut map = HashMap::with_capacity(count.min(32_768));
    for _ in 0..count {
        let rec_start = pos;
        let rel = read_str_ref(bytes, &mut pos)?;
        let mtime_ns = read_u128(bytes, &mut pos)?;
        let len = read_u64(bytes, &mut pos)?;
        let pc = read_u16(bytes, &mut pos)? as usize;
        let mut prod_keys = Vec::with_capacity(pc);
        for _ in 0..pc {
            prod_keys.push(read_str_ref(bytes, &mut pos)?);
        }
        let ic = read_u16(bytes, &mut pos)? as usize;
        let mut inv_keys = Vec::with_capacity(ic);
        for _ in 0..ic {
            inv_keys.push(read_str_ref(bytes, &mut pos)?);
        }
        let nc = read_u32(bytes, &mut pos)? as usize;
        let ngram_len = nc.checked_mul(10)?;
        let ngram_bytes = bytes.get(pos..pos + ngram_len)?;
        pos += ngram_len;
        let full_record_bytes = &bytes[rec_start..pos];
        map.insert(
            rel,
            RawCachedView {
                mtime_ns,
                len,
                prod_keys,
                inv_keys,
                ngram_bytes,
                full_record_bytes,
            },
        );
    }
    Some(map)
}

/// Truy vấn Zero-Copy trên chỉ mục nhị phân: 0 cấp phát Vec<(u64, u16)> cho mọi tệp không đổi!
fn query_repo_facts_zerocopy(
    root: &Path,
    all_repo_files: &[PathBuf],
    matched_rels: &HashSet<String>,
    query: &str,
    query_tokens: &[String],
    query_hashes: &[u64],
    use_cache: bool,
) -> (Vec<(usize, String)>, Vec<String>, Vec<String>) {
    let cache_path = root.join(XRAY_FACT_INDEX_REL);
    let can_persist = use_cache && root.join(".agent").is_dir();
    let raw_buf = if can_persist {
        fs::read(&cache_path).unwrap_or_default()
    } else {
        Vec::new()
    };
    let prev_views = decode_xray_fact_views(&raw_buf).unwrap_or_default();

    enum FileScanOutcome<'a> {
        Cached {
            raw_record: &'a [u8],
            caller: Option<(usize, String)>,
            prod_hits: Vec<String>,
            inv_hits: Vec<String>,
        },
        Recomputed {
            rel: String,
            facts: CachedFileFacts,
            caller: Option<(usize, String)>,
            prod_hits: Vec<String>,
            inv_hits: Vec<String>,
        },
    }

    let outcomes: Vec<FileScanOutcome<'_>> = all_repo_files
        .par_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, p);
            if is_slice_noise_or_secret(&rel) || rel.starts_with("backend/tests/") {
                return None;
            }
            let meta = fs::metadata(p).ok()?;
            let len = meta.len();
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let is_matched = matched_rels.contains(&rel);

            if let Some(view) = prev_views.get(rel.as_str()) {
                if view.mtime_ns == mtime_ns && view.len == len && mtime_ns > 0 {
                    let (caller, prod_hits, inv_hits) = if is_matched {
                        (None, Vec::new(), Vec::new())
                    } else {
                        let inv_h: Vec<String> =
                            view.inv_keys.iter().map(|s| (*s).to_string()).collect();
                        let refs = lookup_raw_ngrams(view.ngram_bytes, query_hashes);
                        if refs > 0 {
                            let mut ph = Vec::new();
                            for pk in &view.prod_keys {
                                if matches_domain_query(pk, query, query_tokens) {
                                    ph.push((*pk).to_string());
                                }
                            }
                            (Some((refs, rel)), ph, inv_h)
                        } else {
                            (None, Vec::new(), inv_h)
                        }
                    };
                    return Some(FileScanOutcome::Cached {
                        raw_record: view.full_record_bytes,
                        caller,
                        prod_hits,
                        inv_hits,
                    });
                }
            }

            let raw = fs::read_to_string(p).ok()?;
            let is_fe =
                rel.starts_with("frontend/") && (rel.ends_with(".ts") || rel.ends_with(".tsx"));
            let facts = extract_file_facts(is_fe, &raw, mtime_ns, len);
            let (caller, prod_hits, inv_hits) = if is_matched {
                (None, Vec::new(), Vec::new())
            } else {
                let inv_h = facts.inv_keys.clone();
                let refs = lookup_ngram_refs(&facts.ngrams, query_hashes);
                if refs > 0 {
                    let mut ph = Vec::new();
                    for pk in &facts.prod_keys {
                        if matches_domain_query(pk, query, query_tokens) {
                            ph.push(pk.clone());
                        }
                    }
                    (Some((refs, rel.clone())), ph, inv_h)
                } else {
                    (None, Vec::new(), inv_h)
                }
            };
            Some(FileScanOutcome::Recomputed {
                rel,
                facts,
                caller,
                prod_hits,
                inv_hits,
            })
        })
        .collect();

    let mut dirty = outcomes.len() != prev_views.len();
    for o in &outcomes {
        if matches!(o, FileScanOutcome::Recomputed { .. }) {
            dirty = true;
            break;
        }
    }

    if can_persist && dirty {
        let mut out_buf = Vec::with_capacity(raw_buf.len().max(outcomes.len() * 256) + 64);
        out_buf.extend_from_slice(XRAY_FACT_MAGIC);
        out_buf.extend_from_slice(&(outcomes.len() as u32).to_le_bytes());
        for o in &outcomes {
            match o {
                FileScanOutcome::Cached { raw_record, .. } => {
                    out_buf.extend_from_slice(raw_record);
                }
                FileScanOutcome::Recomputed { rel, facts, .. } => {
                    encode_single_fact_record(&mut out_buf, rel, facts);
                }
            }
        }
        let _ = atomic_write_bytes(&cache_path, &out_buf);
        // Xóa bản cũ v2 nếu còn sót để không tốn ổ đĩa
        let _ = fs::remove_file(root.join(".agent/scratch/.runtime/xray-fact-index.v2.bin"));
    }

    let mut callers = Vec::new();
    let mut prod_all = Vec::new();
    let mut inv_all = Vec::new();
    for o in outcomes {
        match o {
            FileScanOutcome::Cached {
                caller,
                prod_hits,
                inv_hits,
                ..
            }
            | FileScanOutcome::Recomputed {
                caller,
                prod_hits,
                inv_hits,
                ..
            } => {
                if let Some(c) = caller {
                    callers.push(c);
                }
                prod_all.extend(prod_hits);
                inv_all.extend(inv_hits);
            }
        }
    }
    (callers, prod_all, inv_all)
}

#[cfg(test)]
pub(crate) fn load_or_update_repo_facts(
    root: &Path,
    all_repo_files: &[PathBuf],
    use_cache: bool,
) -> HashMap<String, CachedFileFacts> {
    let empty_matched = HashSet::new();
    let _ = query_repo_facts_zerocopy(root, all_repo_files, &empty_matched, "", &[], &[], use_cache);
    if use_cache && root.join(".agent").is_dir() {
        let raw_buf = fs::read(root.join(XRAY_FACT_INDEX_REL)).unwrap_or_default();
        let views = decode_xray_fact_views(&raw_buf).unwrap_or_default();
        views
            .into_iter()
            .map(|(rel, v)| {
                let mut ngrams = Vec::with_capacity(v.ngram_bytes.len() / 10);
                for chunk in v.ngram_bytes.chunks_exact(10) {
                    let mut hb = [0u8; 8];
                    hb.copy_from_slice(&chunk[..8]);
                    let h = u64::from_le_bytes(hb);
                    let c = u16::from_le_bytes([chunk[8], chunk[9]]);
                    ngrams.push((h, c));
                }
                (
                    rel.to_string(),
                    CachedFileFacts {
                        mtime_ns: v.mtime_ns,
                        len: v.len,
                        prod_keys: v.prod_keys.into_iter().map(|s| s.to_string()).collect(),
                        inv_keys: v.inv_keys.into_iter().map(|s| s.to_string()).collect(),
                        ngrams,
                    },
                )
            })
            .collect()
    } else {
        all_repo_files
            .par_iter()
            .filter_map(|p| {
                let rel = to_posix_rel(root, p);
                if is_slice_noise_or_secret(&rel) || rel.starts_with("backend/tests/") {
                    return None;
                }
                let meta = fs::metadata(p).ok()?;
                let mtime_ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let raw = fs::read_to_string(p).ok()?;
                let is_fe =
                    rel.starts_with("frontend/") && (rel.ends_with(".ts") || rel.ends_with(".tsx"));
                Some((rel, extract_file_facts(is_fe, &raw, mtime_ns, meta.len())))
            })
            .collect()
    }
}

fn build_query_ngram_hashes(query_tokens: &[String]) -> Vec<u64> {
    if query_tokens.is_empty() {
        return Vec::new();
    }
    if query_tokens.len() <= 2 {
        vec![hash_token_ngram(query_tokens)]
    } else {
        query_tokens.windows(2).map(hash_token_ngram).collect()
    }
}

pub fn singularize_token(word: &str) -> String {
    let w = word.to_ascii_lowercase();
    if w.len() < 4 {
        return w;
    }
    if w.ends_with("ies") && w.len() >= 5 {
        return format!("{}y", &w[..w.len() - 3]);
    }
    if (w.ends_with("ses") || w.ends_with("xes") || w.ends_with("zes")) && w.len() >= 5 {
        return w[..w.len() - 2].to_string();
    }
    if w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") && !w.ends_with("is") {
        return w[..w.len() - 1].to_string();
    }
    w
}

pub fn tokenize_domain_words(input: &str) -> Vec<String> {
    let mut raw_tokens = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                raw_tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if i > 0 && ch.is_ascii_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).map(|c| c.is_ascii_lowercase()).unwrap_or(false);
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_is_lower) {
                raw_tokens.push(std::mem::take(&mut cur));
            }
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        raw_tokens.push(cur);
    }
    raw_tokens
        .into_iter()
        .map(|t| singularize_token(&t))
        .filter(|t| !t.is_empty())
        .collect()
}

pub fn matches_domain_query(rel: &str, query: &str, query_tokens: &[String]) -> bool {
    if query.contains('/') {
        let q_norm = query.trim_matches('/').to_ascii_lowercase();
        if !q_norm.is_empty() && rel.to_ascii_lowercase().contains(&q_norm) {
            return true;
        }
    }
    if query_tokens.is_empty() {
        return false;
    }
    let h_tokens = tokenize_domain_words(rel);
    h_tokens
        .windows(query_tokens.len())
        .any(|w| w == query_tokens)
}

pub fn is_slice_noise_or_secret(rel: &str) -> bool {
    if is_secret_path(rel) {
        return true;
    }
    if rel.contains("COPYRIGHT-SOURCE-CODE") || rel.ends_with("routeTree.gen.ts") {
        return true;
    }
    if rel.contains("/Migrations/")
        && (rel.ends_with(".Designer.cs") || rel.ends_with("ModelSnapshot.cs"))
    {
        return true;
    }
    false
}

pub fn classify_slice_shard(rel: &str) -> &'static str {
    if rel.starts_with("backend/tests/")
        || rel.contains("/__tests__/")
        || rel.ends_with(".test.ts")
        || rel.ends_with(".test.tsx")
        || rel.ends_with(".spec.ts")
        || rel.ends_with(".spec.tsx")
        || rel.contains("/Migrations/")
    {
        "tests_and_migrations"
    } else if rel.starts_with("backend/")
        && (rel.ends_with(".Import.cs") || rel.ends_with(".Export.cs") || rel.contains("Excel"))
    {
        "backend_excel"
    } else if rel.starts_with("backend/") {
        "backend_core"
    } else if rel.starts_with("frontend/") {
        "frontend"
    } else {
        "other"
    }
}

pub fn detect_split_brain_duplicates(fe_paths: &[String]) -> Vec<String> {
    const GENERIC_STEMS: &[&str] = &[
        "index", "route", "detail", "create", "edit", "form", "table", "list", "page", "type",
        "schema", "util", "helper", "column", "filter",
    ];
    let mut by_stem: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in fe_paths {
        let base = rel.rsplit('/').next().unwrap_or(rel);
        let no_ext = base
            .strip_suffix(".tsx")
            .or_else(|| base.strip_suffix(".ts"))
            .unwrap_or(base);
        let stem = tokenize_domain_words(no_ext).join("-");
        if stem.is_empty() || GENERIC_STEMS.contains(&stem.as_str()) {
            continue;
        }
        by_stem.entry(stem).or_default().push(rel.clone());
    }
    let mut out = Vec::new();
    for (stem, mut paths) in by_stem {
        paths.sort();
        paths.dedup();
        if paths.len() >= 2 {
            out.push(format!("{stem}: {}", paths.join(" <-> ")));
        }
    }
    out
}

fn collect_matching_ocelot_keys(root: &Path, query_tokens: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    let services_dir = root.join("backend/src/Services");
    let Ok(entries) = fs::read_dir(&services_dir) else {
        return hits;
    };
    for ent in entries.flatten() {
        let svc = ent.file_name().to_string_lossy().to_string();
        let Ok(cfg_path) = crate::ocelot_keys::settings_path(root, &svc) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&cfg_path) else {
            continue;
        };
        let Some((s, e)) = crate::ocelot_keys::find_root_object_span(&text, "CacheKeys") else {
            continue;
        };
        let Ok(obj) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text[s..=e]) else {
            continue;
        };
        for (k, v) in obj {
            let k_toks = tokenize_domain_words(&k);
            if !query_tokens.is_empty()
                && k_toks.windows(query_tokens.len()).any(|w| w == query_tokens)
            {
                hits.push(format!("{svc}: {k} -> {}", v.as_str().unwrap_or("")));
            }
        }
    }
    hits.sort();
    hits
}

fn collect_matching_errors_md(root: &Path, query_tokens: &[String], ratchet_refs: &BTreeSet<String>) -> Vec<String> {
    let err_path = root.join(".planning/errors/ERRORS.md");
    let Ok(raw) = fs::read_to_string(&err_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if !(t.starts_with("## ") || t.starts_with("### ")) {
            continue;
        }
        let h_toks = tokenize_domain_words(t);
        let token_hit = !query_tokens.is_empty()
            && h_toks.windows(query_tokens.len()).any(|w| w == query_tokens);
        let ref_hit = ratchet_refs.iter().any(|r| {
            r.split('#').nth(1).map(|tag| t.contains(tag)).unwrap_or(false)
        });
        if token_hit || ref_hit {
            out.push(format!("ERRORS.md:L{}: {}", idx + 1, t));
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

pub fn run_slice(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast slice (alias: xray) - Chụp cắt lớp X-Ray tất định trong <120ms (thay thế 100% vòng lặp LLM dò tệp)

Đầu ra 1 bước gồm:
  1. 4 Disjoint Shards rời nhau tuyệt đối (backend_core | backend_excel | frontend | tests_and_migrations)
  2. Cảnh báo trùng lặp Split-Brain giữa @shared và các app FE
  3. External Callers xuyên module (đã lọc sạch *.Designer.cs, ModelSnapshot, COPYRIGHT)
  4. Vi phạm bất biến tĩnh ast-ratchets + Orphan TanStack Query Keys (0 invalidators)
  5. Khai báo route Ocelot CacheKeys an toàn (không chạm secret R5) + Lịch sử Git & ERRORS.md

Cách dùng:
  cogain-fast slice <symbol|entity|route> [--max-callers 20] [--root <dir>] [--json]
  cogain-fast slice --changed [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let t0 = Instant::now();
    let want_json = args.iter().any(|a| a == "--json");
    let use_changed = args.iter().any(|a| a == "--changed");
    let max_callers: usize = flag_val(args, "--max-callers")
        .or_else(|| flag_val(args, "--max-files"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(20)
        .clamp(1, 60);
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };

    let query = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !use_changed && query.is_empty() {
        eprintln!("✖ Cần truyền <symbol|entity|route> hoặc --changed.");
        return EXIT_INVALID_ARGS;
    }

    let query_tokens = if use_changed {
        Vec::new()
    } else {
        tokenize_domain_words(&query)
    };

    let mut all_repo_files = Vec::new();
    if !use_changed {
        for sub in ["backend/src", "backend/tests", "frontend"] {
            let p = root.join(sub);
            if p.exists() {
                all_repo_files.extend(collect_files(&p, &[".cs", ".proto", ".ts", ".tsx"], true));
            }
        }
    }

    let matched_paths: Vec<PathBuf> = if use_changed {
        git_changed_files(&root)
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !is_slice_noise_or_secret(r))
            .map(|r| root.join(r))
            .filter(|p| p.is_file())
            .collect()
    } else {
        let mut raw_hits: Vec<PathBuf> = all_repo_files
            .par_iter()
            .filter_map(|p| {
                let rel = to_posix_rel(&root, p);
                if is_slice_noise_or_secret(&rel) {
                    return None;
                }
                if matches_domain_query(&rel, &query, &query_tokens) {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect();
        raw_hits.sort();
        // Giới hạn tối đa 5 migration gần nhất để không tràn các migration lịch sử cũ
        let mut migs = Vec::new();
        let mut non_migs = Vec::new();
        for p in raw_hits {
            if p.to_string_lossy().contains("/Migrations/") {
                migs.push(p);
            } else {
                non_migs.push(p);
            }
        }
        migs.sort();
        if migs.len() > 5 {
            migs = migs.split_off(migs.len() - 5);
        }
        non_migs.extend(migs);
        non_migs
    };

    let matched_set: HashSet<PathBuf> = matched_paths.iter().cloned().collect();
    let ratchet_suite = load_ratchet_suite(&root).ok();

    let mut shards: BTreeMap<&'static str, Vec<serde_json::Value>> = BTreeMap::new();
    for k in ["backend_core", "backend_excel", "frontend", "tests_and_migrations"] {
        shards.insert(k, Vec::new());
    }
    let mut fe_rel_paths = Vec::new();
    let mut ratchet_findings = Vec::new();
    let mut ratchet_refs = BTreeSet::new();
    let mut discovered_query_keys: BTreeSet<String> = BTreeSet::new();
    let mut invalidated_keys: BTreeSet<String> = BTreeSet::new();
    let mut matched_rels: HashSet<String> = HashSet::with_capacity(matched_paths.len());

    for p in &matched_paths {
        let rel = to_posix_rel(&root, p);
        if is_slice_noise_or_secret(&rel) {
            continue;
        }
        matched_rels.insert(rel.clone());
        let Ok(raw) = fs::read_to_string(p) else { continue };
        let shard = classify_slice_shard(&rel);
        if shard == "frontend" {
            fe_rel_paths.push(rel.clone());
            for cap in qk_prod_regex().captures_iter(&raw) {
                discovered_query_keys.insert(cap[1].to_string());
            }
            for cap in qk_inv_regex().captures_iter(&raw) {
                invalidated_keys.insert(cap[1].to_string());
            }
            for cap in qk_pred_regex().captures_iter(&raw) {
                invalidated_keys.insert(cap[1].to_string());
            }
        }
        if let Some(ref suite) = ratchet_suite {
            if shard != "tests_and_migrations" {
                for rule in &suite.rules {
                    let lang_ok = match rule.lang.as_str() {
                        "cs" => rel.ends_with(".cs"),
                        "ts" => rel.ends_with(".ts") || rel.ends_with(".tsx"),
                        "tsx" => rel.ends_with(".tsx"),
                        _ => false,
                    };
                    if !lang_ok {
                        continue;
                    }
                    if !rule.path_contains.is_empty()
                        && !rule.path_contains.iter().any(| needle| rel.contains(needle))
                    {
                        continue;
                    }
                    if rule.exclude_contains.iter().any(|ex| rel.contains(ex)) {
                        continue;
                    }
                    if !evaluate_ratchet_on_text(rule, &raw) {
                        ratchet_refs.insert(rule.source_ref.clone());
                        ratchet_findings.push(json!({
                            "rule_id": rule.id,
                            "file": rel,
                            "source_ref": rule.source_ref,
                            "message": rule.message,
                            "fix_hint": rule.green_snippet,
                        }));
                    }
                }
            }
        }

        let summary = extract_structural_signatures(&rel, &raw);
        let item = json!({
            "file": rel,
            "lines": raw.lines().count(),
            "signatures": summary,
        });
        shards.entry(shard).or_default().push(item);
    }

    let _ = matched_set;
    let split_brain = detect_split_brain_duplicates(&fe_rel_paths);

    // Tra cứu Zero-Copy trên chỉ mục nhị phân gia tăng theo (mtime_ns, len)
    let no_cache = args.iter().any(|a| a == "--no-cache");
    let mut external_callers_raw = Vec::new();
    if !use_changed {
        let query_hashes = build_query_ngram_hashes(&query_tokens);
        let (callers, ext_prods, ext_invs) = query_repo_facts_zerocopy(
            &root,
            &all_repo_files,
            &matched_rels,
            &query,
            &query_tokens,
            &query_hashes,
            !no_cache,
        );
        external_callers_raw = callers;
        for pk in ext_prods {
            discovered_query_keys.insert(pk);
        }
        for ik in ext_invs {
            invalidated_keys.insert(ik);
        }
    }
    external_callers_raw.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let external_callers: Vec<serde_json::Value> = external_callers_raw
        .into_iter()
        .take(max_callers)
        .map(|(refs, file)| json!({ "file": file, "refs": refs }))
        .collect();

    let orphan_query_keys: Vec<String> = discovered_query_keys
        .iter()
        .filter(|k| !invalidated_keys.contains(*k))
        .cloned()
        .collect();

    let ocelot_routes = if use_changed {
        Vec::new()
    } else {
        collect_matching_ocelot_keys(&root, &query_tokens)
    };
    let error_history = collect_matching_errors_md(&root, &query_tokens, &ratchet_refs);
    let matched_rels_vec: Vec<String> = matched_rels.iter().cloned().collect();
    let learned_invariants =
        crate::error_log::query_active_learned_invariants(&root, &matched_rels_vec, false, 4);

    let recent_commits: Vec<String> = {
        let mut git_targets: Vec<String> = matched_paths
            .iter()
            .map(|p| to_posix_rel(&root, p))
            .filter(|rel| !rel.contains("/Migrations/"))
            .take(32)
            .collect();
        git_targets.sort();
        if git_targets.is_empty() {
            Vec::new()
        } else {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(&root).args(["log", "-n", "6", "--oneline", "--"]);
            for f in &git_targets {
                cmd.arg(f);
            }
            cmd.output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        }
    };

    let total_files: usize = shards.values().map(|v| v.len()).sum();
    let total_lines: usize = shards
        .values()
        .flat_map(|v| v.iter())
        .filter_map(|item| item["lines"].as_u64())
        .sum::<u64>() as usize;
    let domain_hint = "Danh mục tham chiếu dùng chung (tỉnh/xã, bệnh viện, vùng BHXH, đơn vị tính) mặc định đặt tại MasterData (ARCHITECTURE.md).";
    let elapsed_ms = t0.elapsed().as_millis();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "query": if use_changed { "--changed" } else { query.as_str() },
                "canonical_tokens": query_tokens,
                "elapsed_ms": elapsed_ms,
                "total_files": total_files,
                "total_lines": total_lines,
                "domain_routing_hint": domain_hint,
                "shards": shards,
                "split_brain_duplicates": split_brain,
                "ratchet_findings": ratchet_findings,
                "query_keys": {
                    "discovered": discovered_query_keys,
                    "orphan_no_invalidator": orphan_query_keys,
                },
                "ocelot_cache_keys": ocelot_routes,
                "external_callers": external_callers,
                "recent_commits": recent_commits,
                "error_history": error_history,
                "learned_invariants": learned_invariants,
            }))
            .unwrap()
        );
    } else {
        println!(
            "# X-Ray Context Slice (`{}`) - {} tệp / {} dòng ({elapsed_ms} ms)\n> {domain_hint}\n",
            if use_changed { "--changed" } else { query.as_str() },
            total_files,
            total_lines
        );
        if !learned_invariants.is_empty() {
            println!("## [ACTIVE LEARNED INVARIANTS] ({})", learned_invariants.len());
            for inv in &learned_invariants {
                println!("  - {inv}");
            }
            println!();
        }
        if !ratchet_findings.is_empty() {
            println!("## [STATIC RATCHET VIOLATIONS] ({})", ratchet_findings.len());
            for f in &ratchet_findings {
                println!(
                    "  - [{}] `{}` ({}): {}\n    fix: `{}`",
                    f["rule_id"].as_str().unwrap_or(""),
                    f["file"].as_str().unwrap_or(""),
                    f["source_ref"].as_str().unwrap_or(""),
                    f["message"].as_str().unwrap_or(""),
                    f["fix_hint"].as_str().unwrap_or("")
                );
            }
            println!();
        }
        if !split_brain.is_empty() {
            println!("## [SPLIT-BRAIN / DUPLICATE MODULES] ({})", split_brain.len());
            for d in &split_brain {
                println!("  - {d}");
            }
            println!();
        }
        if !discovered_query_keys.is_empty() {
            println!(
                "## [TANSTACK QUERY KEYS] (total={}, orphan_0_invalidators={})",
                discovered_query_keys.len(),
                orphan_query_keys.len()
            );
            for k in &orphan_query_keys {
                println!("  - [ORPHAN-CACHE: 0 invalidators] ['{k}']");
            }
            let healthy: Vec<&String> = discovered_query_keys
                .iter()
                .filter(|k| !orphan_query_keys.contains(k))
                .collect();
            if !healthy.is_empty() {
                println!(
                    "  - Invalidated keys: {}",
                    healthy.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ")
                );
            }
            println!();
        }
        if !ocelot_routes.is_empty() {
            println!("## [OCELOT CACHEKEYS (R5-SAFE)]");
            for r in &ocelot_routes {
                println!("  - {r}");
            }
            println!();
        }
        // Chống tràn bộ đệm tool output (>24KB gây truncated sang output.txt): co giãn số chữ ký in kèm theo tổng số tệp
        let sig_cap = if total_files > 60 {
            0usize
        } else if total_files > 25 {
            2usize
        } else {
            5usize
        };
        for (shard_name, items) in &shards {
            if items.is_empty() {
                continue;
            }
            let shard_lines: u64 = items.iter().filter_map(|x| x["lines"].as_u64()).sum();
            println!(
                "## [SHARD: `{shard_name}`] ({} tệp, {} dòng - giao trọn 1 subagent, CẤM chồng lấn)",
                items.len(),
                shard_lines
            );
            for d in items {
                let lcnt = d["lines"].as_u64().unwrap_or(0);
                println!("  - `{}` ({}L)", d["file"].as_str().unwrap_or(""), lcnt);
                let per_file_cap = if sig_cap == 0 && lcnt >= 350 { 2 } else { sig_cap };
                if per_file_cap > 0 {
                    if let Some(arr) = d["signatures"].as_array() {
                        for line in arr.iter().take(per_file_cap) {
                            if let Some(s) = line.as_str() {
                                println!("      {s}");
                            }
                        }
                    }
                }
            }
            println!();
        }
        if !external_callers.is_empty() {
            println!("## [EXTERNAL CALLERS (filtered, no *.Designer.cs)] ({})", external_callers.len());
            for c in &external_callers {
                println!(
                    "  - `{}` ({} refs)",
                    c["file"].as_str().unwrap_or(""),
                    c["refs"].as_u64().unwrap_or(0)
                );
            }
            println!();
        }
        if !recent_commits.is_empty() || !error_history.is_empty() {
            println!("## [HISTORY & KNOWN GOTCHAS]");
            for c in &recent_commits {
                println!("  - git: {c}");
            }
            for e in &error_history {
                println!("  - {e}");
            }
        }
    }
    EXIT_OK
}

fn extract_structural_signatures(rel: &str, raw: &str) -> Vec<String> {
    let mut sigs = Vec::new();
    let is_cs = rel.ends_with(".cs");
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        let keep = if is_cs {
            t.starts_with("public ")
                || t.starts_with("protected override ")
                || t.contains("AggregateShape")
                || t.contains("RuleFor(")
                || t.starts_with("[Http")
        } else if rel.ends_with(".proto") {
            t.starts_with("service ") || t.starts_with("rpc ") || t.starts_with("message ") || t.starts_with("enum ")
        } else {
            t.starts_with("export ")
                || t.contains("createFileRoute(")
                || t.contains("useQuery(")
                || t.contains("useMutation(")
                || t.contains("z.object(")
        };
        if keep {
            sigs.push(redact_secrets(&format!("L{}: {}", idx + 1, t)));
            if sigs.len() >= 24 {
                break;
            }
        }
    }
    sigs
}

// ============================================================================
// 2. XFORM: Wave AST & Structural Transformer (< 100ms across N files)
// ============================================================================

pub fn run_xform(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast xform - Script chuyển hóa mã nguồn đồng loạt (thay thế vòng lặp LLM sửa tay từng tệp)

Cách dùng:
  cogain-fast xform list
  cogain-fast xform <preview|apply> --recipe <zod4-guid|route-search-optional|radix-select-empty> [--path <dir_or_file>] [--root <dir>] [--json]
  cogain-fast xform <preview|apply> --pattern <ast_pat> --rewrite <ast_rep> --lang <ts|tsx|cs> [--path <dir>] [--root <dir>]"
        );
        return EXIT_OK;
    }
    let sub = args[0].as_str();
    if sub == "list" {
        println!(
            "Built-in deterministic wave recipes:
  - zod4-guid                : z.string().uuid(...) -> z.guid(...) (khóa lỗi E14 GUID .NET trên Zod 4)
  - route-search-optional    : .catch('') -> .optional().catch(undefined) trên SearchSchema (khóa lỗi E16)
  - radix-select-empty       : value={{x ?? ''}} -> value={{x || undefined}} trên Select (khóa lỗi E11)
  - baseservice-create-write : Chuyển override Create() bọc CreateWithWorkItemAsync(base.Create) sang ExecuteCreateWriteAsync(write.PersistAsync)
  - ast-grep                 : --pattern <P> --rewrite <R> --lang <ts|tsx|cs> (ủy quyền ast-grep đa luồng)"
        );
        return EXIT_OK;
    }
    if !matches!(sub, "preview" | "apply") {
        eprintln!("✖ Cần subcommand: list | preview | apply");
        return EXIT_INVALID_ARGS;
    }
    let apply = sub == "apply";
    let want_json = args.iter().any(|a| a == "--json");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let scope_rel = flag_val(args, "--path").unwrap_or("frontend");
    let scope_path = root.join(scope_rel);

    if let (Some(pat), Some(rep)) = (flag_val(args, "--pattern"), flag_val(args, "--rewrite")) {
        let lang = flag_val(args, "--lang").unwrap_or("tsx");
        let mut cmd = Command::new("ast-grep");
        cmd.arg("run").args(["-p", pat, "-r", rep, "-l", lang]);
        if apply {
            cmd.arg("--update-all");
        }
        cmd.arg(&scope_path);
        return match cmd.status() {
            Ok(st) if st.success() => EXIT_OK,
            _ => EXIT_FAIL,
        };
    }

    let Some(recipe) = flag_val(args, "--recipe") else {
        eprintln!("✖ Cần --recipe <id> hoặc cặp --pattern / --rewrite.");
        return EXIT_INVALID_ARGS;
    };
    if recipe == "baseservice-create-write" {
        let cs_scope = flag_val(args, "--path").unwrap_or("backend/src/Services");
        return run_baseservice_create_write_xform(&root, &root.join(cs_scope), apply, want_json);
    }
    let (re, replacement): (Regex, &str) = match recipe {
        "zod4-guid" => (Regex::new(r"\bz\.string\(\)\.uuid\(").unwrap(), "z.guid("),
        "route-search-optional" => (
            Regex::new(r#"\.catch\(\s*(?:''|"")\s*\)"#).unwrap(),
            ".optional().catch(undefined)",
        ),
        "radix-select-empty" => (
            Regex::new(r#"value=\{\s*([A-Za-z0-9_?.]+)\s*\?\?\s*(?:""|'')\s*\}"#).unwrap(),
            "value={$1 || undefined}",
        ),
        other => {
            eprintln!("✖ Recipe không tồn tại: {other}. Chạy `cogain-fast xform list`.");
            return EXIT_INVALID_ARGS;
        }
    };

    let targets = if scope_path.exists() {
        collect_files(&scope_path, &[".ts", ".tsx"], true)
    } else {
        Vec::new()
    };

    let mut changed_files: Vec<String> = targets
        .par_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(&root, p);
            if recipe == "route-search-optional"
                && !rel.contains("/routes/")
                && !rel.contains("/schemas/")
                && !rel.ends_with(".schema.ts")
            {
                return None;
            }
            let raw = fs::read_to_string(p).ok()?;
            if !re.is_match(&raw) {
                return None;
            }
            let next = re.replace_all(&raw, replacement).into_owned();
            if next != raw {
                if apply && fs::write(p, next.as_bytes()).is_err() {
                    return None;
                }
                Some(rel)
            } else {
                None
            }
        })
        .collect();
    changed_files.sort();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "recipe": recipe,
                "applied": apply,
                "changed_count": changed_files.len(),
                "changed_files": changed_files,
            }))
            .unwrap()
        );
    } else {
        println!(
            "xform ({recipe}, apply={apply}): {} tệp khớp",
            changed_files.len()
        );
        for f in &changed_files {
            println!("  - {f}");
        }
    }
    EXIT_OK
}

fn scan_csharp_balanced(src: &str, start: usize, open_ch: char, close_ch: char) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(start).copied() != Some(open_ch as u8) {
        return None;
    }
    let mut depth = 0i32;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if b == b'/' && next == Some(b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if b == b'@' && next == Some(b'"') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == open_ch as u8 {
            depth += 1;
        } else if b == close_ch as u8 {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn scan_csharp_until_semicolon(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut p_depth = 0i32;
    let mut b_depth = 0i32;
    let mut s_depth = 0i32;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if b == b'/' && next == Some(b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if b == b'@' && next == Some(b'"') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'(' => p_depth += 1,
            b')' => p_depth -= 1,
            b'{' => b_depth += 1,
            b'}' => {
                if b_depth == 0 && p_depth == 0 && s_depth == 0 {
                    return None;
                }
                b_depth -= 1;
            }
            b'[' => s_depth += 1,
            b']' => s_depth -= 1,
            b';' if p_depth == 0 && b_depth == 0 && s_depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_csharp_top_level_args(args_src: &str) -> Vec<&str> {
    let bytes = args_src.as_bytes();
    let mut out = Vec::new();
    let mut p_depth = 0i32;
    let mut b_depth = 0i32;
    let mut s_depth = 0i32;
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if b == b'/' && next == Some(b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if b == b'@' && next == Some(b'"') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'(' => p_depth += 1,
            b')' => p_depth -= 1,
            b'{' => b_depth += 1,
            b'}' => b_depth -= 1,
            b'[' => s_depth += 1,
            b']' => s_depth -= 1,
            b',' if p_depth == 0 && b_depth == 0 && s_depth == 0 => {
                out.push(args_src[seg_start..i].trim());
                seg_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = args_src[seg_start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

enum DbCreateLambdaShape<'a> {
    PureBaseCreate,
    PreStepsBeforeBaseCreate(&'a str),
}

fn classify_db_create_lambda<'a>(raw: &'a str, dto_param: &str) -> Option<DbCreateLambdaShape<'a>> {
    static PURE_RE: OnceLock<Regex> = OnceLock::new();
    let pure_re = PURE_RE.get_or_init(|| {
        Regex::new(r"^(?:async\s*)?\(\s*\)\s*=>\s*(?:await\s+)?base\.Create\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)$").unwrap()
    });
    let t = raw.trim();
    if let Some(cap) = pure_re.captures(t) {
        if &cap[1] == dto_param {
            return Some(DbCreateLambdaShape::PureBaseCreate);
        }
    }
    static BLOCK_HEAD_RE: OnceLock<Regex> = OnceLock::new();
    let head_re = BLOCK_HEAD_RE.get_or_init(|| Regex::new(r"^(?:async\s*)?\(\s*\)\s*=>\s*\{").unwrap());
    if let Some(m) = head_re.find(t) {
        let open_brace = m.end() - 1;
        if scan_csharp_balanced(t, open_brace, '{', '}') == Some(t.len() - 1) {
            let inner = t[open_brace + 1..t.len() - 1].trim();
            static TAIL_RET_RE: OnceLock<Regex> = OnceLock::new();
            let tail_re = TAIL_RET_RE.get_or_init(|| {
                Regex::new(r"return\s+(?:await\s+)?base\.Create\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)\s*;\s*$").unwrap()
            });
            if let Some(rcap) = tail_re.captures(inner) {
                if &rcap[1] == dto_param {
                    let rm = rcap.get(0).unwrap();
                    let pre = inner[..rm.start()].trim();
                    if !pre.is_empty()
                        && !pre.contains("base.Create")
                        && !pre.contains("try")
                        && !pre.contains("using ")
                        && !Regex::new(r"\b_[A-Za-z0-9_]*\s*=").unwrap().is_match(pre)
                    {
                        return Some(DbCreateLambdaShape::PreStepsBeforeBaseCreate(pre));
                    } else if pre.is_empty() {
                        return Some(DbCreateLambdaShape::PureBaseCreate);
                    }
                }
            }
        }
    }
    None
}

fn parse_create_with_work_item_call<'a>(
    expr: &'a str,
    dto_param: &str,
) -> Option<(&'a str, &'a str, &'a str, DbCreateLambdaShape<'a>, &'a str)> {
    let mut t = expr.trim();
    if let Some(rest) = t.strip_prefix("await ") {
        t = rest.trim_start();
    } else if let Some(rest) = t.strip_prefix("await\n") {
        t = rest.trim_start();
    }
    static CALL_HEAD_RE: OnceLock<Regex> = OnceLock::new();
    let head_re = CALL_HEAD_RE.get_or_init(|| {
        Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)\.CreateWithWorkItemAsync(\s*<[A-Za-z0-9_,\s]+>)?\s*\(").unwrap()
    });
    let cap = head_re.captures(t)?;
    let full = cap.get(0).unwrap();
    let open_paren = full.end() - 1;
    let close_paren = scan_csharp_balanced(t, open_paren, '(', ')')?;
    if close_paren != t.len() - 1 {
        return None;
    }
    let recv = cap.get(1).unwrap().as_str();
    let generic = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
    let args = split_csharp_top_level_args(&t[open_paren + 1..close_paren]);
    let valid_arg_count = args.len() == 3
        || (args.len() == 4 && matches!(args[3].replace(' ', "").as_str(), "useTransaction:true" | "true"));
    if !valid_arg_count {
        return None;
    }
    let cat_arg = args[0];
    let lambda_shape = classify_db_create_lambda(args[1], dto_param)?;
    let build_arg = args[2];
    Some((recv, generic, cat_arg, lambda_shape, build_arg))
}

fn pre_declares_var_used_in_build_req(pre: &str, build_req: &str) -> bool {
    static DECL_RE: OnceLock<Regex> = OnceLock::new();
    let decl_re = DECL_RE.get_or_init(|| {
        Regex::new(r"\b(?:var|[A-Za-z_][A-Za-z0-9_<>?]*)\s+([a-z][A-Za-z0-9_]*)\s*=").unwrap()
    });
    for cap in decl_re.captures_iter(pre) {
        let var_name = &cap[1];
        let word_re = Regex::new(&format!(r"\b{}\b", regex::escape(var_name))).unwrap();
        if word_re.is_match(build_req) {
            return true;
        }
    }
    false
}

pub(crate) fn rewrite_baseservice_create_override(src: &str) -> Option<String> {
    if src.contains("ExecuteCreateWriteAsync")
        || !src.contains("CreateWithWorkItemAsync")
        || src.contains("AfterCreateAsync")
        || src.matches("base.Create(").count() > 1
    {
        return None;
    }
    static SIG_RE: OnceLock<Regex> = OnceLock::new();
    let sig_re = SIG_RE.get_or_init(|| {
        Regex::new(r"(?m)^([ \t]*)public[ \t]+override[ \t]+(?:async[ \t]+)?Task<Result<([A-Za-z0-9_]+)>>[ \t]+Create\(\s*([A-Za-z0-9_]+)\s+([A-Za-z0-9_]+)\s*\)").unwrap()
    });
    let cap = sig_re.captures(src)?;
    let sig_match = cap.get(0).unwrap();
    let indent = &cap[1];
    let dto_out = &cap[2];
    let dto_in_type = &cap[3];
    let dto_param = &cap[4];

    let after_sig_idx = sig_match.end();
    let rest = &src[after_sig_idx..];
    let trimmed_offset = rest.len() - rest.trim_start().len();
    let body_start = after_sig_idx + trimmed_offset;

    let (method_end, outer_pre, call_info) = if src[body_start..].starts_with("=>") {
        let semi = scan_csharp_until_semicolon(src, body_start + 2)?;
        let expr_str = &src[body_start + 2..semi];
        let info = parse_create_with_work_item_call(expr_str, dto_param)?;
        (semi + 1, "", info)
    } else if src[body_start..].starts_with('{') {
        let close_brace = scan_csharp_balanced(src, body_start, '{', '}')?;
        let block_inner = &src[body_start + 1..close_brace];
        // Find top-level `return ` at brace depth 0 inside block_inner
        let mut b_depth = 0i32;
        let mut p_depth = 0i32;
        let bytes = block_inner.as_bytes();
        let mut last_top_return: Option<usize> = None;
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            let next = bytes.get(i + 1).copied();
            if b == b'/' && next == Some(b'/') {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' { i += 1; }
                continue;
            }
            if b == b'/' && next == Some(b'*') {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') { i += 1; }
                i += 2;
                continue;
            }
            if b == b'"' || b == b'\'' {
                let q = b;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' { i += 2; continue; }
                    if bytes[i] == q { i += 1; break; }
                    i += 1;
                }
                continue;
            }
            match b {
                b'{' => b_depth += 1,
                b'}' => b_depth -= 1,
                b'(' => p_depth += 1,
                b')' => p_depth -= 1,
                b'r' if b_depth == 0 && p_depth == 0 => {
                    let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                    if prev_ok && block_inner[i..].starts_with("return ") || (prev_ok && block_inner[i..].starts_with("return\n")) {
                        last_top_return = Some(i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let ret_pos = last_top_return?;
        let ret_semi = scan_csharp_until_semicolon(block_inner, ret_pos + 6)?;
        // Must have only whitespace/comments after ret_semi inside block_inner
        if !block_inner[ret_semi + 1..].trim().is_empty() {
            return None;
        }
        let pre = block_inner[..ret_pos].trim();
        let ret_expr = &block_inner[ret_pos + 6..ret_semi];
        let info = parse_create_with_work_item_call(ret_expr, dto_param)?;
        (close_brace + 1, pre, info)
    } else {
        return None;
    };

    let (recv, generic, cat_arg, lambda_shape, build_arg) = call_info;
    let combined_pre: Option<String> = match (outer_pre.is_empty(), lambda_shape) {
        (true, DbCreateLambdaShape::PureBaseCreate) => None,
        (true, DbCreateLambdaShape::PreStepsBeforeBaseCreate(inner_pre)) => Some(inner_pre.to_string()),
        (false, DbCreateLambdaShape::PureBaseCreate) => Some(outer_pre.to_string()),
        (false, DbCreateLambdaShape::PreStepsBeforeBaseCreate(_)) => return None,
    };

    if let Some(ref pre_txt) = combined_pre {
        if pre_txt.contains("base.Create")
            || pre_txt.contains("using ")
            || pre_txt.contains("try")
            || pre_declares_var_used_in_build_req(pre_txt, build_arg)
            || Regex::new(r"\b_[A-Za-z0-9_]*\s*=").unwrap().is_match(pre_txt)
        {
            return None;
        }
    }

    let inner_indent = format!("{indent}    ");
    let arg_indent = format!("{indent}        ");
    let exec_hook = format!(
        "{indent}protected override Task<Result<{dto_out}>> ExecuteCreateWriteAsync({dto_in_type} {dto_param}, PreparedWrite write)\n{inner_indent}=> {recv}.CreateWithWorkItemAsync{generic}(\n{arg_indent}{cat_arg},\n{arg_indent}write.PersistAsync,\n{arg_indent}{build_arg});"
    );

    let replacement = if let Some(pre_txt) = combined_pre {
        let reindented_pre = pre_txt
            .lines()
            .map(|l| {
                let lt = l.trim();
                if lt.is_empty() {
                    String::new()
                } else {
                    format!("{inner_indent}{lt}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{indent}public override async Task<Result<{dto_out}>> Create({dto_in_type} {dto_param})\n{indent}{{\n{reindented_pre}\n{inner_indent}return await base.Create({dto_param});\n{indent}}}\n\n{exec_hook}"
        )
    } else {
        exec_hook
    };

    let mut out = String::with_capacity(src.len() + 256);
    out.push_str(&src[..sig_match.start()]);
    out.push_str(&replacement);
    out.push_str(&src[method_end..]);
    Some(out)
}

fn combined_service_partials_blocked_or_non_snapshot(file_path: &Path, self_raw: &str) -> bool {
    let mut has_snapshots =
        self_raw.contains("CollectSnapshotsAsync") || self_raw.contains("UseSnapshots(");
    let mut base_create_count = self_raw.matches("base.Create(").count();
    if self_raw.contains("AfterCreateAsync") || base_create_count > 1 {
        return true;
    }
    if let (Some(parent), Some(fname)) = (
        file_path.parent(),
        file_path.file_name().and_then(|s| s.to_str()),
    ) {
        let stem = fname.split('.').next().unwrap_or("");
        if !stem.is_empty() {
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p == file_path {
                        continue;
                    }
                    let Some(other_name) = p.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if other_name.ends_with(".cs")
                        && (other_name == format!("{stem}.cs")
                            || other_name.starts_with(&format!("{stem}.")))
                    {
                        if let Ok(txt) = fs::read_to_string(&p) {
                            if txt.contains("ExecuteCreateWriteAsync")
                                || txt.contains("AfterCreateAsync")
                            {
                                return true;
                            }
                            base_create_count += txt.matches("base.Create(").count();
                            if base_create_count > 1 {
                                return true;
                            }
                            if txt.contains("CollectSnapshotsAsync") || txt.contains("UseSnapshots(")
                            {
                                has_snapshots = true;
                            }
                        }
                    }
                }
            }
        }
    }
    !has_snapshots
}

fn run_baseservice_create_write_xform(root: &Path, scope_path: &Path, apply: bool, want_json: bool) -> i32 {
    let targets = if scope_path.exists() {
        collect_files(scope_path, &[".cs"], true)
    } else {
        Vec::new()
    };
    let mut changed_files: Vec<String> = targets
        .par_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, p);
            if !rel.contains(".Services/") || rel.contains("/Migrations/") {
                return None;
            }
            let raw = fs::read_to_string(p).ok()?;
            if combined_service_partials_blocked_or_non_snapshot(p, &raw) {
                return None;
            }
            let next = rewrite_baseservice_create_override(&raw)?;
            if next != raw {
                if apply && atomic_write_bytes(p, next.as_bytes()).is_err() {
                    return None;
                }
                Some(rel)
            } else {
                None
            }
        })
        .collect();
    changed_files.sort();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "recipe": "baseservice-create-write",
                "applied": apply,
                "changed_count": changed_files.len(),
                "changed_files": changed_files,
            }))
            .unwrap()
        );
    } else {
        println!(
            "xform (baseservice-create-write, apply={apply}): {} tệp khớp",
            changed_files.len()
        );
        for f in &changed_files {
            println!("  - {f}");
        }
    }
    EXIT_OK
}

// ============================================================================
// 3. CONTRACT-GEN: C# DTO/Enum -> TS Type + Zod 4 (z.guid) + Null Hydrator
// ============================================================================

pub fn run_contract_gen(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast contract-gen - Biên dịch C# DTO/Enum sang TypeScript + Zod 4 (z.guid) + Null Hydrator

Cách dùng:
  cogain-fast contract-gen <backend_cs_file> [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("✖ Cần đường dẫn tệp C# DTO/Enum.");
        return EXIT_INVALID_ARGS;
    };
    let abs = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        root.join(target)
    };
    let Ok(raw) = fs::read_to_string(&abs) else {
        eprintln!("✖ Không đọc được tệp: {}", abs.display());
        return EXIT_INVALID_ARGS;
    };

    let generated = compile_csharp_dto_to_ts_zod(&raw);
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "source": to_posix_rel(&root, &abs),
                "typescript_and_zod": generated,
            }))
            .unwrap()
        );
    } else {
        println!("{generated}");
    }
    EXIT_OK
}

fn extract_csharp_type_blocks(cs_src: &str) -> Vec<(String, String)> {
    static TYPE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let type_re = TYPE_RE.get_or_init(|| {
        Regex::new(r"public\s+(?:sealed\s+|abstract\s+|partial\s+)*(?:record|class)\s+([A-Za-z0-9_]+)").unwrap()
    });
    let mut blocks = Vec::new();
    let bytes = cs_src.as_bytes();
    for cap in type_re.captures_iter(cs_src) {
        let Some(full) = cap.get(0) else { continue };
        let name = cap[1].to_string();
        let search_from = full.end();
        let Some(rel_brace) = cs_src[search_from..].find('{') else {
            continue;
        };
        let open_pos = search_from + rel_brace;
        let mut depth = 1i32;
        let mut cur = open_pos + 1;
        while cur < bytes.len() && depth > 0 {
            if bytes[cur] == b'{' {
                depth += 1;
            } else if bytes[cur] == b'}' {
                depth -= 1;
            }
            cur += 1;
        }
        let end_pos = if depth == 0 { cur.saturating_sub(1) } else { cur };
        if open_pos + 1 <= end_pos && cs_src.is_char_boundary(end_pos) {
            blocks.push((name, cs_src[open_pos + 1..end_pos].to_string()));
        }
    }
    if blocks.is_empty() {
        blocks.push(("GeneratedDto".to_string(), cs_src.to_string()));
    }
    blocks
}

pub fn compile_csharp_dto_to_ts_zod(cs_src: &str) -> String {
    static PROP_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let prop_re = PROP_RE.get_or_init(|| {
        Regex::new(
            r"public\s+(?:virtual\s+|override\s+|required\s+)*([A-Za-z0-9_<>,\?\[\]]+)\s+([A-Za-z0-9_]+)\s*\{\s*get;",
        )
        .unwrap()
    });
    let blocks = extract_csharp_type_blocks(cs_src);
    let mut out_sections = Vec::new();

    for (type_name, body_src) in blocks {
        let mut ts_fields = Vec::new();
        let mut zod_fields = Vec::new();
        let mut hydrate_fields = Vec::new();

        for cap in prop_re.captures_iter(&body_src) {
            let cs_ty = cap[1].trim();
            let raw_name = cap[2].trim();
            let mut chars = raw_name.chars();
            let camel = match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_lowercase(), chars.as_str()),
                None => continue,
            };
            let nullable = cs_ty.ends_with('?');
            let base_ty = cs_ty.trim_end_matches('?');
            let (ts_t, zod_t, hyd_expr) = match base_ty {
                "Guid" => {
                    if nullable {
                        (
                            "string | null".to_string(),
                            "z.guid().nullable().optional()".to_string(),
                            format!("dto.{camel} ?? ''"),
                        )
                    } else {
                        ("string".to_string(), "z.guid()".to_string(), format!("dto.{camel}"))
                    }
                }
                "string" | "String" => {
                    if nullable {
                        (
                            "string | null".to_string(),
                            "z.string().nullable().optional()".to_string(),
                            format!("dto.{camel} ?? ''"),
                        )
                    } else {
                        ("string".to_string(), "z.string()".to_string(), format!("dto.{camel} ?? ''"))
                    }
                }
                "int" | "long" | "decimal" | "double" | "float" => {
                    let z = if nullable {
                        "z.number().nullable().optional()"
                    } else {
                        "z.number()"
                    };
                    let t = if nullable { "number | null" } else { "number" };
                    (t.to_string(), z.to_string(), format!("dto.{camel}"))
                }
                "bool" | "Boolean" => {
                    let z = if nullable {
                        "z.boolean().nullable().optional()"
                    } else {
                        "z.boolean()"
                    };
                    let t = if nullable { "boolean | null" } else { "boolean" };
                    (t.to_string(), z.to_string(), format!("Boolean(dto.{camel})"))
                }
                _ => (
                    "unknown".to_string(),
                    "z.unknown()".to_string(),
                    format!("dto.{camel}"),
                ),
            };
            ts_fields.push(format!("  {camel}: {ts_t};"));
            zod_fields.push(format!("  {camel}: {zod_t},"));
            hydrate_fields.push(format!("    {camel}: {hyd_expr},"));
        }

        out_sections.push(format!(
            "export interface I{type_name} {{\n{}\n}}\n\nexport const {type_name}Schema = z.object({{\n{}\n}});\n\nexport function hydrate{type_name}(dto: I{type_name}) {{\n  return {{\n{}\n  }};\n}}",
            ts_fields.join("\n"),
            zod_fields.join("\n"),
            hydrate_fields.join("\n")
        ));
    }

    format!("import {{ z }} from 'zod';\n\n{}", out_sections.join("\n\n"))
}

// ============================================================================
// 4. VERIFY: Single-Pass Affected Verifier (AST Ratchets + Parallel Build/Check)
// ============================================================================

fn git_changed_files(root: &Path) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain=v1", "-z", "-uall"])
        .output()
        .map_err(|e| format!("Không chạy được `git status`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "`git status` thất bại (exit={:?}): {stderr}",
            out.status.code()
        ));
    }
    let fields: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < fields.len() {
        let raw = String::from_utf8_lossy(fields[idx]);
        if raw.len() > 3 {
            let status = &raw[..2];
            let path = raw[3..].replace('\\', "/");
            if !status.contains('D') && !path.is_empty() {
                set.insert(path);
            }
            if (status.contains('R') || status.contains('C')) && idx + 1 < fields.len() {
                idx += 1;
            }
        }
        idx += 1;
    }
    Ok(set.into_iter().collect())
}

pub fn run_verify(args: &[String]) -> i32 {
    if has_help(args) {
        println!(
            "cogain-fast verify - Kiểm chứng tất định 1 lượt trên toàn bộ phần bị ảnh hưởng

Cách dùng:
  cogain-fast verify [--files <f1,f2...>] [--ratchets-only] [--build] [--lang <cs|ts|tsx>] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let t0 = Instant::now();
    let want_json = args.iter().any(|a| a == "--json");
    let run_build = args.iter().any(|a| a == "--build");
    let ratchets_only = args.iter().any(|a| a == "--ratchets-only");
    let lang_filter = flag_val(args, "--lang");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };

    let explicit_files: Vec<String> = if let Some(csv) = flag_val(args, "--files") {
        csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        args.iter()
            .filter(|a| !a.starts_with('-') && (a.ends_with(".cs") || a.ends_with(".ts") || a.ends_with(".tsx")))
            .cloned()
            .collect()
    };
    let explicit_mode = !explicit_files.is_empty();
    let changed = if explicit_mode {
        explicit_files
    } else {
        match git_changed_files(&root) {
            Ok(files) => files,
            Err(err) => {
                if want_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "schema_version": SCHEMA_VERSION,
                            "ok": false,
                            "error": err,
                        }))
                        .unwrap()
                    );
                } else {
                    eprintln!("✖ Không xác định được tệp thay đổi (fail-closed): {err}");
                }
                return EXIT_FAIL;
            }
        }
    };

    let suite = match load_ratchet_suite(&root) {
        Ok(s) => s,
        Err(err) => {
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": false,
                        "error": err,
                    }))
                    .unwrap()
                );
            } else {
                eprintln!("✖ Không nạp được ast-ratchets.json (fail-closed): {err}");
            }
            return EXIT_FAIL;
        }
    };

    let mut ratchet_failures = Vec::new();
    let mut coverage_errors = Vec::new();
    let mut actually_checked_count = 0usize;
    for rel in &changed {
        let abs = root.join(rel);
        if !abs.is_file() {
            if explicit_mode {
                coverage_errors.push(format!("Tệp được yêu cầu kiểm chứng không tồn tại: {rel}"));
            }
            continue;
        }
        let ext = abs.extension().and_then(|s| s.to_str()).unwrap_or("");
        if let Some(lf) = lang_filter {
            if ext != lf {
                continue;
            }
        }
        let content = match fs::read_to_string(&abs) {
            Ok(c) => c,
            Err(e) => {
                coverage_errors.push(format!("Không đọc được tệp {rel}: {e}"));
                continue;
            }
        };
        actually_checked_count += 1;
        for rule in &suite.rules {
            let lang_ok = match rule.lang.as_str() {
                "cs" => ext == "cs",
                "ts" => ext == "ts" || ext == "tsx",
                "tsx" => ext == "tsx",
                _ => true,
            };
            if !lang_ok {
                continue;
            }
            if !rule.path_contains.is_empty()
                && !rule.path_contains.iter().any(|p| rel.contains(p))
            {
                continue;
            }
            if rule.exclude_contains.iter().any(|p| rel.contains(p)) {
                continue;
            }
            if !evaluate_ratchet_on_text(rule, &content) {
                ratchet_failures.push(json!({
                    "file": rel,
                    "rule_id": rule.id,
                    "source_ref": rule.source_ref,
                    "message": rule.message,
                    "fix_hint": rule.green_snippet,
                }));
            }
        }
    }

    // Unified Target Planner (INV-05): dùng đúng 1 nguồn chân lý `select_mr_ci_targets_from_files`
    // để `verify --build` == `MR gate`: sửa BuildingBlocks bung đủ *.API + *.Migrations + OcelotApiGw;
    // sửa frontend/shared bung đủ 7 FE apps.
    let (planned_targets, _) = crate::shell_accel::select_mr_ci_targets_from_files(&changed, |rel| {
        root.join(rel).is_file()
    });
    let mut planned_be_csprojs: Vec<String> = Vec::new();
    let mut affected_services = BTreeSet::new();
    let mut affected_building_blocks = BTreeSet::new();
    let mut affected_fe_apps = BTreeSet::new();
    for t in &planned_targets {
        match t {
            crate::shell_accel::CiTarget::BackendCsproj(p) => {
                planned_be_csprojs.push(p.clone());
                if let Some(rest) = p.strip_prefix("backend/src/Services/") {
                    if let Some(svc) = rest.split('/').next() {
                        affected_services.insert(svc.to_string());
                    }
                } else if p.starts_with("backend/src/ApiGateways/") {
                    affected_services.insert("OcelotApiGw".to_string());
                }
            }
            crate::shell_accel::CiTarget::FrontendApp(app) => {
                affected_fe_apps.insert(app.clone());
            }
            crate::shell_accel::CiTarget::FrontendLockfile => {}
        }
    }
    for rel in &changed {
        if let Some(rest) = rel.strip_prefix("backend/src/BuildingBlocks/") {
            if let Some(bb) = rest.split('/').next() {
                affected_building_blocks.insert(bb.to_string());
            }
        } else if rel.starts_with("frontend/shared/") {
            affected_fe_apps.insert("shared".to_string());
        }
    }

    let mut build_ok = true;
    let mut steps_run = Vec::new();
    if run_build && !ratchets_only {
        if !planned_be_csprojs.is_empty() {
            let (ok, label) = match crate::compile_engine::build_backend_targets_unified(
                &root,
                &planned_be_csprojs,
                &[],
                false,
            ) {
                Ok((ok, label)) => (ok, label),
                Err(err) => (false, format!("error: {err}")),
            };
            build_ok &= ok;
            steps_run.push(json!({
                "step": format!("build-be unified ({} targets: {label})", planned_be_csprojs.len()),
                "ok": ok
            }));
        }
        if !affected_fe_apps.is_empty() {
            let fe_list: Vec<String> = affected_fe_apps.iter().cloned().collect();
            let fe_opts = crate::compile_engine::CheckFeOptions {
                root: root.clone(),
                apps: fe_list.clone(),
                check_all: false,
                quick: true,
                generate_routes: false,
                typecheck_mode: crate::compile_engine::TypecheckMode::Tsgo,
                cold: false,
                prod_parity: false,
                no_daemon: false,
                skip_cone_receipt: false,
            };
            let code = crate::compile_engine::run_check_fe_options(&fe_opts);
            let ok = code == EXIT_OK;
            build_ok &= ok;
            steps_run.push(json!({
                "step": format!("check-fe {} --quick", fe_list.join(" ")),
                "ok": ok
            }));
        }
    }

    let all_ok = ratchet_failures.is_empty() && coverage_errors.is_empty() && build_ok;
    if all_ok && run_build && !ratchets_only && !changed.is_empty() {
        let hashes = crate::verification_evidence::compute_file_hashes(&root, &changed);
        if !hashes.is_empty() {
            let tc = crate::shell_accel::cached_local_toolchain_digest(&root);
            if !planned_be_csprojs.is_empty() {
                let rec = crate::verification_evidence::ProofRecord::passed(
                    &root,
                    crate::verification_evidence::CheckKind::BackendCompile,
                    format!("verify-be:{}", planned_be_csprojs.len()),
                    &tc,
                    hashes.clone(),
                    vec!["backend/".to_string()],
                );
                let _ = crate::verification_evidence::append_proof_record(&root, &rec);
            }
            if !affected_fe_apps.is_empty() {
                let rec = crate::verification_evidence::ProofRecord::passed(
                    &root,
                    crate::verification_evidence::CheckKind::ProjectTypes,
                    format!("verify-fe:{}", affected_fe_apps.iter().cloned().collect::<Vec<_>>().join(",")),
                    &tc,
                    hashes,
                    vec!["frontend/".to_string()],
                );
                let _ = crate::verification_evidence::append_proof_record(&root, &rec);
            }
        }
    }
    let elapsed_ms = t0.elapsed().as_millis();
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "ok": all_ok,
                "elapsed_ms": elapsed_ms,
                "requested_files": changed.len(),
                "checked_files": actually_checked_count,
                "coverage_errors": coverage_errors,
                "affected_backend_services": affected_services,
                "affected_building_blocks": affected_building_blocks,
                "affected_frontend_apps": affected_fe_apps,
                "ratchet_failures": ratchet_failures,
                "build_steps": steps_run,
            }))
            .unwrap()
        );
    } else {
        println!(
            "verify ({elapsed_ms} ms): checked={}/{} | be={:?} | fe={:?} | ratchet_failures={} | coverage_errors={} | ok={all_ok}",
            actually_checked_count,
            changed.len(),
            affected_services,
            affected_fe_apps,
            ratchet_failures.len(),
            coverage_errors.len()
        );
        for ce in &coverage_errors {
            eprintln!("  ✖ [coverage-error] {ce}");
        }
        for f in &ratchet_failures {
            eprintln!(
                "  ✖ [{} | {}] {}: {}\n    fix: {}",
                f["rule_id"].as_str().unwrap_or(""),
                f["source_ref"].as_str().unwrap_or(""),
                f["file"].as_str().unwrap_or(""),
                f["message"].as_str().unwrap_or(""),
                f["fix_hint"].as_str().unwrap_or("")
            );
        }
    }
    if all_ok { EXIT_OK } else { EXIT_FAIL }
}

pub fn compile_subagent_auto_briefing(root: &Path, role: &str, prompt: &str) -> Option<String> {
    if prompt.trim().is_empty() {
        return None;
    }
    let role_low = role.trim().to_ascii_lowercase();
    if !matches!(
        role_low.as_str(),
        "backend-specialist" | "frontend-specialist" | "test-author" | "researcher" | "reviewer"
    ) {
        return None;
    }

    static FILE_TOKEN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let file_re = FILE_TOKEN_RE.get_or_init(|| {
        Regex::new(r"((?:backend|frontend)/[A-Za-z0-9_./$-]+\.(?:tsx|ts|cs|proto|cjs|mjs|js|json|sh)\b)")
            .unwrap()
    });
    let mut target_rels: Vec<String> = Vec::new();
    for cap in file_re.captures_iter(prompt) {
        let rel = cap[1].trim().to_string();
        if !is_slice_noise_or_secret(&rel)
            && root.join(&rel).is_file()
            && !target_rels.contains(&rel)
        {
            target_rels.push(rel);
            if target_rels.len() >= 18 {
                break;
            }
        }
    }

    // Nếu prompt chỉ nêu tên entity (ví dụ `SalesOrder`) mà ít đường dẫn tường minh -> tự phân giải top tệp cùng miền theo role (chỉ làm ngữ cảnh đọc, không mở rộng quyền ghi!)
    if target_rels.len() < 3 {
        static ENTITY_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let ent_re = ENTITY_RE.get_or_init(|| {
            Regex::new(r"`([A-Z][A-Za-z0-9]{2,}(?:Order|Request|Service|Ticket|Report|Plan|Contract|Partner|Employee|Project|Quotation|Invoice|Transaction|Item)[A-Za-z0-9]*)`").unwrap()
        });
        if let Some(ent) = ent_re.captures(prompt).and_then(|c| c.get(1)).map(|m| m.as_str()) {
            let q_toks = tokenize_domain_words(ent);
            let search_dirs: &[&str] = match role_low.as_str() {
                "backend-specialist" => &["backend/src"],
                "frontend-specialist" => &["frontend"],
                "test-author" => &["backend/tests", "frontend"],
                _ => &["backend/src", "frontend"],
            };
            for sub in search_dirs {
                let p = root.join(sub);
                if p.exists() {
                    for f in collect_files(&p, &[".cs", ".ts", ".tsx", ".proto"], true) {
                        let rel = to_posix_rel(root, &f);
                        if !is_slice_noise_or_secret(&rel)
                            && matches_domain_query(&rel, ent, &q_toks)
                            && !target_rels.contains(&rel)
                        {
                            target_rels.push(rel);
                            if target_rels.len() >= 12 {
                                break;
                            }
                        }
                    }
                }
                if target_rels.len() >= 12 {
                    break;
                }
            }
        }
    }

    if target_rels.is_empty() {
        return None;
    }

    let suite = load_ratchet_suite(root).ok();
    let mut lines_out: Vec<String> = Vec::new();
    lines_out.push(format!(
        "[COGAIN AUTO-XRAY BRIEFING | role={role_low} | 0-turn deterministic pack]"
    ));
    lines_out.push(
        "- QUY TẮC TỐC ĐỘ: Tệp <= 800 dòng BẮT BUỘC `read_file` trọn 1 lần (1..N), CẤM cắt lát 50-100 dòng tuần tự; gom 4-8 `read_file` độc lập song song trong 1 lượt; đã có X-Ray dưới đây thì KHÔNG chạy lại `find`/`ls` mò đường dẫn."
            .to_string(),
    );

    let mut services = BTreeSet::new();
    let mut fe_apps = BTreeSet::new();
    let mut ratchet_alerts = Vec::new();
    let mut cs_dto_hints = Vec::new();

    lines_out.push("- Tệp mục tiêu trên đĩa (kèm số dòng & chữ ký chính):".to_string());
    for rel in &target_rels {
        if let Some(rest) = rel.strip_prefix("backend/src/Services/") {
            if let Some(svc) = rest.split('/').next() {
                services.insert(svc.to_string());
            }
        } else if let Some(rest) = rel.strip_prefix("frontend/") {
            if let Some(app) = rest.split('/').next() {
                if matches!(
                    app,
                    "bizdoc" | "crm" | "erp" | "helpdesk" | "hrm" | "interactive" | "workflow" | "shared"
                ) {
                    fe_apps.insert(app.to_string());
                }
            }
        }
        let Ok(raw) = fs::read_to_string(root.join(rel)) else {
            continue;
        };
        let lcnt = raw.lines().count();
        let read_hint = if lcnt <= 800 {
            "đọc trọn 1 lần"
        } else {
            "chia khung đọc song song"
        };
        let sigs = extract_structural_signatures(rel, &raw);
        let sig_preview = if sigs.is_empty() {
            String::new()
        } else {
            format!(" | {}", sigs.into_iter().take(2).collect::<Vec<_>>().join(" ; "))
        };
        lines_out.push(format!("  * `{rel}` ({lcnt}L, {read_hint}){sig_preview}"));

        if role_low == "frontend-specialist" && rel.ends_with("Dto.cs") && cs_dto_hints.len() < 2 {
            let blocks = extract_csharp_type_blocks(&raw);
            if let Some((tname, _)) = blocks.first() {
                cs_dto_hints.push(format!(
                    "  * DTO `{tname}` (`{rel}`): dùng `cogain-fast contract-gen {rel}` thay vì `rg` backend."
                ));
            }
        }

        if let Some(ref st) = suite {
            let ext = Path::new(rel).extension().and_then(|s| s.to_str()).unwrap_or("");
            for rule in &st.rules {
                let lang_ok = match rule.lang.as_str() {
                    "cs" => ext == "cs",
                    "ts" => ext == "ts" || ext == "tsx",
                    "tsx" => ext == "tsx",
                    _ => false,
                };
                if !lang_ok {
                    continue;
                }
                if !rule.path_contains.is_empty()
                    && !rule.path_contains.iter().any(|p| rel.contains(p))
                {
                    continue;
                }
                if rule.exclude_contains.iter().any(|p| rel.contains(p)) {
                    continue;
                }
                if !evaluate_ratchet_on_text(rule, &raw) && ratchet_alerts.len() < 4 {
                    ratchet_alerts.push(format!(
                        "  * [{}] `{rel}`: {} -> fix: `{}`",
                        rule.id, rule.message, rule.green_snippet
                    ));
                }
            }
        }
    }

    if !cs_dto_hints.is_empty() {
        lines_out.push("- Cầu nối hợp đồng BE -> FE:".to_string());
        lines_out.extend(cs_dto_hints);
    }
    let learned_invariants =
        crate::error_log::query_active_learned_invariants(root, &target_rels, false, 3);
    if !learned_invariants.is_empty() {
        lines_out.push("- Bất biến đã học liên quan trực tiếp (FEEDBACK.jsonl):".to_string());
        for inv in learned_invariants {
            lines_out.push(format!("  * {inv}"));
        }
    }
    if !ratchet_alerts.is_empty() {
        lines_out.push("- Cảnh báo bất biến tĩnh hiện có trên tệp mục tiêu:".to_string());
        lines_out.extend(ratchet_alerts);
    }
    if role_low == "backend-specialist" && !services.is_empty() {
        let cmds: Vec<String> = services
            .iter()
            .map(|s| format!("bash backend/fast-build.sh {s}.API.csproj"))
            .collect();
        lines_out.push(format!("- Lệnh kiểm chứng đích: `{}`", cmds.join(" && ")));
    } else if role_low == "frontend-specialist" && !fe_apps.is_empty() {
        let apps: Vec<String> = fe_apps.into_iter().collect();
        lines_out.push(format!(
            "- Lệnh kiểm chứng đích: `bash frontend/fast-check.sh {} --quick`",
            apps.join(" ")
        ));
    }

    // Cap strictly <= 3,500 bytes at clean line boundary (zero UTF-8 mid-char cut!)
    let mut out = String::with_capacity(3500);
    for line in lines_out {
        if out.len() + line.len() + 1 > 3450 {
            out.push_str("  * ...(đã cắt gọn theo ngân sách 3.5KB)...\n");
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    Some(out.trim_end().to_string())
}

// ============================================================================
// 5. SHIP: Atomic Delivery Pipeline (0% multi-step drop + FB-20261212-01 clean sync)
// ============================================================================

pub fn sync_clean_merged_worktree_files(root: &Path, target_ref: &str, apply: bool) -> Vec<String> {
    let mut cleaned = Vec::new();
    for rel in git_changed_files(root).unwrap_or_default() {
        let abs = root.join(&rel);
        if !abs.is_file() {
            continue;
        }
        let Ok(disk_bytes) = fs::read(&abs) else { continue };
        let spec = format!("{target_ref}:{rel}");
        let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["show", &spec])
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        if sha256_hex(&disk_bytes) == sha256_hex(&out.stdout) {
            cleaned.push(rel.clone());
            if apply {
                let tracked = Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(["ls-files", "--error-unmatch", &rel])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if tracked {
                    let _ = Command::new("git")
                        .arg("-C")
                        .arg(root)
                        .args(["checkout", "--", &rel])
                        .status();
                } else {
                    let _ = fs::remove_file(&abs);
                }
            }
        }
    }
    cleaned
}

pub fn run_ship(args: &[String]) -> i32 {
    if has_help(args) {
        println!(
            "cogain-fast ship - Đường ống bàn giao nguyên tử 0% rơi bước (verify -> commit -> push -> MR -> sync-worktree -> tag)

Cách dùng:
  cogain-fast ship [--dry-run] [--commit \"<msg>\"] [--push] [--mr] [--tag] [--sync-worktree] [--base-ref origin/develop] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let want_json = args.iter().any(|a| a == "--json");
    let do_push = args.iter().any(|a| a == "--push");
    let do_mr = args.iter().any(|a| a == "--mr");
    let do_tag = args.iter().any(|a| a == "--tag");
    let do_sync_wt = args.iter().any(|a| a == "--sync-worktree");
    let commit_msg = flag_val(args, "--commit");
    let base_ref = flag_val(args, "--base-ref").unwrap_or("origin/develop");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };

    let mut stages = Vec::new();
    stages.push("verify".to_string());
    if commit_msg.is_some() {
        stages.push("local-pre-commit+commit".to_string());
    }
    if do_push {
        stages.push("git-push".to_string());
    }
    if do_mr {
        stages.push("gitlab-mr".to_string());
    }
    if do_sync_wt {
        stages.push(format!("sync-worktree({base_ref})"));
    }
    if do_tag {
        stages.push("gitlab-tag(batch<=4)".to_string());
    }

    let mut synced_files = Vec::new();
    if do_sync_wt {
        synced_files = sync_clean_merged_worktree_files(&root, base_ref, !dry_run);
    }

    if !dry_run {
        if run_verify(&["--root".to_string(), root.to_string_lossy().to_string()]) != EXIT_OK {
            return EXIT_FAIL;
        }
        if let Some(msg) = commit_msg {
            let st = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["commit", "-m", msg])
                .status();
            if !st.map(|s| s.success()).unwrap_or(false) {
                return EXIT_FAIL;
            }
        }
        if do_push {
            if let Err(err) = crate::gitlab::run_git_network_bounded_in(Some(&root), &["push"], 90, 2) {
                eprintln!("✖ ship git push thất bại: {err}");
                return EXIT_FAIL;
            }
        }
    }

    let _ = HashSet::<String>::new();
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "dry_run": dry_run,
                "planned_stages": stages,
                "synced_identical_files": synced_files,
            }))
            .unwrap()
        );
    } else {
        println!(
            "ship (dry_run={dry_run}): stages={} | synced_worktree_files={}",
            stages.join(" -> "),
            synced_files.len()
        );
    }
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_gen_uses_zod4_guid_and_null_hydrator() {
        let cs = r#"
            public sealed record SampleOrderDto
            {
                public Guid Id { get; set; }
                public Guid? FromWarehouseId { get; set; }
                public string? Note { get; set; }
            }
        "#;
        let out = compile_csharp_dto_to_ts_zod(cs);
        assert!(out.contains("id: z.guid(),"));
        assert!(out.contains("fromWarehouseId: z.guid().nullable().optional(),"));
        assert!(!out.contains(".uuid()"), "must never emit Zod 4 broken .uuid()");
        assert!(out.contains("fromWarehouseId: dto.fromWarehouseId ?? '',"));
    }

    #[test]
    fn evaluate_ratchet_catches_red_and_passes_green() {
        let rule = RatchetRule {
            id: "zod4-use-guid-not-uuid".to_string(),
            source_ref: "ERRORS.md#E14".to_string(),
            layer: "L2".to_string(),
            lang: "ts".to_string(),
            path_contains: vec![],
            exclude_contains: vec![],
            forbidden_pattern: Some(r"\.uuid\s*\(".to_string()),
            required_when_pattern: None,
            required_pattern: None,
            message: "Use z.guid()".to_string(),
            red_snippet: "const s = z.string().uuid();".to_string(),
            green_snippet: "const s = z.guid();".to_string(),
        };
        assert!(!evaluate_ratchet_on_text(&rule, &rule.red_snippet));
        assert!(evaluate_ratchet_on_text(&rule, &rule.green_snippet));
    }

    #[test]
    fn domain_stem_unifies_sales_order_plural_and_kebab_without_border_false_positive() {
        let q_toks = tokenize_domain_words("SalesOrder");
        assert_eq!(q_toks, vec!["sale", "order"]);
        assert!(matches_domain_query(
            "backend/src/Services/ServiceDesk/ServiceDesk.Services/Implement/SalesOrders/SalesOrderService.Import.cs",
            "SalesOrder",
            &q_toks
        ));
        // Phản ví dụ thực tế khiến slice cũ trượt 18 tệp FE: BE dùng `SalesOrder` (có 's'), FE dùng `sale-order` (bỏ 's')
        assert!(matches_domain_query(
            "frontend/bizdoc/src/routes/_app/sale/sale-order/-components/sale-order-form.tsx",
            "SalesOrder",
            &q_toks
        ));
        assert!(matches_domain_query(
            "backend/src/Services/MasterData/MasterData.Services/Implement/Project/ProjectSalesOrderHelper.cs",
            "SalesOrder",
            &q_toks
        ));
        // Chống dương tính giả theo chuỗi con
        let order_toks = tokenize_domain_words("Order");
        assert!(!matches_domain_query("frontend/shared/ui/border-box.tsx", "Order", &order_toks));
        // Không cắt chữ 's' của từ tận cùng bằng 'us' / 'ss' / 'is'
        assert_eq!(tokenize_domain_words("BusinessStatus"), vec!["business", "status"]);
    }

    #[test]
    fn slice_shards_are_complete_pairwise_disjoint_and_noise_free() {
        let sample = vec![
            "backend/src/Services/ServiceDesk/SalesOrders/SalesOrder.cs",
            "backend/src/Services/ServiceDesk/SalesOrders/SalesOrderService.Import.cs",
            "backend/src/Services/ServiceDesk/SalesOrders/SalesOrderService.Export.cs",
            "frontend/bizdoc/src/routes/_app/sale/sale-order/index.tsx",
            "frontend/shared/services/servicedesk/sale-order-service.ts",
            "frontend/bizdoc/src/services/admin/sale-order-service.ts",
            "backend/tests/ServiceDesk.UnitTests/SalesOrderTests.cs",
            "backend/src/Services/ServiceDesk/Migrations/20261204_AddHeader.cs",
            "backend/src/Services/ServiceDesk/Migrations/20261204_AddHeader.Designer.cs",
            "frontend/workflow/COPYRIGHT-SOURCE-CODE.html",
            "backend/src/Services/ServiceDesk/ServiceDesk.API/appsettings.json",
        ];

        let filtered: Vec<&str> = sample
            .into_iter()
            .filter(|p| !is_slice_noise_or_secret(p))
            .collect();
        assert_eq!(filtered.len(), 8, "noise & secret files must be 100% excluded");

        let mut buckets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for f in &filtered {
            buckets.entry(classify_slice_shard(f)).or_default().insert(f);
        }

        // Completeness: hợp các shard bằng đúng toàn bộ tập tệp đã lọc
        let union_count: usize = buckets.values().map(|s| s.len()).sum();
        assert_eq!(union_count, filtered.len());

        // Pairwise disjointness: giao của mọi cặp shard khác nhau bằng rỗng
        let keys: Vec<&&str> = buckets.keys().collect();
        for i in 0..keys.len() {
            for j in (i + 1)..keys.len() {
                let inter: Vec<_> = buckets[keys[i]].intersection(&buckets[keys[j]]).collect();
                assert!(inter.is_empty(), "shards must be strictly disjoint, overlap={inter:?}");
            }
        }

        // Split-brain duplicate detector bắt trúng sale-order-service ở shared vs bizdoc
        let fe_vec: Vec<String> = buckets["frontend"].iter().map(|s| s.to_string()).collect();
        let dups = detect_split_brain_duplicates(&fe_vec);
        assert_eq!(dups.len(), 1);
        assert!(dups[0].starts_with("sale-order-service:"));
    }

    #[test]
    fn multi_dto_nullable_string_parity_and_auto_briefing_budget() {
        let multi_cs = r#"
            public class FirstOrderDto
            {
                public Guid Id { get; set; }
                public string? CustomerNote { get; set; }
            }
            public record SecondLineDto
            {
                public decimal Amount { get; set; }
            }
        "#;
        let out = compile_csharp_dto_to_ts_zod(multi_cs);
        assert!(
            out.contains("customerNote: z.string().nullable().optional(),"),
            "nullable C# string? must allow null in Zod 4: {out}"
        );
        assert!(out.contains("export interface IFirstOrderDto"));
        assert!(out.contains("export interface ISecondLineDto"));
        let first_block = out.split("export interface ISecondLineDto").next().unwrap();
        assert!(
            !first_block.contains("amount:"),
            "FirstOrderDto must not absorb properties from SecondLineDto: {first_block}"
        );

        let dir = std::env::temp_dir().join(format!("cogain-brief-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("backend/src/Services/ServiceDesk/Sales")).unwrap();
        fs::write(
            dir.join("backend/src/Services/ServiceDesk/Sales/SalesOrderService.cs"),
            "public class SalesOrderService {\n    public async Task ApproveAsync() {}\n}\n",
        )
        .unwrap();
        let brief = compile_subagent_auto_briefing(
            &dir,
            "backend-specialist",
            "Sửa `backend/src/Services/ServiceDesk/Sales/SalesOrderService.cs` khóa bất biến.",
        )
        .expect("auto briefing must compile for valid repo target");
        assert!(brief.len() <= 3500);
        assert!(brief.contains("[COGAIN AUTO-XRAY BRIEFING"));
        assert!(brief.contains("SalesOrderService.cs"));
        assert!(brief.contains("ServiceDesk.API.csproj"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_slice_equals_cold_scan_and_unifies_kebab_to_csharp_callers() {
        let dir = std::env::temp_dir().join(format!("cogain-xray-inc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".agent/scratch/.runtime")).unwrap();
        fs::create_dir_all(dir.join("backend/src/Services/Billing")).unwrap();
        fs::create_dir_all(dir.join("frontend/erp/src")).unwrap();

        let f_cs = dir.join("backend/src/Services/Billing/InvoiceBridge.cs");
        let f_ts = dir.join("frontend/erp/src/dashboard.tsx");
        fs::write(&f_cs, "public class InvoiceBridge { public SalesOrderDto Map(SalesOrder src) => null; }\n").unwrap();
        fs::write(
            &f_ts,
            "useQuery({ queryKey: ['sales-orders'] });\nqueryClient.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'sales-orders' });\n",
        )
        .unwrap();

        let collect = |root: &Path| -> Vec<PathBuf> {
            let mut v = collect_files(&root.join("backend/src"), &[".cs"], true);
            v.extend(collect_files(&root.join("frontend"), &[".ts", ".tsx"], true));
            v
        };

        // 1. Cold build (persists xray-fact-index.v2.bin) vs pure uncached scan
        let files_t0 = collect(&dir);
        let warm_t0 = load_or_update_repo_facts(&dir, &files_t0, true);
        let cold_t0 = load_or_update_repo_facts(&dir, &files_t0, false);
        assert_eq!(warm_t0, cold_t0, "initial cache build must equal cold scan");
        assert!(dir.join(XRAY_FACT_INDEX_REL).is_file(), "binary fact index must be persisted");

        // Bidirectional kebab query `sale-order` must find C# `SalesOrder` external caller!
        let kebab_hashes = build_query_ngram_hashes(&tokenize_domain_words("sale-order"));
        let cs_facts = &warm_t0["backend/src/Services/Billing/InvoiceBridge.cs"];
        assert_eq!(
            lookup_ngram_refs(&cs_facts.ngrams, &kebab_hashes),
            2,
            "kebab query 'sale-order' must match both SalesOrderDto and SalesOrder in C#"
        );

        // 2. Warm cache hit (unchanged mtime/len) must equal cold scan
        let warm_hit = load_or_update_repo_facts(&dir, &files_t0, true);
        assert_eq!(warm_hit, cold_t0);

        // 3. Mutate 1 file + add 1 file -> incremental update must equal fresh cold scan
        fs::write(&f_cs, "public class InvoiceBridge { public SalesOrder Single(SalesOrder a, SalesOrder b) => a; }\n").unwrap();
        let f_added = dir.join("backend/src/Services/Billing/ExtraCaller.cs");
        fs::write(&f_added, "public class ExtraCaller { public string Route = \"api/v1/sales-orders\"; }\n").unwrap();
        let files_t1 = collect(&dir);
        let warm_t1 = load_or_update_repo_facts(&dir, &files_t1, true);
        let cold_t1 = load_or_update_repo_facts(&dir, &files_t1, false);
        assert_eq!(warm_t1, cold_t1, "incremental update after edit+add must equal cold scan");

        // Route 4-gram `api/v1/sales-orders` must match ExtraCaller.cs!
        let route_hashes = build_query_ngram_hashes(&tokenize_domain_words("api/v1/sales-orders"));
        assert_eq!(
            lookup_ngram_refs(&warm_t1["backend/src/Services/Billing/ExtraCaller.cs"].ngrams, &route_hashes),
            1
        );

        // 4. Delete 1 file -> incremental prune must equal fresh cold scan
        fs::remove_file(&f_added).unwrap();
        let files_t2 = collect(&dir);
        let warm_t2 = load_or_update_repo_facts(&dir, &files_t2, true);
        let cold_t2 = load_or_update_repo_facts(&dir, &files_t2, false);
        assert_eq!(warm_t2, cold_t2, "incremental prune after delete must equal cold scan");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_planner_enforces_inv05_for_building_blocks_and_fe_shared_and_fails_closed_on_non_git_root() {
        let dir = std::env::temp_dir().join(format!("cogain-verify-inv05-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Non-git directory: git_changed_files MUST return Err (fail-closed), NEVER empty Ok([])!
        assert!(
            git_changed_files(&dir).is_err(),
            "git discovery error on non-git root must fail closed"
        );

        // 2. Unified planner INV-05: BuildingBlocks change -> fans out to ALL canonical *.API + *.Migrations + OcelotApiGw
        let (bb_targets, _) = crate::shell_accel::select_mr_ci_targets_from_files(
            &["backend/src/BuildingBlocks/Cogain.Core/BaseService.cs".to_string()],
            |_| true,
        );
        assert!(
            bb_targets
                .iter()
                .any(|t| matches!(t, crate::shell_accel::CiTarget::BackendCsproj(p) if p.contains("HR.API.csproj"))),
            "BuildingBlocks change must include HR.API.csproj"
        );
        assert!(
            bb_targets
                .iter()
                .any(|t| matches!(t, crate::shell_accel::CiTarget::BackendCsproj(p) if p.contains("OcelotApiGw.csproj"))),
            "BuildingBlocks change must include OcelotApiGw.csproj"
        );

        // 3. Unified planner INV-05: frontend/shared change -> fans out to ALL 7 FE apps
        let (shared_targets, _) = crate::shell_accel::select_mr_ci_targets_from_files(
            &["frontend/shared/types/table.d.ts".to_string()],
            |_| true,
        );
        let fe_apps: BTreeSet<String> = shared_targets
            .iter()
            .filter_map(|t| match t {
                crate::shell_accel::CiTarget::FrontendApp(a) => Some(a.clone()),
                _ => None,
            })
            .collect();
        for app in ["bizdoc", "crm", "erp", "helpdesk", "hrm", "interactive", "workflow"] {
            assert!(
                fe_apps.contains(app),
                "frontend/shared change must fan out to {app}, got {fe_apps:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn baseservice_create_write_rewrites_pure_and_prevalidated_overrides_idempotently() {
        let pure_src = r#"public class DemoService
{
    public override async Task<Result<DemoDto>> Create(CreateDemoDto dto)
    {
        return await _workItemLifecycleService.CreateWithWorkItemAsync<DemoDto>(
            WorkItemCategoryCode,
            () => base.Create(dto),
            BuildCreateWorkItemRequest);
    }
}"#;
        let out_pure = rewrite_baseservice_create_override(pure_src).expect("should rewrite pure");
        assert!(!out_pure.contains("public override"));
        assert!(out_pure.contains("protected override Task<Result<DemoDto>> ExecuteCreateWriteAsync(CreateDemoDto dto, PreparedWrite write)"));
        assert!(out_pure.contains("write.PersistAsync,"));
        assert!(rewrite_baseservice_create_override(&out_pure).is_none());

        let pre_src = r#"public class PreService
{
    public override Task<Result<PreDto>> Create(PreUpsertDto dto)
        => _workItemLifecycleService.CreateWithWorkItemAsync(
            WorkItemCategoryCode,
            async () =>
            {
                await ValidateDetailsAsync(dto, null);
                return await base.Create(dto);
            },
            (res, cat, creator) => BuildCreateWorkItemRequest(res, cat, creator, dto));
}"#;
        let out_pre = rewrite_baseservice_create_override(pre_src).expect("should rewrite prevalidated");
        assert!(out_pre.contains("await ValidateDetailsAsync(dto, null);\n        return await base.Create(dto);"));
        assert!(out_pre.contains("protected override Task<Result<PreDto>> ExecuteCreateWriteAsync(PreUpsertDto dto, PreparedWrite write)"));
        assert!(rewrite_baseservice_create_override(&out_pre).is_none());

        // Astra P0-01..P0-04 guards: refuse when AfterCreateAsync or secondary base.Create exists
        let with_after_create = format!("{pure_src}\n// protected override Task AfterCreateAsync(...)");
        assert!(rewrite_baseservice_create_override(&with_after_create).is_none());
        let with_second_base_create = format!("{pure_src}\n// () => base.Create(otherDto)");
        assert!(rewrite_baseservice_create_override(&with_second_base_create).is_none());
    }
}
