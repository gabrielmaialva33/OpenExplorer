//! ReNamer-style multi-rule batch rename engine: 18 composable rules, rule stack execution,
//! presets persistence (`rename-presets.json`), and step-by-step analyzer.

use std::path::PathBuf;

use openexplorer_i18n::{Key, key, t, text, tn, tr};
use rune::TextEdit;
use serde::{Deserialize, Serialize};

use crate::rules_meta;

mod engine;
mod helpers;
#[cfg(test)]
mod tests;

pub use engine::{analyze_sample, evaluate_rules};
pub use helpers::DATE_FORMATS;

// ---------------------------------------------------------------------------------------------
// Rule Types & Configurations

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleKind {
    Insert,
    Delete,
    Remove,
    Replace,
    Rearrange,
    Extension,
    Strip,
    Case,
    Serialize,
    Random,
    Padding,
    CleanUp,
    Translit,
    ReformatDate,
    Regex,
    PascalScript,
    UserInput,
    Mapping,
}

impl RuleKind {
    /// Every rule; the rule editor's groups are checked against it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const ALL: [Self; 18] = [
        Self::Insert,
        Self::Delete,
        Self::Remove,
        Self::Replace,
        Self::Rearrange,
        Self::Extension,
        Self::Strip,
        Self::Case,
        Self::Serialize,
        Self::Random,
        Self::Padding,
        Self::CleanUp,
        Self::Translit,
        Self::ReformatDate,
        Self::Regex,
        Self::PascalScript,
        Self::UserInput,
        Self::Mapping,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Insert => t!("common.insert"),
            Self::Delete => t!("common.delete"),
            Self::Remove => t!("common.remove"),
            Self::Replace => t!("common.replace"),
            Self::Rearrange => t!("rules_rename.rearrange"),
            Self::Extension => t!("common.extension"),
            Self::Strip => t!("rules_rename.strip"),
            Self::Case => t!("rules_rename.case"),
            Self::Serialize => t!("rules_rename.serialize"),
            Self::Random => t!("rules_rename.random"),
            Self::Padding => t!("rules_rename.padding"),
            Self::CleanUp => t!("rules_rename.clean_up_2"),
            Self::Translit => "Translit",
            Self::ReformatDate => t!("rules_rename.reformat_date_2"),
            Self::Regex => t!("rules_rename.regular_expressions_2"),
            Self::PascalScript => "Script Pascal",
            Self::UserInput => t!("rules_rename.user_input_2"),
            Self::Mapping => t!("rules_rename.mapping"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InsertWhere {
    #[default]
    Prefix,
    Suffix,
    Position,
    AfterText,
    BeforeText,
    ReplaceCurrent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeleteFrom {
    #[default]
    Position,
    Delimiter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeleteUntil {
    #[default]
    Count,
    UntilEnd,
    Delimiter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Occurrences {
    #[default]
    All,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RearrangeSplit {
    #[default]
    Delimiters,
    Positions,
    ExactPattern,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StripWhere {
    #[default]
    Everywhere,
    Main,
    Right,
    /// Strip the whole name, ignoring the selected sets (ReNamer's "Everything").
    Everything,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaseMode {
    #[default]
    TitleCase,
    Lower,
    Upper,
    Invert,
    FirstLetter,
    Sentence,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NumSystem {
    /// No digits at all; the number renders as an empty string, like ReNamer's unset system.
    None,
    #[default]
    Decimal,
    /// a, b, ... z, ba, bb, ... (leading letter never repeats the first symbol).
    #[serde(alias = "AlphaLower", alias = "AlphaUpper")]
    EnglishLetters,
    Roman,
    SimplifiedChinese,
    CustomAlphabetic,
    CustomNumeric,
    MusicNotes,
}

impl NumSystem {
    pub const ALL: [Self; 8] = [
        Self::None,
        Self::Decimal,
        Self::EnglishLetters,
        Self::Roman,
        Self::SimplifiedChinese,
        Self::CustomAlphabetic,
        Self::CustomNumeric,
        Self::MusicNotes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => t!("rules_rename.no_numbering"),
            Self::Decimal => t!("rules_rename.decimal_digits_0_9"),
            Self::EnglishLetters => t!("rules_rename.english_letters_a_z_ba"),
            Self::Roman => t!("rules_rename.roman_numerals_i_ii"),
            Self::SimplifiedChinese => t!("rules_rename.simplified_chinese"),
            Self::CustomAlphabetic => t!("rules_rename.custom_alphabetic"),
            Self::CustomNumeric => t!("rules_rename.custom_numeric"),
            Self::MusicNotes => t!("rules_rename.music_notes"),
        }
    }

    /// Whether [`crate::rules_rename::RuleConfig::Serialize`] needs the custom symbol set.
    pub fn is_custom(self) -> bool {
        matches!(self, Self::CustomAlphabetic | Self::CustomNumeric)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    #[default]
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranslitDir {
    #[default]
    Forward,
    Backward,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeUnit {
    Seconds,
    Minutes,
    #[default]
    Hours,
    Days,
    Months,
    Years,
}

impl TimeUnit {
    pub const ALL: [Self; 6] = [Self::Seconds, Self::Minutes, Self::Hours, Self::Days, Self::Months, Self::Years];

    pub fn label(self) -> &'static str {
        match self {
            Self::Seconds => t!("rules_rename.seconds"),
            Self::Minutes => t!("rules_rename.minutes"),
            Self::Hours => t!("rules_rename.hours"),
            Self::Days => t!("rules_rename.days"),
            Self::Months => t!("rules_rename.months"),
            Self::Years => t!("rules_rename.years"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserInputMode {
    Before,
    After,
    #[default]
    Replace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleConfig {
    Insert {
        text: String,
        where_mode: InsertWhere,
        position: usize,
        rtl: bool,
        after_text: String,
        before_text: String,
        skip_ext: bool,
    },
    Delete {
        from_mode: DeleteFrom,
        from_pos: usize,
        from_delim: String,
        until_mode: DeleteUntil,
        until_count: usize,
        until_delim: String,
        delete_current: bool,
        skip_ext: bool,
        rtl: bool,
        keep_delimiters: bool,
    },
    Remove {
        text: String,
        occurrences: Occurrences,
        case_sensitive: bool,
        whole_words: bool,
        skip_ext: bool,
        wildcards: bool,
    },
    Replace {
        find: String,
        replace: String,
        occurrences: Occurrences,
        case_sensitive: bool,
        whole_words: bool,
        skip_ext: bool,
        wildcards: bool,
    },
    Rearrange {
        split_mode: RearrangeSplit,
        delimiters: String,
        new_pattern: String,
        skip_ext: bool,
        rtl: bool,
    },
    Extension {
        set_new: bool,
        new_ext: String,
        append_original: bool,
        detect_binary: bool,
        remove_duplicates: bool,
        dup_case_sensitive: bool,
    },
    Strip {
        english: bool,
        english_chars: String,
        digits: bool,
        digits_chars: String,
        symbols: bool,
        symbols_chars: String,
        brackets: bool,
        brackets_chars: String,
        custom: bool,
        custom_chars: String,
        unicode_range: bool,
        unicode_range_str: String,
        where_mode: StripWhere,
        invert: bool,
        case_sensitive: bool,
        skip_ext: bool,
    },
    Case {
        mode: CaseMode,
        preserve_case: bool,
        skip_ext: bool,
        force_fragments: bool,
        fragments: String,
        ext_lower: bool,
        ext_upper: bool,
    },
    Serialize {
        start: i64,
        repeat: u32,
        step: i64,
        reset_every_on: bool,
        reset_every: u32,
        reset_folder_change: bool,
        reset_name_change: bool,
        pad_zeros: bool,
        pad_length: usize,
        num_system: NumSystem,
        #[serde(default)]
        custom_symbols: String,
        where_mode: InsertWhere,
        position: usize,
        skip_ext: bool,
    },
    Random {
        length: usize,
        unique: bool,
        digits: bool,
        letters: bool,
        custom: bool,
        custom_chars: String,
        where_mode: InsertWhere,
        position: usize,
        skip_ext: bool,
        seed: u64,
    },
    Padding {
        pad_numbers: bool,
        pad_numbers_len: usize,
        strip_zeros: bool,
        pad_text: bool,
        pad_text_len: usize,
        pad_text_chars: String,
        pad_text_side: Side,
        skip_ext: bool,
    },
    CleanUp {
        strip_parens: bool,
        strip_brackets: bool,
        strip_braces: bool,
        replace_dot: bool,
        replace_comma: bool,
        replace_underscore: bool,
        replace_plus: bool,
        replace_dash: bool,
        replace_pct20: bool,
        skip_versions: bool,
        fix_spaces: bool,
        normalize_unicode_spaces: bool,
        strip_emoji: bool,
        strip_accents: bool,
        space_before_camel: bool,
        prepare_sharepoint: bool,
        skip_ext: bool,
    },
    Translit {
        alphabet: String,
        direction: TranslitDir,
        auto_case: bool,
        skip_ext: bool,
    },
    ReformatDate {
        find_fmt: String,
        replace_fmt: String,
        whole_words: bool,
        skip_ext: bool,
        custom_short_months: bool,
        short_months: String,
        custom_long_months: bool,
        long_months: String,
        adjust_on: bool,
        adjust_amount: i64,
        adjust_unit: TimeUnit,
    },
    Regex {
        pattern: String,
        replace: String,
        case_sensitive: bool,
        skip_ext: bool,
    },
    PascalScript {
        code: String,
    },
    UserInput {
        lines: String,
        mode: UserInputMode,
        skip_ext: bool,
        trim_lines: bool,
        skip_empty: bool,
    },
    Mapping {
        entries: Vec<(String, String)>,
        allow_reuse: bool,
        partial_match: bool,
        inverse: bool,
        case_sensitive: bool,
        skip_ext: bool,
    },
}

impl RuleConfig {
    pub fn default_for(kind: RuleKind) -> Self {
        match kind {
            RuleKind::Insert => Self::Insert {
                text: String::new(),
                where_mode: InsertWhere::Prefix,
                position: 1,
                rtl: false,
                after_text: String::new(),
                before_text: String::new(),
                skip_ext: true,
            },
            RuleKind::Delete => Self::Delete {
                from_mode: DeleteFrom::Position,
                from_pos: 1,
                from_delim: String::new(),
                until_mode: DeleteUntil::Count,
                until_count: 1,
                until_delim: String::new(),
                delete_current: false,
                skip_ext: true,
                rtl: false,
                keep_delimiters: false,
            },
            RuleKind::Remove => Self::Remove {
                text: String::new(),
                occurrences: Occurrences::All,
                case_sensitive: false,
                whole_words: false,
                skip_ext: true,
                wildcards: false,
            },
            RuleKind::Replace => Self::Replace {
                find: String::new(),
                replace: String::new(),
                occurrences: Occurrences::All,
                case_sensitive: false,
                whole_words: false,
                skip_ext: true,
                wildcards: false,
            },
            RuleKind::Rearrange => Self::Rearrange {
                split_mode: RearrangeSplit::Delimiters,
                delimiters: " - ".into(),
                new_pattern: "$1".into(),
                skip_ext: true,
                rtl: false,
            },
            RuleKind::Extension => Self::Extension {
                set_new: true,
                new_ext: String::new(),
                append_original: false,
                detect_binary: false,
                remove_duplicates: false,
                dup_case_sensitive: false,
            },
            RuleKind::Strip => Self::Strip {
                english: false,
                english_chars: "abcdefghijklmnopqrstuvwxyz".into(),
                digits: false,
                digits_chars: "1234567890".into(),
                symbols: false,
                symbols_chars: r##"!"#$%&'*+,-./:;=?@\^_`|~"##.into(),
                brackets: false,
                brackets_chars: "(){}[]<>".into(),
                custom: false,
                custom_chars: String::new(),
                unicode_range: false,
                unicode_range_str: "10000-10FFFF".into(),
                where_mode: StripWhere::Everywhere,
                invert: false,
                case_sensitive: false,
                skip_ext: true,
            },
            RuleKind::Case => Self::Case {
                mode: CaseMode::TitleCase,
                preserve_case: false,
                skip_ext: true,
                force_fragments: false,
                fragments: "CD, DVD, DJ".into(),
                ext_lower: false,
                ext_upper: false,
            },
            RuleKind::Serialize => Self::Serialize {
                start: 1,
                repeat: 1,
                step: 1,
                reset_every_on: false,
                reset_every: 1,
                reset_folder_change: false,
                reset_name_change: false,
                pad_zeros: false,
                pad_length: 2,
                num_system: NumSystem::Decimal,
                custom_symbols: String::new(),
                where_mode: InsertWhere::Prefix,
                position: 1,
                skip_ext: true,
            },
            RuleKind::Random => Self::Random {
                length: 6,
                unique: true,
                digits: true,
                letters: true,
                custom: false,
                custom_chars: String::new(),
                where_mode: InsertWhere::Prefix,
                position: 1,
                skip_ext: true,
                seed: 0x5EED_CAFE_u64,
            },
            RuleKind::Padding => Self::Padding {
                pad_numbers: false,
                pad_numbers_len: 2,
                strip_zeros: false,
                pad_text: false,
                pad_text_len: 1,
                pad_text_chars: "0".into(),
                pad_text_side: Side::Left,
                skip_ext: true,
            },
            RuleKind::CleanUp => Self::CleanUp {
                strip_parens: false,
                strip_brackets: false,
                strip_braces: false,
                replace_dot: false,
                replace_comma: false,
                replace_underscore: false,
                replace_plus: false,
                replace_dash: false,
                replace_pct20: false,
                skip_versions: false,
                fix_spaces: true,
                normalize_unicode_spaces: true,
                strip_emoji: false,
                strip_accents: false,
                space_before_camel: false,
                prepare_sharepoint: false,
                skip_ext: true,
            },
            RuleKind::Translit => Self::Translit {
                alphabet: DEFAULT_LATIN_TRANSLIT.into(),
                direction: TranslitDir::Forward,
                auto_case: true,
                skip_ext: true,
            },
            RuleKind::ReformatDate => Self::ReformatDate {
                find_fmt: "yyyy-mm-dd".into(),
                replace_fmt: "dd-mm-yyyy".into(),
                whole_words: true,
                skip_ext: true,
                custom_short_months: false,
                short_months: "Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec".into(),
                custom_long_months: false,
                long_months: "January,February,March,April,May,June,July,August,September,October,November,December".into(),
                adjust_on: false,
                adjust_amount: 1,
                adjust_unit: TimeUnit::Hours,
            },
            RuleKind::Regex => Self::Regex {
                pattern: String::new(),
                replace: String::new(),
                case_sensitive: false,
                skip_ext: true,
            },
            RuleKind::PascalScript => Self::PascalScript {
                code: "begin\n  // Adicione seu código aqui\nend.".into(),
            },
            RuleKind::UserInput => Self::UserInput {
                lines: String::new(),
                mode: UserInputMode::Replace,
                skip_ext: true,
                trim_lines: true,
                skip_empty: false,
            },
            RuleKind::Mapping => Self::Mapping {
                entries: Vec::new(),
                allow_reuse: false,
                partial_match: false,
                inverse: false,
                case_sensitive: false,
                skip_ext: true,
            },
        }
    }

    pub fn kind(&self) -> RuleKind {
        match self {
            Self::Insert { .. } => RuleKind::Insert,
            Self::Delete { .. } => RuleKind::Delete,
            Self::Remove { .. } => RuleKind::Remove,
            Self::Replace { .. } => RuleKind::Replace,
            Self::Rearrange { .. } => RuleKind::Rearrange,
            Self::Extension { .. } => RuleKind::Extension,
            Self::Strip { .. } => RuleKind::Strip,
            Self::Case { .. } => RuleKind::Case,
            Self::Serialize { .. } => RuleKind::Serialize,
            Self::Random { .. } => RuleKind::Random,
            Self::Padding { .. } => RuleKind::Padding,
            Self::CleanUp { .. } => RuleKind::CleanUp,
            Self::Translit { .. } => RuleKind::Translit,
            Self::ReformatDate { .. } => RuleKind::ReformatDate,
            Self::Regex { .. } => RuleKind::Regex,
            Self::PascalScript { .. } => RuleKind::PascalScript,
            Self::UserInput { .. } => RuleKind::UserInput,
            Self::Mapping { .. } => RuleKind::Mapping,
        }
    }
}

pub const DEFAULT_LATIN_TRANSLIT: &str = "á=a, à=a, ã=a, â=a, ä=a, å=a\né=e, è=e, ê=e, ë=e\ní=i, ì=i, î=i, ï=i\nó=o, ò=o, õ=o, ô=o, ö=o, ø=o\nú=u, ù=u, û=u, ü=u\nç=c, ñ=n, ý=y, ÿ=y, ß=ss";
pub const CYRILLIC_TRANSLIT: &str = "а=a, б=b, в=v, г=g, д=d, е=e, ё=yo, ж=zh, з=z, и=i, й=y, к=k, л=l, м=m, н=n, о=o, п=p, р=r, с=s, т=t, у=u, ф=f, х=kh, ц=ts, ч=ch, ш=sh, щ=shch, ъ=, ы=y, ь=, э=e, ю=yu, я=ya";

static NEXT_RULE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn next_rule_id() -> u64 {
    NEXT_RULE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug, Eq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(skip, default = "next_rule_id")]
    pub id: u64,
    pub enabled: bool,
    #[serde(default)]
    pub comment: String,
    pub config: RuleConfig,
}

impl PartialEq for Rule {
    fn eq(&self, other: &Self) -> bool {
        self.enabled == other.enabled && self.comment == other.comment && self.config == other.config
    }
}

impl Rule {
    pub fn new(config: RuleConfig) -> Self {
        Self { id: next_rule_id(), enabled: true, comment: String::new(), config }
    }

    pub fn summary(&self) -> String {
        let flags_suffix = |flags: &[(Key, bool)]| -> String {
            let active: Vec<&str> = flags.iter().filter(|(_, on)| *on).map(|(name, _)| text(*name)).collect();
            if active.is_empty() {
                String::new()
            } else {
                format!(" ({})", active.join(", "))
            }
        };
        let occ_label = |occ: Occurrences| match occ {
            Occurrences::All => t!("rules_rename.all"),
            Occurrences::First => t!("rules_rename.first"),
            Occurrences::Last => t!("rules_rename.last"),
        };
        let where_desc = |wm: InsertWhere, pos: usize, rtl: bool, after: &str, before: &str| -> String {
            match wm {
                InsertWhere::Prefix => t!("rules_rename.as_prefix").into(),
                InsertWhere::Suffix => t!("rules_rename.as_suffix").into(),
                InsertWhere::Position => {
                    if rtl {
                        tr!("rules_rename.at_position_pos_rtl", pos)
                    } else {
                        tr!("rules_rename.at_position_pos", pos)
                    }
                }
                InsertWhere::AfterText => tr!("rules_rename.after_text_after", after),
                InsertWhere::BeforeText => tr!("rules_rename.before_text_before", before),
                InsertWhere::ReplaceCurrent => t!("rules_rename.replacing_current_name").into(),
            }
        };

        let skip_ext_tail = |skip_ext: bool| flags_suffix(&[(key!("rules_rename.skip_extension"), skip_ext)]);
        let find_flags = |case_sensitive: bool, whole_words: bool, wildcards: bool, skip_ext: bool| {
            flags_suffix(&[
                (key!("rules_rename.case_sensitive"), case_sensitive),
                (key!("rules_rename.whole_words"), whole_words),
                (key!("rules_rename.wildcards"), wildcards),
                (key!("rules_rename.skip_extension"), skip_ext),
            ])
        };

        match &self.config {
            RuleConfig::Insert { text, where_mode, position, rtl, after_text, before_text, skip_ext } => {
                let pos_str = where_desc(*where_mode, *position, *rtl, after_text, before_text);
                let tail = skip_ext_tail(*skip_ext);
                tr!("rules_rename.insert_text_position_tail", text, position = pos_str, tail)
            }
            RuleConfig::Delete { from_mode, from_pos, from_delim, until_mode, until_count, until_delim, delete_current, skip_ext, rtl, keep_delimiters } => {
                let tail = flags_suffix(&[
                    (key!("rules_rename.do_not_remove_delimiters"), *keep_delimiters),
                    (key!("rules_rename.right_to_left"), *rtl),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                if *delete_current {
                    format!("{}{tail}", t!("common.delete_current_name"))
                } else {
                    let f = match from_mode {
                        DeleteFrom::Position => tr!("rules_rename.position_from_pos", from_pos),
                        DeleteFrom::Delimiter => tr!("rules_rename.delimiter_from_delim", from_delim),
                    };
                    let u = match until_mode {
                        DeleteUntil::Count => tr!("rules_rename.count_until_count", until_count),
                        DeleteUntil::Delimiter => tr!("rules_rename.delimiter_until_delim", until_delim),
                        DeleteUntil::UntilEnd => t!("rules_rename.the_end").into(),
                    };
                    tr!("rules_rename.delete_from_from_until_until", from = f, until = u, tail)
                }
            }
            RuleConfig::Remove { text, occurrences, case_sensitive, whole_words, skip_ext, wildcards } => {
                let occ = occ_label(*occurrences);
                let tail = find_flags(*case_sensitive, *whole_words, *wildcards, *skip_ext);
                tr!("rules_rename.remove_which_text_tail", which = occ, text, tail)
            }
            RuleConfig::Replace { find, replace, occurrences, case_sensitive, whole_words, skip_ext, wildcards } => {
                let occ = occ_label(*occurrences);
                let tail = find_flags(*case_sensitive, *whole_words, *wildcards, *skip_ext);
                tr!("rules_rename.replace_which_find_with_replace", which = occ, find, replace, tail)
            }
            RuleConfig::Rearrange { split_mode, delimiters, new_pattern, skip_ext, rtl } => {
                let how = match split_mode {
                    RearrangeSplit::Delimiters => tr!("rules_rename.split_by_delimiters_delimiters", delimiters),
                    RearrangeSplit::Positions => tr!("rules_rename.split_at_positions_delimiters", delimiters),
                    RearrangeSplit::ExactPattern => tr!("rules_rename.split_by_exact_pattern_delimiters", delimiters),
                };
                let tail = flags_suffix(&[
                    (key!("rules_rename.right_to_left"), *rtl),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                tr!("rules_rename.how_new_pattern_new_pattern", how, new_pattern, tail)
            }
            RuleConfig::Extension { set_new, new_ext, append_original, detect_binary, remove_duplicates, dup_case_sensitive } => {
                let mut parts: Vec<String> = Vec::new();
                if *detect_binary {
                    parts.push(t!("rules_rename.detect_binary_signature").into());
                } else if *set_new {
                    parts.push(tr!("rules_rename.set_extension_to_new_ext", new_ext));
                }
                if *append_original {
                    parts.push(t!("rules_rename.append_to_original").into());
                }
                if *remove_duplicates {
                    parts.push(t!("rules_rename.remove_duplicate_extensions").into());
                }
                if parts.is_empty() {
                    parts.push(t!("rules_rename.no_extension_changes").into());
                }
                let tail = flags_suffix(&[(key!("rules_rename.case_sensitive"), *dup_case_sensitive)]);
                format!("{}{tail}", parts.join(", "))
            }
            RuleConfig::Strip { english, digits, symbols, brackets, custom, custom_chars, unicode_range, where_mode, invert, case_sensitive, skip_ext, .. } => {
                let mut sets: Vec<String> = Vec::new();
                if *english { sets.push(t!("rules_rename.english").into()); }
                if *digits { sets.push(t!("rules_rename.digits").into()); }
                if *symbols { sets.push(t!("rules_rename.symbols").into()); }
                if *brackets { sets.push(t!("rules_rename.brackets").into()); }
                if *custom { sets.push(tr!("rules_rename.custom_chars", custom_chars)); }
                if *unicode_range { sets.push(t!("rules_rename.unicode").into()); }
                let what = if sets.is_empty() { t!("rules_rename.none").into() } else { sets.join(", ") };
                let loc = match where_mode {
                    StripWhere::Everywhere => t!("rules_rename.everywhere"),
                    StripWhere::Main => t!("rules_rename.leading"),
                    StripWhere::Right => t!("rules_rename.trailing"),
                    StripWhere::Everything => t!("rules_rename.everything"),
                };
                let tail = flags_suffix(&[
                    (key!("rules_rename.invert_selection"), *invert),
                    (key!("rules_rename.case_sensitive"), *case_sensitive),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                tr!("rules_rename.strip_what_where_tail", what, where = loc, tail)
            }
            RuleConfig::Case { mode, preserve_case, skip_ext, force_fragments, fragments, ext_lower, ext_upper } => {
                let base = match mode {
                    CaseMode::TitleCase => t!("common.capitalize_every_word"),
                    CaseMode::Lower => t!("common.all_lower_case"),
                    CaseMode::Upper => t!("common.all_upper_case"),
                    CaseMode::Invert => t!("common.invert_case"),
                    CaseMode::FirstLetter => t!("common.first_letter_capital"),
                    CaseMode::Sentence => t!("common.sentence_case"),
                    CaseMode::None => t!("rules_rename.case_none"),
                };
                let mut extra: Vec<String> = Vec::new();
                if *preserve_case { extra.push(t!("rules_rename.preserve_existing").into()); }
                if *force_fragments && !fragments.trim().is_empty() {
                    extra.push(tr!("rules_rename.fragments_fragments", fragments));
                }
                if *ext_lower { extra.push(t!("rules_rename.ext_lower").into()); }
                if *ext_upper { extra.push(t!("rules_rename.ext_upper").into()); }
                if *skip_ext { extra.push(t!("rules_rename.skip_extension").into()); }
                if extra.is_empty() {
                    base.into()
                } else {
                    format!("{base} ({})", extra.join(", "))
                }
            }
            RuleConfig::Serialize { start, step, pad_zeros, pad_length, num_system, custom_symbols, where_mode, position, skip_ext, .. } => {
                let pos_str = where_desc(*where_mode, *position, false, "", "");
                let tail = skip_ext_tail(*skip_ext);
                let sys_note = if num_system.is_custom() {
                    tr!("rules_rename.symbols_custom_symbols", custom_symbols)
                } else if *num_system != NumSystem::Decimal {
                    format!(", {}", num_system.label())
                } else {
                    String::new()
                };
                let pad_note = if *pad_zeros {
                    tr!("rules_rename.pad_zeros_pad_length", pad_length)
                } else {
                    String::new()
                };
                tr!("rules_rename.serialize_incremental_from_start_step", start, step, pad_note, sys_note, position = pos_str, tail)
            }
            RuleConfig::Random { length, digits, letters, custom, where_mode, position, skip_ext, .. } => {
                let pos_str = where_desc(*where_mode, *position, false, "", "");
                let mut pool = Vec::new();
                if *digits { pool.push(t!("rules_rename.digits")); }
                if *letters { pool.push(t!("rules_rename.letters")); }
                if *custom { pool.push(t!("rules_rename.custom")); }
                let pool_s = if pool.is_empty() { t!("rules_rename.default").into() } else { pool.join("+") };
                let tail = skip_ext_tail(*skip_ext);
                tr!("rules_rename.random_length_chars_sets_position", length, sets = pool_s, position = pos_str, tail)
            }
            RuleConfig::Padding { pad_numbers, pad_numbers_len, strip_zeros, pad_text, pad_text_len, pad_text_chars, skip_ext, .. } => {
                let mut ops: Vec<String> = Vec::new();
                if *pad_numbers { ops.push(tr!("rules_rename.zeros_to_len_pad_numbers", pad_numbers_len)); }
                if *strip_zeros { ops.push(t!("rules_rename.strip_leading_zeros").into()); }
                if *pad_text { ops.push(tr!("rules_rename.text_pad_text_chars_to", pad_text_chars, pad_text_len)); }
                let what = if ops.is_empty() { t!("rules_rename.no_padding").into() } else { ops.join(", ") };
                let tail = skip_ext_tail(*skip_ext);
                tr!("rules_rename.padding_what_tail", what, tail)
            }
            RuleConfig::CleanUp { strip_parens, strip_brackets, strip_braces, fix_spaces, strip_accents, skip_ext, .. } => {
                let mut acts: Vec<&str> = Vec::new();
                if *strip_parens || *strip_brackets || *strip_braces {
                    acts.push(t!("rules_rename.strip_brackets"));
                }
                if *fix_spaces {
                    acts.push(t!("rules_rename.fix_spaces"));
                }
                if *strip_accents {
                    acts.push(t!("rules_rename.strip_accents"));
                }
                let head = if acts.is_empty() {
                    t!("rules_rename.clean_up_characters_and_spaces").into()
                } else {
                    acts.join(", ")
                };
                let tail = skip_ext_tail(*skip_ext);
                format!("{head}{tail}")
            }
            RuleConfig::Translit { direction, auto_case, skip_ext, .. } => {
                let d = match direction {
                    TranslitDir::Forward => t!("common.forward"),
                    TranslitDir::Backward => t!("common.backward"),
                };
                let tail = flags_suffix(&[
                    (key!("rules_rename.auto_case"), *auto_case),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                tr!("rules_rename.transliterate_direction_tail", direction = d, tail)
            }
            RuleConfig::ReformatDate { find_fmt, replace_fmt, whole_words, skip_ext, adjust_on, adjust_amount, adjust_unit, .. } => {
                let adj = if *adjust_on && *adjust_amount != 0 {
                    let u = adjust_unit.label().to_lowercase();
                    format!(" ({:+} {u})", adjust_amount)
                } else {
                    String::new()
                };
                let tail = flags_suffix(&[
                    (key!("rules_rename.whole_words"), *whole_words),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                tr!("rules_rename.reformat_find_fmt_to_replace", find_fmt, replace_fmt, adjustment = adj, tail)
            }
            RuleConfig::Regex { pattern, replace, case_sensitive, skip_ext } => {
                let tail = flags_suffix(&[
                    (key!("rules_rename.case_sensitive"), *case_sensitive),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                tr!("rules_rename.replace_regex_pattern_with_replace", pattern, replace, tail)
            }
            RuleConfig::PascalScript { code } => {
                let flat: Vec<&str> = code.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                if flat.is_empty() {
                    t!("rules_rename.empty_pascal_script").into()
                } else {
                    flat.join(" ")
                }
            }
            RuleConfig::UserInput { lines, mode, skip_ext, .. } => {
                let n = lines.lines().count();
                let m = match mode {
                    UserInputMode::Before => t!("rules_rename.before"),
                    UserInputMode::After => t!("rules_rename.after"),
                    UserInputMode::Replace => t!("rules_rename.replace"),
                };
                let tail = skip_ext_tail(*skip_ext);
                tn!("rules_rename.user_input_lines", n, mode = m, tail)
            }
            RuleConfig::Mapping { entries, partial_match, inverse, case_sensitive, skip_ext, .. } => {
                let tail = flags_suffix(&[
                    (key!("rules_rename.partial_match"), *partial_match),
                    (key!("rules_rename.inverse"), *inverse),
                    (key!("rules_rename.case_sensitive"), *case_sensitive),
                    (key!("rules_rename.skip_extension"), *skip_ext),
                ]);
                tn!("rules_rename.map_entries", entries.len(), tail)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Presets Persistence

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulePreset {
    pub name: String,
    pub rules: Vec<Rule>,
}

/// The presets saved; in tests, none, and none written: those of whoever runs them stay.
pub fn load_presets() -> Vec<RulePreset> {
    if cfg!(test) {
        return Vec::new();
    }
    let path = openexplorer_gdrive::config_dir().join("rename-presets.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_presets(presets: &[RulePreset]) {
    if cfg!(test) {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(presets) else { return };
    let _ = std::fs::create_dir_all(openexplorer_gdrive::config_dir());
    let _ = std::fs::write(openexplorer_gdrive::config_dir().join("rename-presets.json"), bytes);
}

pub fn builtin_presets() -> Vec<RulePreset> {
    vec![
        RulePreset {
            name: t!("rules_rename.clean_up_name_for_web").into(),
            rules: vec![
                Rule::new(RuleConfig::CleanUp {
                    strip_parens: false,
                    strip_brackets: true,
                    strip_braces: true,
                    replace_dot: true,
                    replace_comma: false,
                    replace_underscore: true,
                    replace_plus: false,
                    replace_dash: false,
                    replace_pct20: true,
                    skip_versions: true,
                    fix_spaces: true,
                    normalize_unicode_spaces: true,
                    strip_emoji: false,
                    strip_accents: false,
                    space_before_camel: false,
                    prepare_sharepoint: false,
                    skip_ext: true,
                }),
                Rule::new(RuleConfig::Case {
                    mode: CaseMode::TitleCase,
                    preserve_case: false,
                    skip_ext: true,
                    force_fragments: false,
                    fragments: "CD, DVD, DJ".into(),
                    ext_lower: true,
                    ext_upper: false,
                }),
            ],
        },
        RulePreset {
            name: t!("rules_rename.zero_padded_numbering_01_02").into(),
            rules: vec![Rule::new(RuleConfig::Serialize {
                start: 1,
                repeat: 1,
                step: 1,
                reset_every_on: false,
                reset_every: 1,
                reset_folder_change: false,
                reset_name_change: false,
                pad_zeros: true,
                pad_length: 2,
                num_system: NumSystem::Decimal,
                custom_symbols: String::new(),
                where_mode: InsertWhere::Prefix,
                position: 1,
                skip_ext: true,
            })],
        },
        RulePreset {
            name: t!("rules_rename.strip_accents_and_normalize_spaces").into(),
            rules: vec![Rule::new(RuleConfig::CleanUp {
                strip_parens: false,
                strip_brackets: false,
                strip_braces: false,
                replace_dot: false,
                replace_comma: false,
                replace_underscore: true,
                replace_plus: false,
                replace_dash: false,
                replace_pct20: true,
                skip_versions: true,
                fix_spaces: true,
                normalize_unicode_spaces: true,
                strip_emoji: true,
                strip_accents: true,
                space_before_camel: false,
                prepare_sharepoint: false,
                skip_ext: true,
            })],
        },
    ]
}

// ---------------------------------------------------------------------------------------------
// UI State for the Rules Tab & Popups

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RulesPopup {
    /// Presets manager modal (load, save current stack, delete).
    Presets,
    /// Step-by-step rule analyzer modal.
    Analyze,
    /// Edit comment for rule at index.
    Comment(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaTagTarget {
    InsertText,
    RemoveText,
    ReplaceWith,
    RearrangePattern,
    RegexPattern,
    PascalScript,
}

pub struct RuleEditorState {
    pub kind: RuleKind,
    pub config: RuleConfig,
    /// Index in `RulesState::rules` when editing an existing rule, or `None` when adding.
    pub edit_index: Option<usize>,
    /// The edited rule as it was when the editor opened. The batch window stays usable meanwhile,
    /// so deleting or moving rules there can shift `edit_index`: saving looks the rule up again.
    pub edit_original: Option<RuleConfig>,
    /// Optional insertion slot (`Adicionar regra (acima)` / `(abaixo)`) when adding a new rule.
    pub insert_at: Option<usize>,
    /// Active Meta Tags sub-picker target inside the independent Rule Editor window.
    pub meta_target: Option<MetaTagTarget>,
    // Shared text edits synced with `config` for smooth Rune TextInput editing:
    pub edit_a: TextEdit,
    pub edit_b: TextEdit,
    pub edit_c: TextEdit,
    pub edit_d: TextEdit,
    pub edit_e: TextEdit,
    pub edit_f: TextEdit,
    pub nums: [TextEdit; 6],
    pub script_status: Option<Result<String, String>>,
    pub show_scripts_menu: bool,
    pub show_help: bool,
    pub show_date_find_dd: bool,
    pub show_date_rep_dd: bool,
    /// The editor's menu open (Onde, Ocorrências, Sistema de numeração…), by its key.
    pub menu: Option<&'static str>,
    /// Pesquisar regras, over the rules down the left.
    pub search: TextEdit,
    /// Table editor inputs for `Mapping`:
    pub map_key: TextEdit,
    pub map_val: TextEdit,
}

impl RuleEditorState {
    pub fn from_config(config: RuleConfig) -> Self {
        let kind = config.kind();
        let mut s = Self {
            kind,
            config,
            edit_index: None,
            edit_original: None,
            insert_at: None,
            meta_target: None,
            edit_a: TextEdit::new(""),
            edit_b: TextEdit::new(""),
            edit_c: TextEdit::new(""),
            edit_d: TextEdit::new(""),
            edit_e: TextEdit::new(""),
            edit_f: TextEdit::new(""),
            nums: std::array::from_fn(|_| TextEdit::new("")),
            script_status: None,
            show_scripts_menu: false,
            show_help: false,
            show_date_find_dd: false,
            show_date_rep_dd: false,
            menu: None,
            search: TextEdit::new(""),
            map_key: TextEdit::new(""),
            map_val: TextEdit::new(""),
        };
        s.load_edits_from_config();
        s
    }

    pub fn switch_kind(&mut self, kind: RuleKind) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.config = RuleConfig::default_for(kind);
        // Each new rule draws its own names: with the one seed every rule started with, two
        // batches got the same "random" names. Kept in the rule, so its preview holds still.
        if let RuleConfig::Random { seed, .. } = &mut self.config {
            *seed = rand::random();
        }
        self.meta_target = None;
        self.script_status = None;
        self.show_scripts_menu = false;
        self.show_help = false;
        self.show_date_find_dd = false;
        self.show_date_rep_dd = false;
        self.menu = None;
        self.load_edits_from_config();
    }

    pub fn load_edits_from_config(&mut self) {
        self.nums = std::array::from_fn(|_| TextEdit::new(""));
        match &self.config {
            RuleConfig::Insert { text, after_text, before_text, position, .. } => {
                self.edit_a = TextEdit::new(text.clone());
                self.edit_b = TextEdit::new(after_text.clone());
                self.edit_c = TextEdit::new(before_text.clone());
                self.nums[0] = TextEdit::new(position.to_string());
            }
            RuleConfig::Delete { from_delim, until_delim, from_pos, until_count, .. } => {
                self.edit_a = TextEdit::new(from_delim.clone());
                self.edit_b = TextEdit::new(until_delim.clone());
                self.nums[0] = TextEdit::new(from_pos.to_string());
                self.nums[1] = TextEdit::new(until_count.to_string());
            }
            RuleConfig::Remove { text, .. } => {
                self.edit_a = TextEdit::new(text.clone());
            }
            RuleConfig::Replace { find, replace, .. } => {
                self.edit_a = TextEdit::new(find.clone());
                self.edit_b = TextEdit::new(replace.clone());
            }
            RuleConfig::Rearrange { delimiters, new_pattern, .. } => {
                self.edit_a = TextEdit::new(delimiters.clone());
                self.edit_b = TextEdit::new(new_pattern.clone());
            }
            RuleConfig::Extension { new_ext, .. } => {
                self.edit_a = TextEdit::new(new_ext.clone());
            }
            RuleConfig::Strip { english_chars, digits_chars, symbols_chars, brackets_chars, custom_chars, unicode_range_str, .. } => {
                self.edit_a = TextEdit::new(english_chars.clone());
                self.edit_b = TextEdit::new(digits_chars.clone());
                self.edit_c = TextEdit::new(symbols_chars.clone());
                self.edit_d = TextEdit::new(brackets_chars.clone());
                self.edit_e = TextEdit::new(custom_chars.clone());
                self.edit_f = TextEdit::new(unicode_range_str.clone());
            }
            RuleConfig::Case { fragments, .. } => {
                self.edit_a = TextEdit::new(fragments.clone());
            }
            RuleConfig::Serialize { start, repeat, step, reset_every, pad_length, position, custom_symbols, .. } => {
                self.edit_a = TextEdit::new(custom_symbols.clone());
                self.nums[0] = TextEdit::new(start.to_string());
                self.nums[1] = TextEdit::new(repeat.to_string());
                self.nums[2] = TextEdit::new(step.to_string());
                self.nums[3] = TextEdit::new(reset_every.to_string());
                self.nums[4] = TextEdit::new(pad_length.to_string());
                self.nums[5] = TextEdit::new(position.to_string());
            }
            RuleConfig::Random { custom_chars, length, position, .. } => {
                self.edit_a = TextEdit::new(custom_chars.clone());
                self.nums[0] = TextEdit::new(length.to_string());
                self.nums[1] = TextEdit::new(position.to_string());
            }
            RuleConfig::Padding { pad_text_chars, pad_numbers_len, pad_text_len, .. } => {
                self.edit_a = TextEdit::new(pad_text_chars.clone());
                self.nums[0] = TextEdit::new(pad_numbers_len.to_string());
                self.nums[1] = TextEdit::new(pad_text_len.to_string());
            }
            RuleConfig::Translit { alphabet, .. } => {
                self.edit_a = TextEdit::new(alphabet.clone());
            }
            RuleConfig::ReformatDate { find_fmt, replace_fmt, short_months, long_months, adjust_amount, .. } => {
                self.edit_a = TextEdit::new(find_fmt.clone());
                self.edit_b = TextEdit::new(replace_fmt.clone());
                self.edit_c = TextEdit::new(short_months.clone());
                self.edit_d = TextEdit::new(long_months.clone());
                self.nums[0] = TextEdit::new(adjust_amount.to_string());
            }
            RuleConfig::Regex { pattern, replace, .. } => {
                self.edit_a = TextEdit::new(pattern.clone());
                self.edit_b = TextEdit::new(replace.clone());
            }
            RuleConfig::PascalScript { code } => {
                self.edit_a = TextEdit::new(code.clone());
            }
            RuleConfig::UserInput { lines, .. } => {
                self.edit_a = TextEdit::new(lines.clone());
            }
            RuleConfig::CleanUp { .. } | RuleConfig::Mapping { .. } => {}
        }
    }

    pub fn sync_edits_to_config(&mut self) {
        let parse_i64 = |idx: usize, fallback: i64, min: i64, max: i64| -> i64 {
            self.nums[idx].text.trim().parse::<i64>().unwrap_or(fallback).clamp(min, max)
        };
        match &mut self.config {
            RuleConfig::Insert { text, after_text, before_text, position, .. } => {
                *text = self.edit_a.text.clone();
                *after_text = self.edit_b.text.clone();
                *before_text = self.edit_c.text.clone();
                *position = parse_i64(0, *position as i64, 1, 999_999) as usize;
            }
            RuleConfig::Delete { from_delim, until_delim, from_pos, until_count, .. } => {
                *from_delim = self.edit_a.text.clone();
                *until_delim = self.edit_b.text.clone();
                *from_pos = parse_i64(0, *from_pos as i64, 1, 999_999) as usize;
                *until_count = parse_i64(1, *until_count as i64, 1, 999_999) as usize;
            }
            RuleConfig::Remove { text, .. } => *text = self.edit_a.text.clone(),
            RuleConfig::Replace { find, replace, .. } => {
                *find = self.edit_a.text.clone();
                *replace = self.edit_b.text.clone();
            }
            RuleConfig::Rearrange { delimiters, new_pattern, .. } => {
                *delimiters = self.edit_a.text.clone();
                *new_pattern = self.edit_b.text.clone();
            }
            RuleConfig::Extension { new_ext, .. } => *new_ext = self.edit_a.text.trim_start_matches('.').to_string(),
            RuleConfig::Strip { english_chars, digits_chars, symbols_chars, brackets_chars, custom_chars, unicode_range_str, .. } => {
                *english_chars = self.edit_a.text.clone();
                *digits_chars = self.edit_b.text.clone();
                *symbols_chars = self.edit_c.text.clone();
                *brackets_chars = self.edit_d.text.clone();
                *custom_chars = self.edit_e.text.clone();
                *unicode_range_str = self.edit_f.text.clone();
            }
            RuleConfig::Case { fragments, .. } => *fragments = self.edit_a.text.clone(),
            RuleConfig::Serialize { start, repeat, step, reset_every, pad_length, position, custom_symbols, .. } => {
                *custom_symbols = self.edit_a.text.clone();
                *start = parse_i64(0, *start, -999_999, 999_999);
                *repeat = parse_i64(1, *repeat as i64, 1, 999_999) as u32;
                *step = parse_i64(2, *step, -999_999, 999_999);
                *reset_every = parse_i64(3, *reset_every as i64, 1, 999_999) as u32;
                *pad_length = parse_i64(4, *pad_length as i64, 1, 64) as usize;
                *position = parse_i64(5, *position as i64, 1, 999_999) as usize;
            }
            RuleConfig::Random { custom_chars, length, position, .. } => {
                *custom_chars = self.edit_a.text.clone();
                *length = parse_i64(0, *length as i64, 1, 64) as usize;
                *position = parse_i64(1, *position as i64, 1, 999_999) as usize;
            }
            RuleConfig::Padding { pad_text_chars, pad_numbers_len, pad_text_len, .. } => {
                *pad_text_chars = self.edit_a.text.clone();
                *pad_numbers_len = parse_i64(0, *pad_numbers_len as i64, 1, 64) as usize;
                *pad_text_len = parse_i64(1, *pad_text_len as i64, 1, 64) as usize;
            }
            RuleConfig::Translit { alphabet, .. } => *alphabet = self.edit_a.text.clone(),
            RuleConfig::ReformatDate { find_fmt, replace_fmt, short_months, long_months, adjust_amount, .. } => {
                *find_fmt = self.edit_a.text.clone();
                *replace_fmt = self.edit_b.text.clone();
                *short_months = self.edit_c.text.clone();
                *long_months = self.edit_d.text.clone();
                *adjust_amount = parse_i64(0, *adjust_amount, -999_999, 999_999);
            }
            RuleConfig::Regex { pattern, replace, .. } => {
                *pattern = self.edit_a.text.clone();
                *replace = self.edit_b.text.clone();
            }
            RuleConfig::PascalScript { code } => *code = self.edit_a.text.clone(),
            RuleConfig::UserInput { lines, .. } => *lines = self.edit_a.text.clone(),
            RuleConfig::Mapping { entries, .. } => {
                // A pair typed and not added with "+" would be lost when the rule is saved.
                if !self.map_key.text.is_empty() || !self.map_val.text.is_empty() {
                    entries.push((std::mem::take(&mut self.map_key.text), std::mem::take(&mut self.map_val.text)));
                    self.map_key = TextEdit::new("");
                    self.map_val = TextEdit::new("");
                }
            }
            RuleConfig::CleanUp { .. } => {}
        }
    }

    pub fn insert_meta_tag(&mut self, target: MetaTagTarget, tag_name: &str) {
        let token = format!(":{tag_name}:");
        let edit = match target {
            MetaTagTarget::InsertText
            | MetaTagTarget::RemoveText
            | MetaTagTarget::RegexPattern
            | MetaTagTarget::PascalScript => &mut self.edit_a,
            MetaTagTarget::ReplaceWith | MetaTagTarget::RearrangePattern => &mut self.edit_b,
        };
        // At the caret (the end, in a field never touched), over what is selected: appended to
        // a script, it landed after the program's `end.` and did nothing.
        if target == MetaTagTarget::PascalScript {
            edit.insert(&format!("MetaTag('{token}')"));
        } else {
            edit.insert(&token);
        }
        self.sync_edits_to_config();
    }
}

pub const DEFAULT_RULE_COLS: [f32; 3] = [76.0, 150.0, 460.0];
pub const DEFAULT_PREVIEW_COLS: [f32; 4] = [78.0, 290.0, 290.0, 120.0];

pub fn clamp_rule_col(i: usize, w: f32) -> f32 {
    match i {
        0 => w.clamp(72.0, 150.0),
        1 => w.clamp(80.0, 380.0),
        _ => w.clamp(140.0, 1400.0),
    }
}

pub fn clamp_preview_col(i: usize, w: f32) -> f32 {
    match i {
        0 => w.clamp(56.0, 160.0),
        1 | 2 => w.clamp(100.0, 900.0),
        _ => w.clamp(64.0, 360.0),
    }
}

pub struct RulesState {
    pub rules: Vec<Rule>,
    pub selected: Option<usize>,
    pub all_selected: bool,
    pub col_widths: [f32; 3],
    /// The rule under the pointer, whose row shows its buttons.
    pub hovered: Option<usize>,
    pub preview_cols: [f32; 4],
    pub stack_menu: Option<(Option<usize>, rune::PointerPress)>,
    pub comment_edit: TextEdit,
    pub popup: Option<RulesPopup>,
    pub editor: RuleEditorState,
    // Meta Tags picker state
    pub tag_cat: rules_meta::TagCategory,
    pub tag_cat_open: bool,
    pub tag_search: TextEdit,
    pub tag_selected: usize,
    // Presets state
    pub presets: Vec<RulePreset>,
    pub preset_name: TextEdit,
    // Analyze modal state
    pub analyze_input: TextEdit,
}

impl Default for RulesState {
    fn default() -> Self {
        Self::new()
    }
}

impl RulesState {
    pub fn new() -> Self {
        Self::with_presets(load_presets())
    }

    /// The state with these presets rather than those of the file on disk.
    pub fn with_presets(presets: Vec<RulePreset>) -> Self {
        Self {
            rules: Vec::new(),
            selected: None,
            all_selected: false,
            col_widths: DEFAULT_RULE_COLS,
            hovered: None,
            preview_cols: DEFAULT_PREVIEW_COLS,
            stack_menu: None,
            comment_edit: TextEdit::new(""),
            popup: None,
            editor: RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert)),
            tag_cat: rules_meta::TagCategory::All,
            tag_cat_open: false,
            tag_search: TextEdit::new(""),
            tag_selected: 0,
            presets,
            preset_name: TextEdit::new(""),
            analyze_input: TextEdit::new(""),
        }
    }

    pub fn open_add_at(&mut self, insert_at: Option<usize>) {
        self.editor = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert));
        self.editor.insert_at = insert_at;
        self.popup = None;
        self.stack_menu = None;
    }

    pub fn open_edit(&mut self, idx: usize) {
        let Some(rule) = self.rules.get(idx) else { return };
        self.selected = Some(idx);
        self.all_selected = false;
        self.editor = RuleEditorState::from_config(rule.config.clone());
        self.editor.edit_index = Some(idx);
        self.editor.edit_original = Some(rule.config.clone());
        self.popup = None;
        self.stack_menu = None;
    }

    pub fn commit_editor(&mut self) {
        self.editor.sync_edits_to_config();
        let config = self.editor.config.clone();
        // The rule edited, found again if the list changed while the editor was open; gone, the
        // edits become a new rule rather than overwrite another.
        let edited = self.editor.edit_index.and_then(|idx| match &self.editor.edit_original {
            Some(original) if self.rules.get(idx).is_some_and(|r| &r.config == original) => Some(idx),
            Some(original) => self.rules.iter().position(|r| &r.config == original),
            None => (idx < self.rules.len()).then_some(idx),
        });
        match (edited, self.editor.insert_at) {
            (Some(idx), _) => {
                self.rules[idx].config = config.clone();
                self.selected = Some(idx);
                self.editor.edit_index = Some(idx);
                self.editor.edit_original = Some(config);
            }
            (None, Some(pos)) if pos <= self.rules.len() => {
                self.rules.insert(pos, Rule::new(config));
                self.selected = Some(pos);
            }
            _ => {
                self.rules.push(Rule::new(config));
                self.selected = Some(self.rules.len() - 1);
            }
        }
        self.all_selected = false;
        self.editor.insert_at = None;
        self.editor.meta_target = None;
    }

    pub fn remove_selected(&mut self) {
        if self.all_selected {
            self.clear_all();
            return;
        }
        let Some(i) = self.selected else { return };
        if i < self.rules.len() {
            self.rules.remove(i);
            self.selected = if self.rules.is_empty() { None } else { Some(i.min(self.rules.len() - 1)) };
        }
    }

    pub fn clear_all(&mut self) {
        self.rules.clear();
        self.selected = None;
        self.all_selected = false;
    }

    pub fn duplicate_selected(&mut self) {
        let Some(i) = self.selected else { return };
        if let Some(mut cloned) = self.rules.get(i).cloned() {
            cloned.id = next_rule_id();
            let at = i + 1;
            self.rules.insert(at, cloned);
            self.selected = Some(at);
            self.all_selected = false;
        }
    }

    pub fn select_all(&mut self) {
        if !self.rules.is_empty() {
            self.all_selected = true;
            if self.selected.is_none() {
                self.selected = Some(0);
            }
        }
    }

    pub fn set_all_enabled(&mut self, enabled: bool) {
        for r in &mut self.rules {
            r.enabled = enabled;
        }
    }

    pub fn open_comment(&mut self, idx: usize) {
        if let Some(r) = self.rules.get(idx) {
            self.selected = Some(idx);
            self.all_selected = false;
            self.comment_edit = TextEdit::new(r.comment.clone());
            self.popup = Some(RulesPopup::Comment(idx));
            self.stack_menu = None;
        }
    }

    pub fn export_rules_text(&self) -> String {
        let mut lines = Vec::with_capacity(self.rules.len() + 1);
        lines.push(format!("#\t{}\t{}\t{}", t!("rules_rename.active"), t!("common.rule"), t!("common.instruction")));
        for (i, r) in self.rules.iter().enumerate() {
            let mark = if r.enabled { "[x]" } else { "[ ]" };
            let cmt = if r.comment.trim().is_empty() {
                String::new()
            } else {
                format!(" // {}", r.comment.trim())
            };
            lines.push(format!("{}\t{mark}\t{}\t{}{cmt}", i + 1, r.config.kind().label(), r.summary()));
        }
        lines.join("\n")
    }

    pub fn move_selected(&mut self, delta: isize) {
        let Some(i) = self.selected else { return };
        let j = (i as isize + delta).clamp(0, self.rules.len().saturating_sub(1) as isize) as usize;
        if i != j && j < self.rules.len() {
            self.rules.swap(i, j);
            self.selected = Some(j);
            self.all_selected = false;
        }
    }

    pub fn move_rule(&mut self, from: usize, to: usize) {
        if from < self.rules.len() && to < self.rules.len() && from != to {
            let rule = self.rules.remove(from);
            self.rules.insert(to, rule);
            self.selected = Some(to);
            self.all_selected = false;
            self.hovered = None;
        }
    }
}
