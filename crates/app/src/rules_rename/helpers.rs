//! Text helpers the rules use: replacing, casing, numbering systems, transliteration, dates.

use std::sync::LazyLock;

use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, NaiveDateTime, Timelike};
use regex::{Regex, RegexBuilder};

use super::*;

// The regexes that never change, compiled once for the program.
pub(super) static RE_LEADING_ZEROS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b0+(\d+)\b").unwrap());
pub(super) static RE_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
pub(super) static RE_IN_PARENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^)]*\)").unwrap());
pub(super) static RE_IN_BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]").unwrap());
pub(super) static RE_IN_BRACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
/// `$1`, `$-1`, `$0` in a Rearrange pattern.
pub(super) static RE_PART_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$(-?\d+)").unwrap());

/// Expands regex replacement backreferences (`$0`, `$1`, `${name}`, `$$`, `$&`) without treating
/// a trailing underscore (as in `$1_$2`) as part of the capture group name.
pub(super) fn expand_regex_replace(caps: &regex::Captures, tpl: &str) -> String {
    let mut out = String::with_capacity(tpl.len());
    let mut i = 0;
    let bytes = tpl.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if next == b'&' {
                out.push_str(&caps[0]);
                i += 2;
                continue;
            }
            if next == b'{'
                && let Some(end) = tpl[i + 2..].find('}')
            {
                let key = &tpl[i + 2..i + 2 + end];
                if let Ok(idx) = key.parse::<usize>() {
                    if let Some(m) = caps.get(idx) {
                        out.push_str(m.as_str());
                    }
                } else if let Some(m) = caps.name(key) {
                    out.push_str(m.as_str());
                }
                i += 3 + end;
                continue;
            }
            if next.is_ascii_digit() {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() && j - (i + 1) < 2 {
                    j += 1;
                }
                // Prefer 2-digit index only if that capture group exists; otherwise 1 digit.
                let full: usize = tpl[i + 1..j].parse().unwrap_or(0);
                if j - (i + 1) == 2 && full >= caps.len() {
                    let one = (bytes[i + 1] - b'0') as usize;
                    if let Some(m) = caps.get(one) {
                        out.push_str(m.as_str());
                    }
                    i += 2;
                } else {
                    if let Some(m) = caps.get(full) {
                        out.push_str(m.as_str());
                    }
                    i = j;
                }
                continue;
            }
        }
        let ch = tpl[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(super) fn insert_into(stem: &str, text: &str, mode: InsertWhere, pos: usize, rtl: bool, after: &str, before: &str) -> String {
    if text.is_empty() && mode != InsertWhere::ReplaceCurrent {
        return stem.to_string();
    }
    match mode {
        InsertWhere::Prefix => format!("{text}{stem}"),
        InsertWhere::Suffix => format!("{stem}{text}"),
        InsertWhere::ReplaceCurrent => text.to_string(),
        InsertWhere::Position => {
            let chars: Vec<char> = stem.chars().collect();
            let p = pos.max(1) - 1;
            let idx = if rtl { chars.len().saturating_sub(p) } else { p.min(chars.len()) };
            let head: String = chars[..idx].iter().collect();
            let tail: String = chars[idx..].iter().collect();
            format!("{head}{text}{tail}")
        }
        InsertWhere::AfterText => {
            if after.is_empty() {
                return stem.to_string();
            }
            let hit = if rtl { stem.rfind(after) } else { stem.find(after) };
            match hit {
                Some(i) => format!("{}{text}{}", &stem[..i + after.len()], &stem[i + after.len()..]),
                None => stem.to_string(),
            }
        }
        InsertWhere::BeforeText => {
            if before.is_empty() {
                return stem.to_string();
            }
            let hit = if rtl { stem.rfind(before) } else { stem.find(before) };
            match hit {
                Some(i) => format!("{}{text}{}", &stem[..i], &stem[i..]),
                None => stem.to_string(),
            }
        }
    }
}

/// The regex that finds what Remove and Replace look for.
pub(super) fn find_regex(find: &str, case_sensitive: bool, whole_words: bool, wildcards: bool) -> Result<Regex, String> {
    let mut pat = if wildcards { wildcard_to_regex(find) } else { regex::escape(find) };
    if whole_words {
        pat = format!(r"\b(?:{pat})\b");
    }
    RegexBuilder::new(&pat).case_insensitive(!case_sensitive).build().map_err(|e| e.to_string())
}

pub(super) fn replace_occurrences(hay: &str, re: &Regex, replace: &str, occ: Occurrences, wildcards: bool) -> String {
    let expand = |caps: &regex::Captures| -> String {
        if wildcards {
            let mut out = replace.to_string();
            for g in (1..caps.len()).rev() {
                let val = caps.get(g).map(|m| m.as_str()).unwrap_or("");
                out = out.replace(&format!("${g}"), val);
            }
            out = out.replace("$0", &caps[0]).replace("$&", &caps[0]);
            out
        } else {
            replace.to_string()
        }
    };

    // A wildcard mask always replaces every occurrence; ReNamer ignores "which" here.
    if wildcards {
        return re.replace_all(hay, |c: &regex::Captures| expand(c)).into_owned();
    }
    match occ {
        Occurrences::All => re.replace_all(hay, |c: &regex::Captures| expand(c)).into_owned(),
        Occurrences::First => re.replace(hay, |c: &regex::Captures| expand(c)).into_owned(),
        Occurrences::Last => {
            let all: Vec<_> = re.captures_iter(hay).collect();
            let Some(last) = all.last() else { return hay.to_string() };
            let m = last.get(0).unwrap();
            let rep = expand(last);
            format!("{}{rep}{}", &hay[..m.start()], &hay[m.end()..])
        }
    }
}

pub(super) fn wildcard_to_regex(pat: &str) -> String {
    let mut out = String::with_capacity(pat.len() * 2);
    let chars: Vec<char> = pat.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '*' => out.push_str("(.*)"),
            '?' => out.push_str("(.)"),
            '[' => {
                if let Some(rel) = chars[i + 1..].iter().position(|&c| c == ']') {
                    let cls: String = chars[i..=i + 1 + rel].iter().collect();
                    out.push('(');
                    out.push_str(&cls);
                    out.push(')');
                    i += rel + 1;
                } else {
                    out.push_str(r"\[");
                }
            }
            c => out.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    out
}

/// The regex that splits a name at any of `delimiters` (`a|b|c`); `None` when there are none.
pub(super) fn delimiters_regex(delimiters: &str) -> Option<Regex> {
    let seps: Vec<String> = delimiters.split('|').filter(|s| !s.is_empty()).map(regex::escape).collect();
    if seps.is_empty() { None } else { Regex::new(&seps.join("|")).ok() }
}

/// `by_delimiters` is [`delimiters_regex`] of `delimiters`, used when `mode` splits by them.
pub(super) fn split_for_rearrange(stem: &str, mode: RearrangeSplit, delimiters: &str, by_delimiters: Option<&Regex>, rtl: bool) -> Vec<String> {
    let mut parts: Vec<String> = match mode {
        RearrangeSplit::ExactPattern => {
            if delimiters.is_empty() {
                vec![stem.to_string()]
            } else {
                stem.split(delimiters).map(str::to_string).collect()
            }
        }
        RearrangeSplit::Delimiters => match by_delimiters {
            Some(re) => re.split(stem).map(str::to_string).collect(),
            None => vec![stem.to_string()],
        },
        RearrangeSplit::Positions => {
            let mut cuts: Vec<usize> = delimiters
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|s| s.parse::<usize>().ok())
                .filter(|&p| p > 0)
                .collect();
            cuts.sort_unstable();
            cuts.dedup();
            let chars: Vec<char> = stem.chars().collect();
            let mut prev = 0usize;
            let mut out = Vec::new();
            for cut in cuts {
                let c = cut.min(chars.len());
                if c > prev {
                    out.push(chars[prev..c].iter().collect());
                    prev = c;
                }
            }
            if prev < chars.len() {
                out.push(chars[prev..].iter().collect());
            }
            out
        }
    };
    if rtl {
        parts.reverse();
    }
    parts
}

pub(super) fn apply_rearrange_pattern(orig: &str, parts: &[String], pattern: &str) -> String {
    RE_PART_REF.replace_all(pattern, |caps: &regex::Captures| {
        let idx: isize = caps[1].parse().unwrap_or(0);
        if idx == 0 {
            orig.to_string()
        } else if idx > 0 {
            parts.get((idx - 1) as usize).cloned().unwrap_or_default()
        } else {
            let from_end = (-idx) as usize;
            if from_end <= parts.len() {
                parts[parts.len() - from_end].clone()
            } else {
                String::new()
            }
        }
    })
    .into_owned()
}

pub(super) fn strip_duplicate_extensions(name: &str, case_sensitive: bool) -> String {
    let mut out = name.to_string();
    while let Some((base, ext)) = out.rsplit_once('.') {
        let Some((_, prev)) = base.rsplit_once('.') else { break };
        let same = if case_sensitive { prev == ext } else { prev.eq_ignore_ascii_case(ext) };
        if !same {
            break;
        }
        out = base.to_string();
    }
    out
}

pub(super) fn parse_hex_range(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once('-')?;
    let lo = u32::from_str_radix(a.trim(), 16).ok()?;
    let hi = u32::from_str_radix(b.trim(), 16).ok()?;
    Some((lo.min(hi), lo.max(hi)))
}

pub(super) fn apply_case(s: &str, mode: CaseMode, preserve_case: bool) -> String {
    match mode {
        CaseMode::None => s.to_string(),
        CaseMode::Lower => s.to_lowercase(),
        CaseMode::Upper => s.to_uppercase(),
        CaseMode::Invert => s
            .chars()
            .flat_map(|c| {
                if c.is_uppercase() {
                    c.to_lowercase().collect::<Vec<_>>()
                } else {
                    c.to_uppercase().collect::<Vec<_>>()
                }
            })
            .collect(),
        CaseMode::TitleCase => {
            let mut out = String::with_capacity(s.len());
            let mut start = true;
            for ch in s.chars() {
                if !ch.is_alphanumeric() {
                    start = true;
                    out.push(ch);
                } else if start {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                    start = false;
                } else if preserve_case {
                    out.push(ch);
                } else {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
            out
        }
        CaseMode::FirstLetter => {
            let mut out = String::with_capacity(s.len());
            let mut done = false;
            for ch in s.chars() {
                if !done && ch.is_alphabetic() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                    done = true;
                } else if preserve_case {
                    out.push(ch);
                } else {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
            out
        }
        CaseMode::Sentence => {
            if preserve_case {
                // With "preserve", ReNamer capitalizes after every separator like Title Case,
                // but leaves the rest of each word untouched.
                let mut out = String::with_capacity(s.len());
                let mut start = true;
                for ch in s.chars() {
                    if !ch.is_alphanumeric() {
                        start = true;
                        out.push(ch);
                    } else if start {
                        for uc in ch.to_uppercase() {
                            out.push(uc);
                        }
                        start = false;
                    } else {
                        out.push(ch);
                    }
                }
                return out;
            }
            let mut out = String::with_capacity(s.len());
            let mut cap_next = true;
            for ch in s.chars() {
                if matches!(ch, '.' | '!' | '?') {
                    cap_next = true;
                    out.push(ch);
                } else if cap_next && ch.is_alphabetic() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                    cap_next = false;
                } else {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
            out
        }
    }
}

pub(super) fn format_num_system(val: i64, sys: NumSystem, custom: &str) -> String {
    if val < 0 {
        // ReNamer renders negative values as an empty string for every system but decimal.
        if sys != NumSystem::Decimal {
            return String::new();
        }
    }
    match sys {
        NumSystem::None => String::new(),
        NumSystem::Decimal => val.to_string(),
        NumSystem::EnglishLetters => {
            const LETTERS: &[char] = &[
                'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p',
                'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z',
            ];
            to_symbolic(val, LETTERS)
        }
        NumSystem::Roman => to_roman(val.max(0) as u64),
        NumSystem::SimplifiedChinese => to_chinese(val.max(0) as u64),
        NumSystem::CustomAlphabetic => {
            let symbols: Vec<char> = custom.chars().collect();
            to_symbolic(val, &symbols)
        }
        NumSystem::CustomNumeric => {
            let symbols: Vec<char> = custom.chars().collect();
            to_positional(val, &symbols)
        }
        NumSystem::MusicNotes => to_music(val),
    }
}

/// Bijective, ordered by length then lexicographic: `a..z`, `ba..zz`, `baa...`. The leading
/// symbol is never the first one, so index 0 is empty and 27 is `ba` (not `aa`).
pub(super) fn to_symbolic(val: i64, symbols: &[char]) -> String {
    if val <= 0 || symbols.is_empty() {
        return String::new();
    }
    let m = symbols.len() as u64;
    if m == 1 {
        return std::iter::repeat_n(symbols[0], (val as usize).min(255)).collect();
    }
    let mut n = val as u64;
    if n <= m {
        return symbols[(n - 1) as usize].to_string();
    }
    n -= m;
    let lead = m - 1;
    let mut len: u32 = 2;
    loop {
        let block = lead.saturating_mul(m.saturating_pow(len - 1));
        if n <= block {
            break;
        }
        n -= block;
        len = len.saturating_add(1);
        if len > 12 {
            break;
        }
    }
    let mut digits = vec![0u64; len as usize];
    let mut index = n - 1;
    for slot in digits.iter_mut().rev() {
        *slot = index % m;
        index /= m;
    }
    digits[0] += 1;
    digits.iter().map(|&d| symbols[d as usize]).collect()
}

/// Positional (non-bijective) like a plain base conversion: 0 is the first symbol.
pub(super) fn to_positional(val: i64, symbols: &[char]) -> String {
    if val < 0 || symbols.len() < 2 {
        return String::new();
    }
    let m = symbols.len() as u64;
    if val == 0 {
        return symbols[0].to_string();
    }
    let mut n = val as u64;
    let mut out = Vec::new();
    while n > 0 {
        out.push(symbols[(n % m) as usize]);
        n /= m;
    }
    out.into_iter().rev().collect()
}

pub(super) fn to_music(val: i64) -> String {
    if val <= 0 {
        return String::new();
    }
    const NOTES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    let n = (val - 1) as u64;
    format!("{}{}", NOTES[(n % 12) as usize], n / 12)
}

pub(super) fn to_roman(mut n: u64) -> String {
    let mut out = String::new();
    while n >= 4000 {
        out.push('M');
        n -= 1000;
    }
    const MAP: &[(u64, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    for &(v, sym) in MAP {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    out
}

pub(super) fn to_chinese(val: u64) -> String {
    if val == 0 {
        return "〇".to_string();
    }
    if val >= 100_000_000_000 {
        return val.to_string();
    }
    const DIGITS: [&str; 10] = ["〇", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    const UNITS: [&str; 4] = ["", "十", "百", "千"];
    let mut out = String::new();
    let mut pending_zero = false;
    let yi = val / 100_000_000;
    let wan = val / 10_000 % 10_000;
    if yi > 0 {
        out.push_str(&chinese_group(yi, &DIGITS, &UNITS, &mut pending_zero));
        out.push('亿');
        pending_zero = false;
    }
    if wan > 0 {
        if !out.is_empty() && wan < 1000 {
            out.push('零');
        }
        out.push_str(&chinese_group(wan, &DIGITS, &UNITS, &mut pending_zero));
        out.push('万');
        pending_zero = false;
    }
    let low = val % 10_000;
    if low > 0 {
        if !out.is_empty() && low < 1000 {
            out.push('零');
        }
        out.push_str(&chinese_group(low, &DIGITS, &UNITS, &mut pending_zero));
    }
    out
}

pub(super) fn chinese_group(
    group: u64,
    digits: &[&str; 10],
    units: &[&str; 4],
    pending_zero: &mut bool,
) -> String {
    let mut out = String::new();
    let mut started = false;
    for place in (0..4).rev() {
        let digit = (group / 10u64.pow(place)) % 10;
        if digit == 0 {
            if started {
                *pending_zero = true;
            }
        } else {
            if *pending_zero {
                out.push('零');
                *pending_zero = false;
            }
            out.push_str(digits[digit as usize]);
            out.push_str(units[place as usize]);
            started = true;
        }
    }
    out
}

pub(super) fn strip_diacritics(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'á' | 'à' | 'ã' | 'â' | 'ä' | 'å' => 'a',
            'Á' | 'À' | 'Ã' | 'Â' | 'Ä' | 'Å' => 'A',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'É' | 'È' | 'Ê' | 'Ë' => 'E',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'Í' | 'Ì' | 'Î' | 'Ï' => 'I',
            'ó' | 'ò' | 'õ' | 'ô' | 'ö' | 'ø' => 'o',
            'Ó' | 'Ò' | 'Õ' | 'Ô' | 'Ö' | 'Ø' => 'O',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'Ú' | 'Ù' | 'Û' | 'Ü' => 'U',
            'ç' => 'c',
            'Ç' => 'C',
            'ñ' => 'n',
            'Ñ' => 'N',
            'ý' | 'ÿ' => 'y',
            'Ý' => 'Y',
            _ => c,
        })
        .collect()
}

pub(super) fn parse_translit_alphabet(text: &str, dir: TranslitDir) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for token in text.split([',', '\n', ';']) {
        let t = token.trim();
        if let Some((a, b)) = t.split_once('=') {
            let (l, r) = (a.trim().to_string(), b.trim().to_string());
            if dir == TranslitDir::Forward {
                out.push((l, r));
            } else {
                out.push((r, l));
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    out
}

pub const DATE_FORMATS: &[&str] = &[
    "yyyy-mm-dd",
    "dd-mm-yyyy",
    "mm-dd-yyyy",
    "yyyy.mm.dd",
    "dd.mm.yyyy",
    "yyyymmdd",
    "yyyy-mm-dd hh-nn-ss",
    "dd-mm-yyyy hh-nn",
];

pub(super) const EN_SHORT_MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub(super) const EN_LONG_MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// A piece of a ReNamer date format: a field or literal text.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum DateTok<'a> {
    Lit(&'a str),
    Year4,
    Year2,
    MonthLong,
    MonthShort,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

/// Splits a ReNamer date format (`yyyy`, `yy`, `mmmm`, `mmm`, `mm`, `dd`, `hh`, `nn`, `ss`) into
/// its fields, longest token first, everything else as literal text.
pub(super) fn date_tokens(fmt: &str) -> Vec<DateTok<'_>> {
    const FIELDS: [(&str, DateTok<'static>); 9] = [
        ("yyyy", DateTok::Year4),
        ("yy", DateTok::Year2),
        ("mmmm", DateTok::MonthLong),
        ("mmm", DateTok::MonthShort),
        ("mm", DateTok::Month),
        ("dd", DateTok::Day),
        ("hh", DateTok::Hour),
        ("nn", DateTok::Minute),
        ("ss", DateTok::Second),
    ];
    let mut out = Vec::new();
    let mut rest = fmt;
    while let Some(ch) = rest.chars().next() {
        if let Some((tok, field)) = FIELDS.iter().find(|(tok, _)| rest.starts_with(tok)) {
            out.push(*field);
            rest = &rest[tok.len()..];
        } else {
            out.push(DateTok::Lit(&rest[..ch.len_utf8()]));
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

/// The 12 month names a rule reads and writes: the user's list when its box is on and the list
/// has exactly 12 names, English otherwise.
pub(super) fn month_names(custom: bool, list: &str, english: [&str; 12]) -> [String; 12] {
    if custom {
        let names: Vec<String> = list.split(',').map(|n| n.trim().to_string()).collect();
        if names.len() == 12 && names.iter().all(|n| !n.is_empty()) {
            return names.try_into().unwrap_or_else(|_| english.map(String::from));
        }
    }
    english.map(String::from)
}

/// One capture group that matches any of `names`, ignoring case, longest first so "Junho" is
/// not cut at "Jun".
pub(super) fn names_group(names: &[String; 12]) -> String {
    let mut sorted: Vec<&String> = names.iter().collect();
    sorted.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    let alts: Vec<String> = sorted.iter().map(|n| regex::escape(n)).collect();
    format!("((?i:{}))", alts.join("|"))
}

pub(super) fn month_of(names: &[String; 12], text: &str) -> Option<u32> {
    let text = text.to_lowercase();
    names.iter().position(|n| n.to_lowercase() == text).map(|i| i as u32 + 1)
}

/// A Reformat Date rule ready to run on each name: the regex its find format makes, the fields
/// that regex captures in order, the pieces of its replace format and the month names it uses.
pub(super) struct DatePlan<'a> {
    re: Regex,
    fields: Vec<DateTok<'a>>,
    replace: Vec<DateTok<'a>>,
    short: [String; 12],
    long: [String; 12],
}

impl<'a> DatePlan<'a> {
    /// `None` when a format is empty: the rule then changes nothing.
    pub(super) fn new(find_fmt: &'a str, replace_fmt: &'a str, short: [String; 12], long: [String; 12]) -> Result<Option<Self>, String> {
        if find_fmt.trim().is_empty() || replace_fmt.trim().is_empty() {
            return Ok(None);
        }
        let find = date_tokens(find_fmt);
        let fields: Vec<DateTok> = find.iter().copied().filter(|t| !matches!(t, DateTok::Lit(_))).collect();
        let pat: String = find
            .iter()
            .map(|t| match t {
                DateTok::Lit(s) => regex::escape(s),
                DateTok::Year4 => r"(\d{4})".into(),
                DateTok::Year2 => r"(\d{2})".into(),
                DateTok::MonthLong => names_group(&long),
                DateTok::MonthShort => names_group(&short),
                DateTok::Month | DateTok::Day | DateTok::Hour | DateTok::Minute | DateTok::Second => r"(\d{1,2})".into(),
            })
            .collect();
        let re = Regex::new(&pat).map_err(|e| e.to_string())?;
        Ok(Some(Self { re, fields, replace: date_tokens(replace_fmt), short, long }))
    }
}

pub(super) fn reformat_date_in_str(input: &str, plan: &DatePlan, whole_words: bool, adjust: Option<(i64, TimeUnit)>) -> String {
    let DatePlan { re, fields, replace, short, long } = plan;

    let mut out = String::with_capacity(input.len());
    let mut last = 0;
    for caps in re.captures_iter(input) {
        let m = caps.get(0).expect("group 0 always matches");
        if whole_words {
            let prev_alnum = input[..m.start()].chars().next_back().is_some_and(|c| c.is_alphanumeric());
            let next_alnum = input[m.end()..].chars().next().is_some_and(|c| c.is_alphanumeric());
            if prev_alnum || next_alnum {
                continue;
            }
        }
        let Some(mut dt) = read_date(&caps, fields, short, long) else { continue };
        out.push_str(&input[last..m.start()]);
        if let Some((amount, unit)) = adjust {
            dt = match unit {
                TimeUnit::Seconds => dt + ChronoDuration::seconds(amount),
                TimeUnit::Minutes => dt + ChronoDuration::minutes(amount),
                TimeUnit::Hours => dt + ChronoDuration::hours(amount),
                TimeUnit::Days => dt + ChronoDuration::days(amount),
                TimeUnit::Months => add_months(dt, amount),
                TimeUnit::Years => add_months(dt, amount * 12),
            };
        }
        for t in replace {
            match t {
                DateTok::Lit(s) => out.push_str(s),
                DateTok::Year4 => out.push_str(&format!("{:04}", dt.year())),
                DateTok::Year2 => out.push_str(&format!("{:02}", dt.year().rem_euclid(100))),
                DateTok::MonthLong => out.push_str(&long[dt.month0() as usize]),
                DateTok::MonthShort => out.push_str(&short[dt.month0() as usize]),
                DateTok::Month => out.push_str(&format!("{:02}", dt.month())),
                DateTok::Day => out.push_str(&format!("{:02}", dt.day())),
                DateTok::Hour => out.push_str(&format!("{:02}", dt.hour())),
                DateTok::Minute => out.push_str(&format!("{:02}", dt.minute())),
                DateTok::Second => out.push_str(&format!("{:02}", dt.second())),
            }
        }
        last = m.end();
    }
    out.push_str(&input[last..]);
    out
}

/// Builds the date a match names. It needs a year, a month and a day; a time field left out is
/// 0. A two-digit year is 1969 to 2068, as chrono reads `%y`.
pub(super) fn read_date(caps: &regex::Captures, fields: &[DateTok], short: &[String; 12], long: &[String; 12]) -> Option<NaiveDateTime> {
    let (mut y, mut mo, mut d, mut h, mut mi, mut s) = (None, None, None, 0, 0, 0);
    for (i, field) in fields.iter().enumerate() {
        let text = caps.get(i + 1)?.as_str();
        let num = || text.parse::<u32>().ok();
        match field {
            DateTok::Year4 => y = Some(text.parse::<i32>().ok()?),
            DateTok::Year2 => {
                let v = text.parse::<i32>().ok()?;
                y = Some(if v < 69 { 2000 + v } else { 1900 + v });
            }
            DateTok::MonthLong => mo = Some(month_of(long, text)?),
            DateTok::MonthShort => mo = Some(month_of(short, text)?),
            DateTok::Month => mo = Some(num()?),
            DateTok::Day => d = Some(num()?),
            DateTok::Hour => h = num()?,
            DateTok::Minute => mi = num()?,
            DateTok::Second => s = num()?,
            DateTok::Lit(_) => {}
        }
    }
    NaiveDate::from_ymd_opt(y?, mo?, d?)?.and_hms_opt(h, mi, s)
}

pub(super) fn add_months(dt: NaiveDateTime, delta_months: i64) -> NaiveDateTime {
    let total_m = dt.year() as i64 * 12 + (dt.month0() as i64) + delta_months;
    let y = total_m.div_euclid(12) as i32;
    let m = (total_m.rem_euclid(12) + 1) as u32;
    let d = dt.day().min(days_in_month(y, m));
    NaiveDate::from_ymd_opt(y, m, d)
        .unwrap_or_else(|| dt.date())
        .and_hms_opt(dt.hour(), dt.minute(), dt.second())
        .unwrap_or(dt)
}

pub(super) fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}
