//! Pure in-memory collocation clustering and candidate `allow-phrases` extraction for `--stats` and `tune`.

use std::collections::{BTreeMap, HashMap};

use super::{Diagnostic, rules::has_ascii_word_boundaries};

const CJK_BOUNDARY_STOPS: &[char] = &[
    '的', '了', '在', '是', '和', '与', '或', '为', '将', '把', '被', '一', '个', '道', '种', '项',
    '这', '那', '该', '此', '本', '对', '从', '到', '向', '以', '及', '等', '有', '无', '不', '很',
    '更', '最', '也', '都', '就', '才', '还', '会', '能', '可', '要', '需', '应', '须', '请', '让',
    '给', '用', '做', '来', '去', '中', '上', '下', '内', '外', '里', '前', '后',
];

const ASCII_BOUNDARY_STOPS: &[&str] = &[
    "a", "an", "the", "of", "to", "in", "on", "at", "for", "by", "with", "from", "into", "onto",
    "as", "is", "are", "was", "were", "be", "been", "and", "or", "but", "not", "that", "this",
    "these", "those", "it", "its", "we", "you", "they", "my", "our", "your", "their",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseCandidate {
    pub phrase: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterItem {
    pub phrase: String,
    pub count: usize,
    pub sample_indices: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseImpact {
    pub suppressed_indices: Vec<usize>,
    pub remaining_indices: Vec<usize>,
}

/// Clusters hits of a single rule by their most informative compact surrounding phrase.
#[must_use]
pub fn cluster_rule_hits(hits: &[&Diagnostic]) -> Vec<ClusterItem> {
    if hits.is_empty() {
        return Vec::new();
    }

    // Extract all candidate phrases per hit, then count repo-wide frequency across hits.
    let per_hit_candidates: Vec<Vec<String>> = hits
        .iter()
        .map(|d| extract_candidate_phrases(&d.line_text, d.col, &d.snippet))
        .collect();

    let mut phrase_freq: HashMap<String, usize> = HashMap::new();
    for cands in &per_hit_candidates {
        let mut seen = std::collections::HashSet::new();
        for cand in cands {
            if seen.insert(cand) {
                *phrase_freq.entry(cand.clone()).or_insert(0) += 1;
            }
        }
    }

    // Prune non-closed substrings: if a shorter phrase `s` is contained in a longer phrase `l`
    // with the exact same frequency (`freq(s) == freq(l)`), `s` is a truncated fragment
    // and should be discarded in favor of the complete compound phrase `l`.
    let closed_phrases = prune_non_closed_phrases(&phrase_freq);

    // Assign each hit to its highest-frequency closed candidate (tie-break by longer complete
    // phrase among equal frequency so multi-hit collocations preserve complete compound words).
    let mut buckets: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, cands) in per_hit_candidates.iter().enumerate() {
        let best = cands
            .iter()
            .filter(|c| closed_phrases.contains_key(*c))
            .max_by(|a, b| {
                let fa = closed_phrases.get(*a).copied().unwrap_or(0);
                let fb = closed_phrases.get(*b).copied().unwrap_or(0);
                fa.cmp(&fb)
                    .then_with(|| a.chars().count().cmp(&b.chars().count()))
                    .then_with(|| b.cmp(a))
            })
            .cloned()
            .unwrap_or_else(|| hits[idx].snippet.clone());
        buckets.entry(best).or_default().push(idx);
    }

    let mut items: Vec<ClusterItem> = buckets
        .into_iter()
        .map(|(phrase, sample_indices)| ClusterItem {
            count: sample_indices.len(),
            phrase,
            sample_indices,
        })
        .collect();

    items.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.phrase.chars().count().cmp(&a.phrase.chars().count()))
            .then_with(|| a.phrase.cmp(&b.phrase))
    });
    items
}

/// Generates ranked candidate `allow-phrases` (strictly covering `snippet`) across all hits of a rule.
#[must_use]
pub fn rank_allow_phrase_candidates(
    hits: &[&Diagnostic],
    max_items: usize,
) -> Vec<PhraseCandidate> {
    let mut freq: HashMap<String, usize> = HashMap::new();
    for diag in hits {
        let mut seen = std::collections::HashSet::new();
        for cand in extract_candidate_phrases(&diag.line_text, diag.col, &diag.snippet) {
            if cand != diag.snippet && seen.insert(cand.clone()) {
                *freq.entry(cand).or_insert(0) += 1;
            }
        }
    }

    let closed = prune_non_closed_phrases(&freq);
    let mut ranked: Vec<PhraseCandidate> = closed
        .into_iter()
        .map(|(phrase, count)| PhraseCandidate { phrase, count })
        .collect();
    ranked.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.phrase.chars().count().cmp(&a.phrase.chars().count()))
            .then_with(|| a.phrase.cmp(&b.phrase))
    });
    ranked.truncate(max_items);
    ranked
}

fn prune_non_closed_phrases(freq: &HashMap<String, usize>) -> HashMap<String, usize> {
    let all: Vec<(&String, usize)> = freq.iter().map(|(k, &v)| (k, v)).collect();
    let mut kept = HashMap::with_capacity(all.len());
    for &(cand, count) in &all {
        let dominated = all.iter().any(|&(other, other_count)| {
            other.len() > cand.len() && other_count >= count && other.contains(cand.as_str())
        });
        if !dominated {
            kept.insert(cand.clone(), count);
        }
    }
    kept
}

/// Previews which hits in `hits` would be suppressed if `phrase` were added to `allow-phrases`.
#[must_use]
pub fn preview_impact(hits: &[&Diagnostic], phrase: &str, case_sensitive: bool) -> PhraseImpact {
    let mut suppressed_indices = Vec::new();
    let mut remaining_indices = Vec::new();

    if phrase.is_empty() {
        remaining_indices.extend(0..hits.len());
        return PhraseImpact {
            suppressed_indices,
            remaining_indices,
        };
    }

    for (idx, diag) in hits.iter().enumerate() {
        if phrase_covers_hit(
            &diag.line_text,
            diag.col,
            &diag.snippet,
            phrase,
            case_sensitive,
        ) {
            suppressed_indices.push(idx);
        } else {
            remaining_indices.push(idx);
        }
    }

    PhraseImpact {
        suppressed_indices,
        remaining_indices,
    }
}

fn phrase_covers_hit(
    line_text: &str,
    col_1based: usize,
    snippet: &str,
    phrase: &str,
    case_sensitive: bool,
) -> bool {
    let chars: Vec<(usize, char)> = line_text.char_indices().collect();
    let start_char = col_1based.saturating_sub(1);
    let Some(&(hit_start, _)) = chars.get(start_char) else {
        return false;
    };
    let hit_end = (hit_start + snippet.len()).min(line_text.len());
    if !line_text.is_char_boundary(hit_end) {
        return false;
    }

    let phrase_is_ascii = phrase.is_ascii();
    let (haystack_owned, needle_owned);
    let (haystack, needle) = if case_sensitive || !phrase_is_ascii {
        (line_text, phrase)
    } else {
        haystack_owned = line_text.to_ascii_lowercase();
        needle_owned = phrase.to_ascii_lowercase();
        (haystack_owned.as_str(), needle_owned.as_str())
    };

    let mut search = 0;
    while let Some(pos) = haystack[search..].find(needle) {
        let m_start = search + pos;
        let m_end = m_start + needle.len();
        if m_start <= hit_start
            && hit_end <= m_end
            && (!phrase_is_ascii || has_ascii_word_boundaries(haystack, m_start, m_end))
        {
            return true;
        }
        search = m_start + 1;
        while search < haystack.len() && !haystack.is_char_boundary(search) {
            search += 1;
        }
    }
    false
}

/// Extracts compact, stop-word-trimmed candidate superstrings around a hit at `(col_1based, snippet)`.
pub(crate) fn extract_candidate_phrases(
    line_text: &str,
    col_1based: usize,
    snippet: &str,
) -> Vec<String> {
    let chars: Vec<(usize, char)> = line_text.char_indices().collect();
    if chars.is_empty() || snippet.is_empty() {
        return Vec::new();
    }

    let hit_start_idx = col_1based.saturating_sub(1);
    if hit_start_idx >= chars.len() {
        return Vec::new();
    }
    let snippet_char_len = snippet.chars().count();
    let hit_end_idx = (hit_start_idx + snippet_char_len).min(chars.len());

    // Bound clause window at punctuation / hard boundaries.
    let mut clause_start = hit_start_idx;
    while clause_start > 0 && !is_hard_clause_boundary(chars[clause_start - 1].1) {
        clause_start -= 1;
    }
    let mut clause_end = hit_end_idx;
    while clause_end < chars.len() && !is_hard_clause_boundary(chars[clause_end].1) {
        clause_end += 1;
    }

    let mut out = Vec::new();

    if snippet.is_ascii() {
        // ASCII/English mode: expand by whole words (up to 2 words left/right).
        let left_words = collect_left_ascii_words(&chars, clause_start, hit_start_idx, 2);
        let right_words = collect_right_ascii_words(&chars, hit_end_idx, clause_end, 2);

        for &l_idx in &left_words {
            push_trimmed_ascii(line_text, &chars, l_idx, hit_end_idx, snippet, &mut out);
        }
        for &r_idx in &right_words {
            push_trimmed_ascii(line_text, &chars, hit_start_idx, r_idx, snippet, &mut out);
        }
        if let (Some(&l1), Some(&r1)) = (left_words.first(), right_words.first()) {
            push_trimmed_ascii(line_text, &chars, l1, r1, snippet, &mut out);
        }
    } else {
        // CJK mode: expand 1..=3 chars left and/or right inside clause, trimming edge stop chars.
        let max_left = (hit_start_idx - clause_start).min(3);
        let max_right = (clause_end - hit_end_idx).min(3);

        for l in 1..=max_left {
            push_trimmed_cjk(
                line_text,
                &chars,
                hit_start_idx - l,
                hit_end_idx,
                snippet,
                &mut out,
            );
        }
        for r in 1..=max_right {
            push_trimmed_cjk(
                line_text,
                &chars,
                hit_start_idx,
                hit_end_idx + r,
                snippet,
                &mut out,
            );
        }
        if max_left >= 1 && max_right >= 1 {
            push_trimmed_cjk(
                line_text,
                &chars,
                hit_start_idx - 1,
                hit_end_idx + 1,
                snippet,
                &mut out,
            );
        }
        if max_left >= 2 && max_right >= 2 {
            push_trimmed_cjk(
                line_text,
                &chars,
                hit_start_idx - 2,
                hit_end_idx + 2,
                snippet,
                &mut out,
            );
        }
    }

    out
}

fn push_trimmed_cjk(
    line_text: &str,
    chars: &[(usize, char)],
    mut start: usize,
    mut end: usize,
    snippet: &str,
    out: &mut Vec<String>,
) {
    while start < end && is_cjk_edge_trim(chars[start].1) {
        start += 1;
    }
    while end > start && is_cjk_edge_trim(chars[end - 1].1) {
        end -= 1;
    }
    if start >= end {
        return;
    }
    let slice = slice_chars(line_text, chars, start, end);
    if slice.contains(snippet) && slice != snippet && !out.iter().any(|existing| existing == slice)
    {
        out.push(slice.to_string());
    }
}

fn push_trimmed_ascii(
    line_text: &str,
    chars: &[(usize, char)],
    start: usize,
    end: usize,
    snippet: &str,
    out: &mut Vec<String>,
) {
    if start >= end {
        return;
    }
    let raw = slice_chars(line_text, chars, start, end).trim();
    let trimmed = trim_ascii_stop_edges(raw, snippet);
    if trimmed.len() > snippet.len()
        && trimmed
            .to_ascii_lowercase()
            .contains(&snippet.to_ascii_lowercase())
        && !out.iter().any(|existing| existing == trimmed)
    {
        out.push(trimmed.to_string());
    }
}

fn trim_ascii_stop_edges<'a>(mut s: &'a str, snippet: &str) -> &'a str {
    let snippet_lower = snippet.to_ascii_lowercase();
    loop {
        let mut changed = false;
        if let Some((first, rest)) = s.split_once(char::is_whitespace) {
            let clean = first.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if ASCII_BOUNDARY_STOPS.contains(&clean.to_ascii_lowercase().as_str())
                && rest
                    .trim_start()
                    .to_ascii_lowercase()
                    .contains(&snippet_lower)
            {
                s = rest.trim_start();
                changed = true;
            }
        }
        if let Some((rest, last)) = s.rsplit_once(char::is_whitespace) {
            let clean = last.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if ASCII_BOUNDARY_STOPS.contains(&clean.to_ascii_lowercase().as_str())
                && rest
                    .trim_end()
                    .to_ascii_lowercase()
                    .contains(&snippet_lower)
            {
                s = rest.trim_end();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    s
}

fn collect_left_ascii_words(
    chars: &[(usize, char)],
    clause_start: usize,
    hit_start: usize,
    max_words: usize,
) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut i = hit_start;
    while starts.len() < max_words && i > clause_start {
        while i > clause_start && chars[i - 1].1.is_whitespace() {
            i -= 1;
        }
        if i <= clause_start {
            break;
        }
        let word_end = i;
        while i > clause_start && !chars[i - 1].1.is_whitespace() {
            i -= 1;
        }
        if i < word_end {
            starts.push(i);
        }
    }
    starts
}

fn collect_right_ascii_words(
    chars: &[(usize, char)],
    hit_end: usize,
    clause_end: usize,
    max_words: usize,
) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut i = hit_end;
    while ends.len() < max_words && i < clause_end {
        while i < clause_end && chars[i].1.is_whitespace() {
            i += 1;
        }
        if i >= clause_end {
            break;
        }
        let word_start = i;
        while i < clause_end && !chars[i].1.is_whitespace() {
            i += 1;
        }
        if i > word_start {
            ends.push(i);
        }
    }
    ends
}

fn slice_chars<'a>(line: &'a str, chars: &[(usize, char)], start: usize, end: usize) -> &'a str {
    let byte_start = chars[start].0;
    let byte_end = if end < chars.len() {
        chars[end].0
    } else {
        line.len()
    };
    &line[byte_start..byte_end]
}

fn is_cjk_edge_trim(ch: char) -> bool {
    ch.is_whitespace() || CJK_BOUNDARY_STOPS.contains(&ch)
}

fn is_hard_clause_boundary(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '（'
            | '）'
            | '【'
            | '】'
            | '「'
            | '」'
            | '“'
            | '”'
            | '《'
            | '》'
            | ','
            | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '"'
            | '\''
            | '`'
            | '|'
    )
}
