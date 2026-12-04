use aho_corasick::{AhoCorasick, AhoCorasickKind, Anchored, Input, MatchKind, StartKind};
use memchr::memchr;
use rustc_hash::FxHashMap;

use super::{
    ExactRewriteRule, PathRewriteRule, PrefixRewriteRule, QueryParamSet, QueryRewriteMode,
    TemplateRewriteRule, UrlRewriteConfig,
};
use crate::error::PluginError;

const MAX_TEMPLATE_PARAMS: usize = 16;
const STACK_SPAN_CAP: usize = 8;

#[derive(Debug, Clone)]
struct CompiledPrefix {
    prefix: Box<[u8]>,
    replace: Box<[u8]>,
}

#[derive(Debug, Clone)]
enum SegMatch {
    Lit(Box<[u8]>),
    Param(u8),
    Wildcard(u8),
}

#[derive(Debug, Clone)]
enum TargetPiece {
    Lit(Box<[u8]>),
    Param(u8),
}

#[derive(Debug, Clone)]
struct CompiledTemplate {
    segments: Box<[SegMatch]>,
    target: Box<[TargetPiece]>,
}

#[derive(Debug, Clone)]
struct CompiledLiteralRules {
    ac: AhoCorasick,
    replacements: Box<[Box<[u8]>]>,
}

#[derive(Debug, Clone)]
pub(crate) struct CompiledPathEngine {
    exact: FxHashMap<Box<[u8]>, Box<[u8]>>,
    prefixes: Box<[CompiledPrefix]>,
    templates: Box<[CompiledTemplate]>,
    literals: Option<CompiledLiteralRules>,
}

#[derive(Debug, Clone)]
pub(crate) enum CompiledQueryEngine {
    Drop,
    Replace(Box<[u8]>),
    Keep {
        strip_ac: Option<AhoCorasick>,
        strip_lens: Box<[usize]>,
        set_tail: Box<[u8]>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct RewriteEngine {
    path: Option<CompiledPathEngine>,
    query: CompiledQueryEngine,
}

#[derive(Debug, Clone, Copy)]
struct LiteralSpan {
    start: usize,
    end: usize,
    rule_idx: usize,
}

pub(crate) enum RewriteOutcome {
    Unchanged,
    Rewritten { bytes: Vec<u8>, path_len: usize },
    InvalidOutput,
}

impl RewriteEngine {
    pub(crate) fn compile(plugin_id: &str, cfg: &UrlRewriteConfig) -> Result<Self, PluginError> {
        let path = compile_path_engine(plugin_id, cfg)?;
        let query = compile_query_engine(plugin_id, cfg)?;
        Ok(Self { path, query })
    }

    pub(crate) fn apply(&self, path_in: &[u8], query_in: &[u8]) -> RewriteOutcome {
        let mut path_buf: Vec<u8> = Vec::new();
        let path_changed = match &self.path {
            Some(pe) => apply_path(pe, path_in, &mut path_buf),
            None => false,
        };
        let out_path = if path_changed {
            path_buf.as_slice()
        } else {
            path_in
        };

        if path_changed && !is_safe_path(out_path) {
            return RewriteOutcome::InvalidOutput;
        }

        let mut kept = KeptSpans::new();
        let mut static_tail: &[u8] = b"";
        let mut query_changed = false;

        match &self.query {
            CompiledQueryEngine::Drop => {
                query_changed = !query_in.is_empty();
            }
            CompiledQueryEngine::Replace(rep) => {
                static_tail = rep;
                query_changed = query_in != static_tail;
            }
            CompiledQueryEngine::Keep {
                strip_ac,
                strip_lens,
                set_tail,
            } => {
                let stripped = if let Some(ac) = strip_ac
                    && !query_in.is_empty()
                    && ac.is_match(query_in)
                {
                    filter_query_params(ac, strip_lens, query_in, &mut kept)
                } else {
                    false
                };

                if stripped {
                    query_changed = true;
                } else if !query_in.is_empty() {
                    kept.total_len = query_in.len();
                    kept.stack[0] = (0, query_in.len());
                    kept.stack_len = 1;
                }

                if !set_tail.is_empty() {
                    static_tail = set_tail;
                    query_changed = !(kept.total_len == 0 && query_in == static_tail);
                }
            }
        }

        if !path_changed && !query_changed {
            return RewriteOutcome::Unchanged;
        }

        let need_amp = kept.total_len > 0 && !static_tail.is_empty();
        let out_query_len = kept.total_len + usize::from(need_amp) + static_tail.len();
        let path_len = out_path.len();
        let total_len = path_len + out_query_len;

        let mut bytes = if path_changed && path_buf.capacity() >= total_len {
            path_buf
        } else {
            let mut v = Vec::with_capacity(total_len);
            v.extend_from_slice(out_path);
            v
        };

        if kept.total_len > 0 {
            for (i, &(s, e)) in kept.as_slice().iter().enumerate() {
                if i > 0 {
                    bytes.push(b'&');
                }
                bytes.extend_from_slice(&query_in[s..e]);
            }
        }
        if need_amp {
            bytes.push(b'&');
        }
        if !static_tail.is_empty() {
            bytes.extend_from_slice(static_tail);
        }

        if !is_safe_path(&bytes[..path_len]) || !is_safe_query(&bytes[path_len..]) {
            return RewriteOutcome::InvalidOutput;
        }

        RewriteOutcome::Rewritten { bytes, path_len }
    }
}

fn compile_path_engine(
    plugin_id: &str,
    cfg: &UrlRewriteConfig,
) -> Result<Option<CompiledPathEngine>, PluginError> {
    if cfg.path_exact.is_empty()
        && cfg.path_prefix.is_empty()
        && cfg.path_template.is_empty()
        && cfg.path_rules.is_empty()
    {
        return Ok(None);
    }

    let mut exact: FxHashMap<Box<[u8]>, Box<[u8]>> =
        FxHashMap::with_capacity_and_hasher(cfg.path_exact.len(), Default::default());
    for ExactRewriteRule { match_path, replace } in &cfg.path_exact {
        exact.insert(
            match_path.as_bytes().into(),
            replace.as_bytes().into(),
        );
    }

    let mut prefixes: Vec<CompiledPrefix> = cfg
        .path_prefix
        .iter()
        .map(|PrefixRewriteRule { match_prefix, replace }| CompiledPrefix {
            prefix: match_prefix.as_bytes().into(),
            replace: replace.as_bytes().into(),
        })
        .collect();
    prefixes.sort_by_key(|a| std::cmp::Reverse(a.prefix.len()));

    let mut templates = Vec::with_capacity(cfg.path_template.len());
    for rule in &cfg.path_template {
        templates.push(compile_template(plugin_id, rule)?);
    }

    let literals = if cfg.path_rules.is_empty() {
        None
    } else {
        let finds: Vec<&str> = cfg.path_rules.iter().map(|r| r.find.as_str()).collect();
        let ac = AhoCorasick::builder()
            .kind(Some(AhoCorasickKind::DFA))
            .match_kind(MatchKind::LeftmostLongest)
            .build(&finds)
            .map_err(|e| {
                PluginError::Config(format!(
                    "Plugin '{plugin_id}': failed to compile path_rules DFA: {e}"
                ))
            })?;
        let replacements: Box<[Box<[u8]>]> = cfg
            .path_rules
            .iter()
            .map(|PathRewriteRule { replace, .. }| replace.as_bytes().into())
            .collect();
        Some(CompiledLiteralRules { ac, replacements })
    };

    Ok(Some(CompiledPathEngine {
        exact,
        prefixes: prefixes.into_boxed_slice(),
        templates: templates.into_boxed_slice(),
        literals,
    }))
}

fn compile_query_engine(
    plugin_id: &str,
    cfg: &UrlRewriteConfig,
) -> Result<CompiledQueryEngine, PluginError> {
    match cfg.query_mode {
        QueryRewriteMode::Drop => Ok(CompiledQueryEngine::Drop),
        QueryRewriteMode::Replace => Ok(CompiledQueryEngine::Replace(
            cfg.query_replace
                .as_deref()
                .unwrap_or("")
                .as_bytes()
                .into(),
        )),
        QueryRewriteMode::Keep => {
            let mut strip_keys: Vec<&str> =
                Vec::with_capacity(cfg.remove_params.len() + cfg.set_params.len());
            for k in &cfg.remove_params {
                strip_keys.push(k.as_str());
            }
            for QueryParamSet { key, .. } in &cfg.set_params {
                if !strip_keys.contains(&key.as_str()) {
                    strip_keys.push(key.as_str());
                }
            }

            let (strip_ac, strip_lens) = if strip_keys.is_empty() {
                (None, Box::default())
            } else {
                let ac = AhoCorasick::builder()
                    .kind(Some(AhoCorasickKind::DFA))
                    .start_kind(StartKind::Both)
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(&strip_keys)
                    .map_err(|e| {
                        PluginError::Config(format!(
                            "Plugin '{plugin_id}': failed to compile query strip DFA: {e}"
                        ))
                    })?;
                let lens: Box<[usize]> = strip_keys.iter().map(|k| k.len()).collect();
                (Some(ac), lens)
            };

            let mut set_tail = Vec::new();
            for (i, QueryParamSet { key, value }) in cfg.set_params.iter().enumerate() {
                if i > 0 {
                    set_tail.push(b'&');
                }
                set_tail.extend_from_slice(key.as_bytes());
                set_tail.push(b'=');
                set_tail.extend_from_slice(value.as_bytes());
            }

            Ok(CompiledQueryEngine::Keep {
                strip_ac,
                strip_lens,
                set_tail: set_tail.into_boxed_slice(),
            })
        }
    }
}

fn compile_template(
    plugin_id: &str,
    rule: &TemplateRewriteRule,
) -> Result<CompiledTemplate, PluginError> {
    let mut param_names: Vec<&str> = Vec::new();
    let mut segments = Vec::new();
    let raw_segs: Vec<&str> = rule.match_template[1..].split('/').collect();

    for (idx, seg) in raw_segs.iter().enumerate() {
        if let Some(name) = seg.strip_prefix(':') {
            validate_param_name(plugin_id, name, &param_names)?;
            let pid = param_names.len() as u8;
            param_names.push(name);
            segments.push(SegMatch::Param(pid));
        } else if let Some(name) = seg.strip_prefix('*') {
            if idx + 1 != raw_segs.len() {
                return Err(PluginError::Config(format!(
                    "Plugin '{plugin_id}': wildcard '*{name}' must be the final segment in path_template"
                )));
            }
            validate_param_name(plugin_id, name, &param_names)?;
            let pid = param_names.len() as u8;
            param_names.push(name);
            segments.push(SegMatch::Wildcard(pid));
        } else {
            segments.push(SegMatch::Lit(seg.as_bytes().into()));
        }
    }

    let mut target_pieces = Vec::new();
    let tb = rule.target.as_bytes();
    let mut lit_start = 0usize;
    let mut i = 0usize;
    while i < tb.len() {
        if tb[i] == b':' || tb[i] == b'*' {
            let name_start = i + 1;
            let mut name_end = name_start;
            while name_end < tb.len()
                && (tb[name_end].is_ascii_alphanumeric() || tb[name_end] == b'_')
            {
                name_end += 1;
            }
            if name_end > name_start {
                let name = std::str::from_utf8(&tb[name_start..name_end]).unwrap_or("");
                let pid = param_names
                    .iter()
                    .position(|&p| p == name)
                    .ok_or_else(|| {
                        PluginError::Config(format!(
                            "Plugin '{plugin_id}': path_template target references unknown param '{name}'"
                        ))
                    })? as u8;
                if i > lit_start {
                    target_pieces.push(TargetPiece::Lit(tb[lit_start..i].into()));
                }
                target_pieces.push(TargetPiece::Param(pid));
                i = name_end;
                lit_start = name_end;
                continue;
            }
        }
        i += 1;
    }
    if lit_start < tb.len() {
        target_pieces.push(TargetPiece::Lit(tb[lit_start..].into()));
    }

    Ok(CompiledTemplate {
        segments: segments.into_boxed_slice(),
        target: target_pieces.into_boxed_slice(),
    })
}

fn validate_param_name(
    plugin_id: &str,
    name: &str,
    existing: &[&str],
) -> Result<(), PluginError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': invalid path_template param name '{name}'"
        )));
    }
    if existing.contains(&name) {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': duplicate path_template param '{name}'"
        )));
    }
    if existing.len() >= MAX_TEMPLATE_PARAMS {
        return Err(PluginError::Config(format!(
            "Plugin '{plugin_id}': path_template exceeds max {MAX_TEMPLATE_PARAMS} params"
        )));
    }
    Ok(())
}

fn apply_path(pe: &CompiledPathEngine, path: &[u8], out: &mut Vec<u8>) -> bool {
    if let Some(rep) = pe.exact.get(path) {
        if rep.as_ref() == path {
            return false;
        }
        out.reserve(rep.len());
        out.extend_from_slice(rep);
        return true;
    }

    for rule in pe.prefixes.iter() {
        let p = rule.prefix.as_ref();
        if !path.starts_with(p) {
            continue;
        }
        let is_root = p == b"/";
        if !is_root && path.len() > p.len() && path[p.len()] != b'/' {
            continue;
        }

        let rep = rule.replace.as_ref();
        let suffix = &path[p.len()..];
        if rep.is_empty() {
            if suffix.is_empty() {
                out.push(b'/');
            } else {
                out.reserve(suffix.len());
                out.extend_from_slice(suffix);
            }
        } else if is_root {
            let need_slash = !rep.ends_with(b"/") && !suffix.starts_with(b"/");
            out.reserve(rep.len() + usize::from(need_slash) + suffix.len());
            out.extend_from_slice(rep);
            if need_slash {
                out.push(b'/');
            }
            out.extend_from_slice(suffix);
        } else if rep == b"/" && suffix.starts_with(b"/") {
            out.reserve(suffix.len());
            out.extend_from_slice(suffix);
        } else {
            out.reserve(rep.len() + suffix.len());
            out.extend_from_slice(rep);
            out.extend_from_slice(suffix);
        }
        return out.as_slice() != path;
    }

    for tpl in pe.templates.iter() {
        if match_and_render_template(tpl, path, out) {
            return out.as_slice() != path;
        }
    }

    if let Some(lit) = &pe.literals {
        return apply_literal_rules(lit, path, out);
    }

    false
}

struct KeptSpans {
    stack: [(usize, usize); STACK_SPAN_CAP],
    stack_len: usize,
    overflow: Vec<(usize, usize)>,
    total_len: usize,
}

impl KeptSpans {
    #[inline(always)]
    fn new() -> Self {
        Self {
            stack: [(0, 0); STACK_SPAN_CAP],
            stack_len: 0,
            overflow: Vec::new(),
            total_len: 0,
        }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[(usize, usize)] {
        if self.overflow.is_empty() {
            &self.stack[..self.stack_len]
        } else {
            &self.overflow
        }
    }
}

#[inline(never)]
fn filter_query_params(
    ac: &AhoCorasick,
    strip_lens: &[usize],
    query_in: &[u8],
    kept: &mut KeptSpans,
) -> bool {
    let mut stripped = false;
    let mut pos = 0usize;
    while pos <= query_in.len() {
        let rest = &query_in[pos..];
        let seg_end = memchr(b'&', rest)
            .map(|idx| pos + idx)
            .unwrap_or(query_in.len());
        let seg = &query_in[pos..seg_end];
        let key = match memchr(b'=', seg) {
            Some(eq) => &seg[..eq],
            None => seg,
        };

        let should_strip = if key.is_empty() {
            false
        } else if let Some(m) = ac.find(Input::new(key).anchored(Anchored::Yes)) {
            strip_lens[m.pattern().as_usize()] == key.len() && m.end() == key.len()
        } else {
            false
        };

        if should_strip {
            stripped = true;
        } else if !seg.is_empty() {
            if kept.total_len > 0 {
                kept.total_len += 1;
            }
            kept.total_len += seg.len();
            if kept.stack_len < STACK_SPAN_CAP {
                kept.stack[kept.stack_len] = (pos, seg_end);
                kept.stack_len += 1;
            } else {
                if kept.overflow.is_empty() {
                    kept.overflow.reserve(STACK_SPAN_CAP * 2);
                    kept.overflow.extend_from_slice(&kept.stack[..kept.stack_len]);
                }
                kept.overflow.push((pos, seg_end));
            }
        }

        if seg_end == query_in.len() {
            break;
        }
        pos = seg_end + 1;
    }
    stripped
}

#[inline(never)]
fn apply_literal_rules(lit: &CompiledLiteralRules, path: &[u8], out: &mut Vec<u8>) -> bool {
    let mut stack = [LiteralSpan {
        start: 0,
        end: 0,
        rule_idx: 0,
    }; STACK_SPAN_CAP];
    let mut stack_len = 0usize;
    let mut overflow: Vec<LiteralSpan> = Vec::new();
    let mut delta: isize = 0;
    let mut changed = false;

    for m in lit.ac.find_iter(path) {
        let rule_idx = m.pattern().as_usize();
        let start = m.start();
        let end = m.end();
        let rep = lit.replacements[rule_idx].as_ref();
        if rep != &path[start..end] {
            changed = true;
        }
        delta += rep.len() as isize - (end - start) as isize;
        let sp = LiteralSpan {
            start,
            end,
            rule_idx,
        };
        if stack_len < STACK_SPAN_CAP {
            stack[stack_len] = sp;
            stack_len += 1;
        } else {
            if overflow.is_empty() {
                overflow.reserve(STACK_SPAN_CAP * 2);
                overflow.extend_from_slice(&stack[..stack_len]);
            }
            overflow.push(sp);
        }
    }

    if !changed {
        return false;
    }
    let new_len = (path.len() as isize + delta).max(0) as usize;
    out.reserve(new_len);
    let spans: &[LiteralSpan] = if overflow.is_empty() {
        &stack[..stack_len]
    } else {
        &overflow
    };
    let mut cursor = 0usize;
    for sp in spans {
        out.extend_from_slice(&path[cursor..sp.start]);
        out.extend_from_slice(&lit.replacements[sp.rule_idx]);
        cursor = sp.end;
    }
    out.extend_from_slice(&path[cursor..]);
    true
}

#[inline(never)]
fn match_and_render_template(tpl: &CompiledTemplate, path: &[u8], out: &mut Vec<u8>) -> bool {
    if path.first() != Some(&b'/') {
        return false;
    }
    let mut captures = [(0usize, 0usize); MAX_TEMPLATE_PARAMS];
    let mut pos = 1usize;
    let segs = tpl.segments.as_ref();

    for (idx, seg) in segs.iter().enumerate() {
        match seg {
            SegMatch::Wildcard(pid) => {
                captures[*pid as usize] = (pos, path.len());
                pos = path.len();
                break;
            }
            SegMatch::Lit(expected) => {
                if pos > path.len() {
                    return false;
                }
                let end = memchr(b'/', &path[pos..])
                    .map(|rel| pos + rel)
                    .unwrap_or(path.len());
                if &path[pos..end] != expected.as_ref() {
                    return false;
                }
                let is_last = idx + 1 == segs.len();
                if end == path.len() {
                    if !is_last {
                        return false;
                    }
                    pos = end;
                } else {
                    if is_last {
                        return false;
                    }
                    pos = end + 1;
                }
            }
            SegMatch::Param(pid) => {
                if pos >= path.len() {
                    return false;
                }
                let end = memchr(b'/', &path[pos..])
                    .map(|rel| pos + rel)
                    .unwrap_or(path.len());
                if end == pos {
                    return false;
                }
                captures[*pid as usize] = (pos, end);
                let is_last = idx + 1 == segs.len();
                if end == path.len() {
                    if !is_last {
                        return false;
                    }
                    pos = end;
                } else {
                    if is_last {
                        return false;
                    }
                    pos = end + 1;
                }
            }
        }
    }

    if pos != path.len() {
        return false;
    }

    let mut total = 0usize;
    for piece in tpl.target.iter() {
        match piece {
            TargetPiece::Lit(b) => total += b.len(),
            TargetPiece::Param(pid) => {
                let (s, e) = captures[*pid as usize];
                total += e - s;
            }
        }
    }
    out.reserve(total);
    for piece in tpl.target.iter() {
        match piece {
            TargetPiece::Lit(b) => out.extend_from_slice(b),
            TargetPiece::Param(pid) => {
                let (s, e) = captures[*pid as usize];
                out.extend_from_slice(&path[s..e]);
            }
        }
    }
    true
}

#[inline]
pub(crate) fn is_safe_path(path: &[u8]) -> bool {
    if path.is_empty() || path[0] != b'/' {
        return false;
    }
    if path.len() >= 2 && path[1] == b'/' {
        return false;
    }
    let mut seg_start = 1usize;
    for (i, &b) in path.iter().enumerate() {
        if b < 0x20 || b == 0x7F || b == b'\\' || b == b'#' {
            return false;
        }
        if i > 0 && b == b'/' {
            if &path[seg_start..i] == b".." {
                return false;
            }
            seg_start = i + 1;
        }
    }
    &path[seg_start..] != b".."
}

#[inline]
pub(crate) fn is_safe_query(query: &[u8]) -> bool {
    !query.iter().any(|&b| b < 0x20 || b == 0x7F || b == b'#')
}
