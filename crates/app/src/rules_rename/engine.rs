//! Runs a stack of rules over the names: each rule on every checked item, in order.

use std::collections::HashSet;

use openexplorer_i18n::tr;
use rand::rngs::SmallRng;
use rand::{RngExt, SeedableRng};
use regex::{NoExpand, Regex, RegexBuilder};

use super::helpers::*;
use super::*;
use crate::model::{Entry, Location, shown};
use crate::{rules_meta, rules_script};

/// Evaluates all enabled rules in `rules` across `items`, returning `(new_name, error)` per item.
pub fn evaluate_rules(rules: &[Rule], items: &[Entry], checked: &[bool], loc: &Location) -> Vec<(String, Option<String>)> {
    let mut names: Vec<String> = items.iter().map(|e| shown(&e.name)).collect();
    let mut errors: Vec<Option<String>> = vec![None; items.len()];

    for rule in rules {
        if !rule.enabled {
            continue;
        }
        apply_rule_batch(&rule.config, items, checked, loc, &mut names, &mut errors);
    }

    names.into_iter().zip(errors).collect()
}

/// Evaluates rules step-by-step on a single sample name (used in the Analyze modal).
pub fn analyze_sample(rules: &[Rule], sample: &str, entry: &Entry, loc: &Location) -> Vec<(String, String, Option<String>)> {
    let mut cur = sample.to_string();
    let mut steps = Vec::with_capacity(rules.len());
    let single_entry = Entry { name: sample.to_string(), ..entry.clone() };
    let items = [single_entry];
    let checked = [true];
    for rule in rules {
        if !rule.enabled {
            steps.push((rule.config.kind().label().to_string(), cur.clone(), None));
            continue;
        }
        let mut names = vec![cur];
        let mut errs = vec![None];
        apply_rule_batch(&rule.config, &items, &checked, loc, &mut names, &mut errs);
        cur = names.pop().unwrap();
        let err = errs.pop().unwrap();
        steps.push((rule.config.kind().label().to_string(), cur.clone(), err));
    }
    steps
}

fn split_stem_ext(name: &str, is_dir: bool, skip_ext: bool) -> (String, String) {
    if !skip_ext || is_dir {
        return (name.to_string(), String::new());
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        // A leading dot (".hidden") is all extension, as ReNamer treats it.
        Some(0) => (String::new(), name.to_string()),
        _ => (name.to_string(), String::new()),
    }
}

fn apply_rule_batch(
    cfg: &RuleConfig,
    items: &[Entry],
    checked: &[bool],
    loc: &Location,
    names: &mut [String],
    errors: &mut [Option<String>],
) {
    match cfg {
        RuleConfig::Serialize {
            start,
            repeat,
            step,
            reset_every_on,
            reset_every,
            reset_folder_change,
            reset_name_change,
            pad_zeros,
            pad_length,
            num_system,
            custom_symbols,
            where_mode,
            position,
            skip_ext,
        } => {
            let mut index = *start;
            let mut since_reset = 0u64;
            let mut since_step = 0u64;
            let mut prev_folder: Option<PathBuf> = None;
            let mut prev_name: Option<String> = None;
            let rep = (*repeat).max(1) as u64;
            let reset_n = (*reset_every).max(1) as u64;

            for (i, item) in items.iter().enumerate() {
                if !checked.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let cur_folder = loc.local_path(item).and_then(|p| p.parent().map(|d| d.to_path_buf()));
                let (stem, ext) = split_stem_ext(&names[i], item.is_dir, *skip_ext);
                // ReNamer compares the whole name when the extension is not skipped.
                let compare_name = if *skip_ext { stem.clone() } else { names[i].clone() };

                if *reset_folder_change && prev_folder.as_ref().is_some_and(|pf| Some(pf) != cur_folder.as_ref()) {
                    index = *start;
                    since_reset = 0;
                    since_step = 0;
                }
                if *reset_name_change && prev_name.as_ref().is_some_and(|pn| pn != &compare_name) {
                    index = *start;
                    since_reset = 0;
                    since_step = 0;
                }
                prev_folder = cur_folder;
                prev_name = Some(compare_name);

                let mut formatted = format_num_system(index, *num_system, custom_symbols);
                if *pad_zeros && formatted.chars().count() < *pad_length {
                    let zeros = "0".repeat(pad_length.saturating_sub(formatted.chars().count()));
                    formatted = format!("{zeros}{formatted}");
                }
                let next_base = insert_into(&stem, &formatted, *where_mode, *position, false, "", "");
                names[i] = format!("{next_base}{ext}");

                // The index advances once every `repeat` processed files, and "reset every" counts
                // processed files (not advances), resetting to the initial value.
                since_step += 1;
                if since_step >= rep {
                    since_step = 0;
                    index += *step;
                }
                if *reset_every_on {
                    since_reset += 1;
                    if since_reset >= reset_n {
                        since_reset = 0;
                        index = *start;
                        since_step = 0;
                    }
                }
            }
        }
        RuleConfig::Random { length, unique, digits, letters, custom, custom_chars, where_mode, position, skip_ext, seed } => {
            let mut pool: Vec<char> = Vec::new();
            if *digits {
                pool.extend('0'..='9');
            }
            if *letters {
                pool.extend('a'..='z');
            }
            if *custom {
                pool.extend(custom_chars.chars());
            }
            if pool.is_empty() {
                pool.extend('0'..='9');
            }
            let len = (*length).clamp(1, 64);
            let mut rng = SmallRng::seed_from_u64(*seed);
            let mut used: HashSet<String> = HashSet::new();

            for (i, item) in items.iter().enumerate() {
                if !checked.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let mut token = String::with_capacity(len);
                for _attempt in 0..64 {
                    token.clear();
                    for _ in 0..len {
                        let idx = rng.random_range(0..pool.len());
                        token.push(pool[idx]);
                    }
                    if !*unique || used.insert(token.clone()) {
                        break;
                    }
                }
                let (stem, ext) = split_stem_ext(&names[i], item.is_dir, *skip_ext);
                let next_base = insert_into(&stem, &token, *where_mode, *position, false, "", "");
                names[i] = format!("{next_base}{ext}");
            }
        }
        RuleConfig::UserInput { lines, mode, skip_ext, trim_lines, skip_empty } => {
            let mut list: Vec<String> = lines
                .lines()
                .map(|l| if *trim_lines { l.trim().to_string() } else { l.to_string() })
                .filter(|l| !*skip_empty || !l.is_empty())
                .collect();
            let mut line_idx = 0usize;
            for (i, item) in items.iter().enumerate() {
                if !checked.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let Some(val) = list.get(line_idx).cloned() else { break };
                line_idx += 1;
                if val.is_empty() && *mode == UserInputMode::Replace {
                    continue;
                }
                let (stem, ext) = split_stem_ext(&names[i], item.is_dir, *skip_ext);
                let next_base = match mode {
                    UserInputMode::Before => format!("{val}{stem}"),
                    UserInputMode::After => format!("{stem}{val}"),
                    UserInputMode::Replace => val,
                };
                names[i] = format!("{next_base}{ext}");
            }
            let _ = &mut list;
        }
        RuleConfig::Mapping { entries, allow_reuse, partial_match, inverse, case_sensitive, skip_ext } => {
            // Each row as (what to find, what to put, the regex of a partial match ignoring case).
            let rows: Vec<(&str, &str, Option<Regex>)> = entries
                .iter()
                .map(|(a, b)| {
                    let (src, dst) = if *inverse { (b.as_str(), a.as_str()) } else { (a.as_str(), b.as_str()) };
                    let any_case = *partial_match && !*case_sensitive && !src.is_empty();
                    (src, dst, any_case.then(|| RegexBuilder::new(&regex::escape(src)).case_insensitive(true).build().ok()).flatten())
                })
                .collect();
            let mut used: HashSet<usize> = HashSet::new();
            for (i, item) in items.iter().enumerate() {
                if !checked.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let (stem, ext) = split_stem_ext(&names[i], item.is_dir, *skip_ext);
                for (row_idx, (src, dst, any_case)) in rows.iter().enumerate() {
                    let (src, dst) = (*src, *dst);
                    if src.is_empty() || (!*allow_reuse && used.contains(&row_idx)) {
                        continue;
                    }
                    let matched = if *partial_match {
                        let hit = if *case_sensitive {
                            stem.contains(src)
                        } else {
                            any_case.as_ref().is_some_and(|r| r.is_match(&stem))
                        };
                        hit.then(|| dst.to_string())
                    } else if *case_sensitive {
                        (stem == src).then(|| dst.to_string())
                    } else {
                        // Every letter's case, not only the ASCII ones: `ÉCOLE` is `école`.
                        (stem.to_lowercase() == src.to_lowercase()).then(|| dst.to_string())
                    };
                    if let Some(next_base) = matched {
                        used.insert(row_idx);
                        names[i] = format!("{next_base}{ext}");
                        break;
                    }
                }
            }
        }
        RuleConfig::PascalScript { code } => match rules_script::compile(code) {
            Ok(compiled) => {
                // A script that ran to its step limit on an item would on the next ones too,
                // each taking milliseconds: 1,000 items froze the window for seconds. The rest
                // of the batch takes the same error without running.
                let mut endless: Option<String> = None;
                for (i, item) in items.iter().enumerate() {
                    if !checked.get(i).copied().unwrap_or(true) {
                        continue;
                    }
                    let result = match &endless {
                        Some(why) => Err(why.clone()),
                        None => rules_script::run(&compiled, &names[i], i, item, loc).map_err(|failed| {
                            if failed.endless {
                                endless = Some(failed.why.clone());
                            }
                            failed.why
                        }),
                    };
                    match result {
                        Ok(next) => names[i] = next,
                        Err(e) => {
                            if errors[i].is_none() {
                                errors[i] = Some(e);
                            }
                        }
                    }
                }
            }
            Err(e) => {
                for (i, _) in items.iter().enumerate() {
                    if checked.get(i).copied().unwrap_or(true) && errors[i].is_none() {
                        errors[i] = Some(e.clone());
                    }
                }
            }
        },
        // Per-item rules:
        other => {
            let prepared = Prepared::of(other);
            for (i, item) in items.iter().enumerate() {
                if !checked.get(i).copied().unwrap_or(true) {
                    continue;
                }
                match apply_single_rule(other, &prepared, &names[i], item, loc) {
                    Ok(next) => names[i] = next,
                    Err(e) => {
                        if errors[i].is_none() {
                            errors[i] = Some(e);
                        }
                    }
                }
            }
        }
    }
}

/// What a rule works out once for the whole batch rather than again for each item: compiling a
/// regex costs far more than running it on a name.
enum Prepared<'a> {
    Nothing,
    /// Remove and Replace: the text they look for.
    Find(Result<Regex, String>),
    /// Remove whose text holds a meta tag (its editor has the button for one): each item
    /// fills it in, so each has its own text to look for.
    FindEach,
    /// Case: each fragment kept as typed, with the regex that finds it.
    Fragments(Vec<(Regex, &'a str)>),
    /// Rearrange by delimiters: `None` with no delimiter to split at.
    Delimiters(Option<Regex>),
    /// Reformat Date: `None` with a format left empty.
    Date(Result<Option<Box<DatePlan<'a>>>, String>),
    /// Regular Expressions: `None` when the pattern holds a meta tag, which each item fills in.
    Pattern(Option<Result<Regex, String>>),
    /// Translit: the alphabet's pairs, read from its text.
    Alphabet(Vec<(String, String)>),
}

impl<'a> Prepared<'a> {
    fn of(cfg: &'a RuleConfig) -> Self {
        match cfg {
            RuleConfig::Remove { text, .. } if rules_meta::has_tags(text) => Self::FindEach,
            RuleConfig::Remove { text: find, case_sensitive, whole_words, wildcards, .. } | RuleConfig::Replace { find, case_sensitive, whole_words, wildcards, .. }
                if !find.is_empty() =>
            {
                Self::Find(find_regex(find, *case_sensitive, *whole_words, *wildcards))
            }
            RuleConfig::Case { force_fragments: true, fragments, .. } => Self::Fragments(
                fragments
                    .split(',')
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                    .filter_map(|f| Regex::new(&format!(r"(?i)\b{}\b", regex::escape(f))).ok().map(|re| (re, f)))
                    .collect(),
            ),
            RuleConfig::Rearrange { split_mode: RearrangeSplit::Delimiters, delimiters, .. } => Self::Delimiters(delimiters_regex(delimiters)),
            RuleConfig::ReformatDate { find_fmt, replace_fmt, custom_short_months, short_months, custom_long_months, long_months, .. } => {
                let short = month_names(*custom_short_months, short_months, EN_SHORT_MONTHS);
                let long = month_names(*custom_long_months, long_months, EN_LONG_MONTHS);
                Self::Date(DatePlan::new(find_fmt, replace_fmt, short, long).map(|plan| plan.map(Box::new)))
            }
            RuleConfig::Regex { pattern, case_sensitive, .. } if !pattern.is_empty() => Self::Pattern((!rules_meta::has_tags(pattern)).then(|| pattern_regex(pattern, *case_sensitive))),
            RuleConfig::Translit { alphabet, direction, .. } => Self::Alphabet(parse_translit_alphabet(alphabet, *direction)),
            _ => Self::Nothing,
        }
    }
}

fn pattern_regex(pattern: &str, case_sensitive: bool) -> Result<Regex, String> {
    RegexBuilder::new(pattern).case_insensitive(!case_sensitive).build().map_err(|e| tr!("rules_rename.invalid_regex_error", error = e))
}

fn apply_single_rule(cfg: &RuleConfig, prepared: &Prepared, current: &str, item: &Entry, loc: &Location) -> Result<String, String> {
    match cfg {
        RuleConfig::Insert { text, where_mode, position, rtl, after_text, before_text, skip_ext } => {
            if *where_mode == InsertWhere::Position && *position == 0 {
                return Ok(current.to_string());
            }
            let expanded = rules_meta::expand_tags(text, item, loc);
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let next_base = insert_into(&stem, &expanded, *where_mode, *position, *rtl, after_text, before_text);
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Delete {
            from_mode,
            from_pos,
            from_delim,
            until_mode,
            until_count,
            until_delim,
            delete_current,
            skip_ext,
            rtl,
            keep_delimiters,
        } => {
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            if *delete_current {
                return Ok(ext);
            }
            if *from_mode == DeleteFrom::Position && *from_pos == 0 {
                return Ok(current.to_string());
            }
            let chars: Vec<char> = stem.chars().collect();
            let len = chars.len();
            if len == 0 {
                return Ok(current.to_string());
            }

            let start_char = match from_mode {
                DeleteFrom::Position => {
                    let p = (*from_pos).max(1) - 1;
                    if *rtl { len.saturating_sub(p) } else { p.min(len) }
                }
                DeleteFrom::Delimiter => {
                    if from_delim.is_empty() {
                        return Ok(current.to_string());
                    }
                    let byte_idx = if *rtl { stem.rfind(from_delim) } else { stem.find(from_delim) };
                    let Some(bi) = byte_idx else { return Ok(current.to_string()) };
                    let c_idx = stem[..bi].chars().count();
                    if *keep_delimiters {
                        c_idx + from_delim.chars().count()
                    } else {
                        c_idx
                    }
                }
            };

            let end_char = match until_mode {
                DeleteUntil::UntilEnd => {
                    if *rtl && *from_mode == DeleteFrom::Position {
                        0
                    } else {
                        len
                    }
                }
                DeleteUntil::Count => {
                    if *rtl && *from_mode == DeleteFrom::Position {
                        start_char.saturating_sub(*until_count)
                    } else {
                        (start_char + *until_count).min(len)
                    }
                }
                DeleteUntil::Delimiter => {
                    if until_delim.is_empty() {
                        return Ok(current.to_string());
                    }
                    let search_from_char = if *rtl { 0 } else { start_char };
                    let byte_off: usize = chars[..search_from_char].iter().map(|c| c.len_utf8()).sum();
                    let found_byte = if *rtl {
                        // `start_char` counts characters; slice at its byte offset.
                        let start_byte: usize = chars[..start_char.min(len)].iter().map(|c| c.len_utf8()).sum();
                        stem[..start_byte].rfind(until_delim)
                    } else {
                        stem[byte_off..].find(until_delim).map(|rel| byte_off + rel)
                    };
                    let Some(bi) = found_byte else { return Ok(current.to_string()) };
                    let c_idx = stem[..bi].chars().count();
                    if *keep_delimiters {
                        c_idx
                    } else {
                        c_idx + until_delim.chars().count()
                    }
                }
            };

            let (lo, hi) = if start_char <= end_char { (start_char, end_char) } else { (end_char, start_char) };
            let next_base: String = chars[..lo].iter().chain(&chars[hi..]).collect();
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Remove { text, occurrences, case_sensitive, whole_words, skip_ext, wildcards } => {
            let per_item;
            let re = match prepared {
                Prepared::Find(re) => re.as_ref().map_err(String::clone)?,
                Prepared::FindEach => {
                    per_item = find_regex(&rules_meta::expand_tags(text, item, loc), *case_sensitive, *whole_words, *wildcards)?;
                    &per_item
                }
                // Nothing prepared: there's no text to remove.
                _ => return Ok(current.to_string()),
            };
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let next_base = replace_occurrences(&stem, re, "", *occurrences, *wildcards);
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Replace { replace, occurrences, skip_ext, wildcards, .. } => {
            let Prepared::Find(re) = prepared else { return Ok(current.to_string()) };
            let rep = rules_meta::expand_tags(replace, item, loc);
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let next_base = replace_occurrences(&stem, re.as_ref().map_err(String::clone)?, &rep, *occurrences, *wildcards);
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Rearrange { split_mode, delimiters, new_pattern, skip_ext, rtl } => {
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let pat = rules_meta::expand_tags(new_pattern, item, loc);
            let by_delimiters = match prepared {
                Prepared::Delimiters(re) => re.as_ref(),
                _ => None,
            };
            let parts = split_for_rearrange(&stem, *split_mode, delimiters, by_delimiters, *rtl);
            let next_base = apply_rearrange_pattern(&stem, &parts, &pat);
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Extension { set_new, new_ext, append_original, detect_binary, remove_duplicates, dup_case_sensitive } => {
            // A folder has no extension, as for every other rule: a dot is part of its name.
            if item.is_dir {
                return Ok(current.to_string());
            }
            let mut out = current.to_string();
            if *remove_duplicates {
                out = strip_duplicate_extensions(&out, *dup_case_sensitive);
            }
            // Through the tags, which read each file once: the preview runs again at every change.
            if *detect_binary
                && let Some(detected_ext) = rules_meta::resolve_tag("BinarySign_Extension", item, loc).filter(|ext| !ext.is_empty() && ext != rules_meta::PENDING)
            {
                let stem = match out.rfind('.') {
                    Some(i) if i > 0 => &out[..i],
                    _ => out.as_str(),
                };
                out = format!("{stem}.{detected_ext}");
            } else if *set_new {
                let ext_clean = new_ext.trim();
                if *append_original {
                    out = if ext_clean.is_empty() { out } else { format!("{out}.{ext_clean}") };
                } else {
                    let stem = match out.rfind('.') {
                        Some(i) if i > 0 => &out[..i],
                        _ => out.as_str(),
                    };
                    out = if ext_clean.is_empty() { stem.to_string() } else { format!("{stem}.{ext_clean}") };
                }
            }
            Ok(out)
        }
        RuleConfig::Strip {
            english,
            english_chars,
            digits,
            digits_chars,
            symbols,
            symbols_chars,
            brackets,
            brackets_chars,
            custom,
            custom_chars,
            unicode_range,
            unicode_range_str,
            where_mode,
            invert,
            case_sensitive,
            skip_ext,
        } => {
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let mut chars_set: HashSet<char> = HashSet::new();
            let add_chars = |set: &mut HashSet<char>, s: &str| {
                for ch in s.chars() {
                    if *case_sensitive {
                        set.insert(ch);
                    } else {
                        for lc in ch.to_lowercase() {
                            set.insert(lc);
                        }
                    }
                }
            };
            if *english {
                add_chars(&mut chars_set, english_chars);
            }
            if *digits {
                add_chars(&mut chars_set, digits_chars);
            }
            if *symbols {
                add_chars(&mut chars_set, symbols_chars);
            }
            if *brackets {
                add_chars(&mut chars_set, brackets_chars);
            }
            if *custom {
                add_chars(&mut chars_set, custom_chars);
            }
            let range_bounds = if *unicode_range { parse_hex_range(unicode_range_str) } else { None };

            let is_selected = |ch: char| -> bool {
                let in_set = if *case_sensitive {
                    chars_set.contains(&ch)
                } else {
                    ch.to_lowercase().any(|lc| chars_set.contains(&lc))
                };
                let in_range = range_bounds.is_some_and(|(lo, hi)| (ch as u32) >= lo && (ch as u32) <= hi);
                let hit = in_set || in_range;
                if *invert { !hit } else { hit }
            };

            let next_base: String = match where_mode {
                StripWhere::Everywhere => stem.chars().filter(|&c| !is_selected(c)).collect(),
                StripWhere::Everything => String::new(),
                StripWhere::Main => stem.chars().skip_while(|&c| is_selected(c)).collect(),
                StripWhere::Right => {
                    let mut v: Vec<char> = stem.chars().collect();
                    while v.last().is_some_and(|&c| is_selected(c)) {
                        v.pop();
                    }
                    v.into_iter().collect()
                }
            };
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Case { mode, preserve_case, skip_ext, ext_lower, ext_upper, .. } => {
            let (stem, mut ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let mut next_base = apply_case(&stem, *mode, *preserve_case);
            if let Prepared::Fragments(kept) = prepared {
                for (re, frag) in kept {
                    next_base = re.replace_all(&next_base, NoExpand(frag)).into_owned();
                }
            }
            if *ext_lower || *ext_upper {
                // The extension's own case holds whether or not the rest of the rule skips it.
                if ext.is_empty() {
                    (next_base, ext) = split_stem_ext(&next_base, item.is_dir, true);
                }
                ext = if *ext_lower { ext.to_lowercase() } else { ext.to_uppercase() };
            }
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Padding { pad_numbers, pad_numbers_len, strip_zeros, pad_text, pad_text_len, pad_text_chars, pad_text_side, skip_ext } => {
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let mut out = stem;
            if *strip_zeros {
                out = RE_LEADING_ZEROS.replace_all(&out, "$1").into_owned();
            }
            if *pad_numbers && *pad_numbers_len > 0 {
                let w = *pad_numbers_len;
                out = RE_DIGITS
                    .replace_all(&out, |caps: &regex::Captures| {
                        let d = &caps[0];
                        if d.len() < w {
                            format!("{}{d}", "0".repeat(w - d.len()))
                        } else {
                            d.to_string()
                        }
                    })
                    .into_owned();
            }
            if *pad_text && *pad_text_len > out.chars().count() {
                let pad_unit = if pad_text_chars.is_empty() { " " } else { pad_text_chars.as_str() };
                let need = pad_text_len - out.chars().count();
                let mut pad_str = String::new();
                while pad_str.chars().count() < need {
                    pad_str.push_str(pad_unit);
                }
                let pad_exact: String = pad_str.chars().take(need).collect();
                out = match pad_text_side {
                    Side::Left => format!("{pad_exact}{out}"),
                    Side::Right => format!("{out}{pad_exact}"),
                };
            }
            Ok(format!("{out}{ext}"))
        }
        RuleConfig::CleanUp {
            strip_parens,
            strip_brackets,
            strip_braces,
            replace_dot,
            replace_comma,
            replace_underscore,
            replace_plus,
            replace_dash,
            replace_pct20,
            skip_versions,
            fix_spaces,
            normalize_unicode_spaces,
            strip_emoji,
            strip_accents,
            space_before_camel,
            prepare_sharepoint,
            skip_ext,
        } => {
            let (mut s, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            if *strip_parens {
                s = RE_IN_PARENS.replace_all(&s, "").into_owned();
            }
            if *strip_brackets {
                s = RE_IN_BRACKETS.replace_all(&s, "").into_owned();
            }
            if *strip_braces {
                s = RE_IN_BRACES.replace_all(&s, "").into_owned();
            }
            if *replace_pct20 {
                // `%20` has no letters: there's no case to ignore.
                s = s.replace("%20", " ");
            }
            if *replace_dot {
                if *skip_versions {
                    // A dot between two digits stays: it's a version (`1.2.3`).
                    let mut out = String::with_capacity(s.len());
                    let chars: Vec<char> = s.chars().collect();
                    for (idx, &ch) in chars.iter().enumerate() {
                        if ch == '.' && idx > 0 && idx + 1 < chars.len() && chars[idx - 1].is_ascii_digit() && chars[idx + 1].is_ascii_digit() {
                            out.push('.');
                        } else if ch == '.' {
                            out.push(' ');
                        } else {
                            out.push(ch);
                        }
                    }
                    s = out;
                } else {
                    s = s.replace('.', " ");
                }
            }
            if *replace_comma {
                s = s.replace(',', " ");
            }
            if *replace_underscore {
                s = s.replace('_', " ");
            }
            if *replace_plus {
                s = s.replace('+', " ");
            }
            if *replace_dash {
                s = s.replace('-', " ");
            }
            if *normalize_unicode_spaces {
                s = s
                    .chars()
                    .map(|c| if c.is_whitespace() { ' ' } else { c })
                    .collect();
            }
            if *strip_emoji {
                s = s
                    .chars()
                    .filter(|&c| {
                        let u = c as u32;
                        !((0x1F300..=0x1FAFF).contains(&u) || (0x2600..=0x27BF).contains(&u) || u == 0xFE0F)
                    })
                    .collect();
            }
            if *strip_accents {
                s = strip_diacritics(&s);
            }
            if *space_before_camel {
                let mut out = String::with_capacity(s.len() + 8);
                let mut prev: Option<char> = None;
                for ch in s.chars() {
                    if let Some(p) = prev
                        && p.is_lowercase()
                        && ch.is_uppercase()
                    {
                        out.push(' ');
                    }
                    out.push(ch);
                    prev = Some(ch);
                }
                s = out;
            }
            if *fix_spaces {
                s = s.split_whitespace().collect::<Vec<_>>().join(" ");
            }
            let full = format!("{s}{ext}");
            if !*prepare_sharepoint {
                return Ok(full);
            }
            // The characters SharePoint refuses go from the extension too, as the box says
            // ("always includes the extension"): only this step, the rest left it alone.
            // Curly braces become parentheses, other reserved characters are dropped,
            // repeated dots collapse, and edges are trimmed.
            let mut cleaned = String::with_capacity(full.len());
            for c in full.chars() {
                let c = match c {
                    '{' => '(',
                    '}' => ')',
                    '~' | '"' | '#' | '%' | '&' | '*' | ':' | '<' | '>' | '?' | '/' | '\\' | '|' => continue,
                    _ => c,
                };
                if c == '.' && cleaned.ends_with('.') {
                    continue;
                }
                cleaned.push(c);
            }
            Ok(cleaned.trim_matches(['.', ' ']).to_string())
        }
        RuleConfig::Translit { auto_case, skip_ext, .. } => {
            let Prepared::Alphabet(pairs) = prepared else { return Ok(current.to_string()) };
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let mut out = stem;
            for (src, dst) in pairs {
                if src.is_empty() {
                    continue;
                }
                if *auto_case {
                    out = out.replace(src, dst);
                    let src_up = src.to_uppercase();
                    let dst_up = dst.to_uppercase();
                    if src_up != *src {
                        out = out.replace(&src_up, &dst_up);
                    }
                } else {
                    out = out.replace(src, dst);
                }
            }
            Ok(format!("{out}{ext}"))
        }
        RuleConfig::ReformatDate { whole_words, skip_ext, adjust_on, adjust_amount, adjust_unit, .. } => {
            let plan = match prepared {
                Prepared::Date(Ok(Some(plan))) => plan,
                Prepared::Date(Err(e)) => return Err(e.clone()),
                _ => return Ok(current.to_string()),
            };
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let adjust = adjust_on.then_some((*adjust_amount, *adjust_unit));
            let next_base = reformat_date_in_str(&stem, plan, *whole_words, adjust);
            Ok(format!("{next_base}{ext}"))
        }
        RuleConfig::Regex { pattern, replace, case_sensitive, skip_ext } => {
            let per_item;
            let re = match prepared {
                Prepared::Pattern(Some(re)) => re.as_ref().map_err(String::clone)?,
                Prepared::Pattern(None) => {
                    per_item = pattern_regex(&rules_meta::expand_tags(pattern, item, loc), *case_sensitive)?;
                    &per_item
                }
                // Nothing prepared: the pattern is empty.
                _ => return Ok(current.to_string()),
            };
            let expanded_rep = rules_meta::expand_tags(replace, item, loc);
            let (stem, ext) = split_stem_ext(current, item.is_dir, *skip_ext);
            let next_base = re
                .replace_all(&stem, |caps: &regex::Captures| expand_regex_replace(caps, &expanded_rep))
                .into_owned();
            Ok(format!("{next_base}{ext}"))
        }
        _ => Ok(current.to_string()),
    }
}
