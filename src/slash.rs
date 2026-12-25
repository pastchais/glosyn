//! Lightweight composer slash commands (`/ja`, `/tech`, `/polish`, `/snip`, `/flash`, `/anki`, ...)
//! with strict leading-token matching so paths like `/usr/local/bin` never misfire,
//! and bounded iterative chain parsing without recursion or O(n²) string cloning.

use crate::config::Settings;
use crate::languages;

/// Maximum chained leading modifiers (e.g. `/ja /tech /polish ...`) accepted in
/// one submission to prevent pathological input chains from looping unboundedly.
pub const MAX_CHAIN_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlashAction {
    Snip,
    Ocr,
    Flash,
    Anki,
    Settings,
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashCommand<'a> {
    TargetLang {
        code: &'static str,
        label: &'static str,
        remainder: &'a str,
    },
    Style {
        code: String,
        label: String,
        remainder: &'a str,
    },
    Polish {
        remainder: &'a str,
    },
    Action(SlashAction),
}

/// Aggregated result of parsing a leading chain of up to `MAX_CHAIN_DEPTH`
/// slash modifiers in a single zero-copy pass over `&str`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlashChain<'a> {
    pub matched: bool,
    pub too_deep: bool,
    pub target_lang: Option<(&'static str, &'static str)>,
    pub style: Option<(String, String)>,
    pub polish: bool,
    pub action: Option<SlashAction>,
    pub remainder: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashSuggestion {
    pub trigger: String,
    pub label: String,
    pub takes_text: bool,
}

struct BuiltinSuggestion {
    trigger: &'static str,
    label: &'static str,
    takes_text: bool,
}

const BUILTIN_SUGGESTIONS: &[BuiltinSuggestion] = &[
    BuiltinSuggestion {
        trigger: "/en",
        label: "译为英语",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/zh",
        label: "译为中文",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/ja",
        label: "译为日语",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/ko",
        label: "译为韩语",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/auto",
        label: "自动方向",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/polish",
        label: "同语种润色",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/tech",
        label: "技术风格",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/natural",
        label: "地道口语",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/academic",
        label: "学术润色",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/explain",
        label: "语法解析",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/default",
        label: "恢复标准直译",
        takes_text: true,
    },
    BuiltinSuggestion {
        trigger: "/snip",
        label: "截图翻译",
        takes_text: false,
    },
    BuiltinSuggestion {
        trigger: "/ocr",
        label: "截图仅提字",
        takes_text: false,
    },
    BuiltinSuggestion {
        trigger: "/flash",
        label: "语境闪卡抽查",
        takes_text: false,
    },
    BuiltinSuggestion {
        trigger: "/anki",
        label: "同步生词到 Anki",
        takes_text: false,
    },
    BuiltinSuggestion {
        trigger: "/settings",
        label: "打开设置",
        takes_text: false,
    },
];

fn custom_style_trigger(style: &crate::config::CustomLlmStyle) -> Option<String> {
    let raw = if !style.short_label.trim().is_empty() {
        style.short_label.trim()
    } else {
        style.name.trim()
    };
    if raw.is_empty()
        || raw.contains('/')
        || raw.chars().any(char::is_whitespace)
        || style.prompt.trim().is_empty()
    {
        return None;
    }
    Some(format!("/{raw}"))
}

fn match_custom_style(token: &str, cfg: &Settings) -> Option<(String, String)> {
    for style in &cfg.custom_styles {
        if style.name.trim().is_empty() || style.prompt.trim().is_empty() {
            continue;
        }
        let short = style.short_label.trim();
        let name = style.name.trim();
        let matches_short = !short.is_empty()
            && !short.contains('/')
            && !short.chars().any(char::is_whitespace)
            && short.eq_ignore_ascii_case(token);
        let matches_name = !name.contains('/')
            && !name.chars().any(char::is_whitespace)
            && name.eq_ignore_ascii_case(token);
        if matches_short || matches_name {
            let code = style.code();
            let label = crate::translate::style_short_label(&code, cfg);
            return Some((code, label));
        }
    }
    None
}

/// Parse a single leading `/command [text]` from `raw` without copying `remainder`.
///
/// Only recognizes exact registered command names (or configured custom style
/// short labels/names) separated by whitespace or end of input, so Unix/URL
/// paths like `/usr/local/bin` or `/api/v1/users` return `None`.
pub fn parse<'a>(raw: &'a str, cfg: &Settings) -> Option<SlashCommand<'a>> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix('/')?;
    let (token, after) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if token.is_empty() || token.contains('/') {
        return None;
    }
    let lower = token.to_ascii_lowercase();

    match lower.as_str() {
        "auto" => Some(SlashCommand::TargetLang {
            code: "auto",
            label: languages::short_name("auto"),
            remainder: after,
        }),
        "zh" | "cn" => Some(SlashCommand::TargetLang {
            code: "zh-HANS",
            label: languages::short_name("zh-HANS"),
            remainder: after,
        }),
        "en" => Some(SlashCommand::TargetLang {
            code: "en",
            label: languages::short_name("en"),
            remainder: after,
        }),
        "ja" | "jp" => Some(SlashCommand::TargetLang {
            code: "ja",
            label: languages::short_name("ja"),
            remainder: after,
        }),
        "ko" | "kr" => Some(SlashCommand::TargetLang {
            code: "ko",
            label: languages::short_name("ko"),
            remainder: after,
        }),
        "fr" => Some(SlashCommand::TargetLang {
            code: "fr",
            label: languages::short_name("fr"),
            remainder: after,
        }),
        "de" => Some(SlashCommand::TargetLang {
            code: "de",
            label: languages::short_name("de"),
            remainder: after,
        }),
        "es" => Some(SlashCommand::TargetLang {
            code: "es",
            label: languages::short_name("es"),
            remainder: after,
        }),
        "ru" => Some(SlashCommand::TargetLang {
            code: "ru",
            label: languages::short_name("ru"),
            remainder: after,
        }),
        "polish" | "pol" => Some(SlashCommand::Polish { remainder: after }),
        "default" | "std" | "standard" => Some(SlashCommand::Style {
            code: "standard".into(),
            label: crate::translate::style_short_label("standard", cfg),
            remainder: after,
        }),
        "tech" | "technical" => Some(SlashCommand::Style {
            code: "technical".into(),
            label: crate::translate::style_short_label("technical", cfg),
            remainder: after,
        }),
        "academic" | "acad" => Some(SlashCommand::Style {
            code: "academic".into(),
            label: crate::translate::style_short_label("academic", cfg),
            remainder: after,
        }),
        "natural" | "nat" => Some(SlashCommand::Style {
            code: "natural".into(),
            label: crate::translate::style_short_label("natural", cfg),
            remainder: after,
        }),
        "explain" | "exp" => Some(SlashCommand::Style {
            code: "explain".into(),
            label: crate::translate::style_short_label("explain", cfg),
            remainder: after,
        }),
        "snip" if after.is_empty() => Some(SlashCommand::Action(SlashAction::Snip)),
        "ocr" if after.is_empty() => Some(SlashCommand::Action(SlashAction::Ocr)),
        "flash" if after.is_empty() => Some(SlashCommand::Action(SlashAction::Flash)),
        "anki" if after.is_empty() => Some(SlashCommand::Action(SlashAction::Anki)),
        "settings" | "set" if after.is_empty() => Some(SlashCommand::Action(SlashAction::Settings)),
        "clear" | "cls" if after.is_empty() => Some(SlashCommand::Action(SlashAction::Clear)),
        _ => match_custom_style(token, cfg).map(|(code, label)| SlashCommand::Style {
            code,
            label,
            remainder: after,
        }),
    }
}

/// Iteratively parse a chain of up to `MAX_CHAIN_DEPTH` leading slash commands
/// without recursion or repeated string allocations.
pub fn parse_chain<'a>(raw: &'a str, cfg: &Settings) -> SlashChain<'a> {
    let mut chain = SlashChain {
        remainder: raw.trim(),
        ..Default::default()
    };
    for step in 0..MAX_CHAIN_DEPTH {
        let Some(cmd) = parse(chain.remainder, cfg) else {
            break;
        };
        match cmd {
            SlashCommand::Action(action) => {
                // Only treat action commands as actions when standalone (not after modifiers).
                if step == 0 {
                    chain.matched = true;
                    chain.action = Some(action);
                    chain.remainder = "";
                }
                break;
            }
            SlashCommand::TargetLang {
                code,
                label,
                remainder,
            } => {
                chain.matched = true;
                chain.target_lang = Some((code, label));
                chain.remainder = remainder;
            }
            SlashCommand::Style {
                code,
                label,
                remainder,
            } => {
                chain.matched = true;
                chain.style = Some((code, label));
                chain.remainder = remainder;
            }
            SlashCommand::Polish { remainder } => {
                chain.matched = true;
                chain.polish = true;
                chain.remainder = remainder;
            }
        }
        if chain.remainder.is_empty() {
            break;
        }
    }
    if chain.matched
        && chain.action.is_none()
        && !chain.remainder.is_empty()
        && parse(chain.remainder, cfg).is_some()
    {
        chain.too_deep = true;
    }
    chain
}

/// Return up to `limit` matching command suggestions while the user is typing a
/// leading `/...` token (before any whitespace or secondary `/`).
pub fn suggestions(raw: &str, cfg: &Settings, limit: usize) -> Vec<SlashSuggestion> {
    let trimmed = raw.trim_start();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return Vec::new();
    };
    if rest.contains(char::is_whitespace) || rest.contains('/') {
        return Vec::new();
    }
    let needle = rest.to_lowercase();
    let mut out = Vec::with_capacity(limit);

    for item in BUILTIN_SUGGESTIONS {
        if out.len() >= limit {
            return out;
        }
        if item.trigger == "/flash" && !cfg.context_vocab_enabled {
            continue;
        }
        let body = item.trigger.trim_start_matches('/');
        if needle.is_empty() || body.starts_with(needle.as_str()) {
            out.push(SlashSuggestion {
                trigger: item.trigger.to_owned(),
                label: item.label.to_owned(),
                takes_text: item.takes_text,
            });
        }
    }
    for style in &cfg.custom_styles {
        if out.len() >= limit {
            break;
        }
        let Some(trigger) = custom_style_trigger(style) else {
            continue;
        };
        let body = trigger.trim_start_matches('/').to_lowercase();
        if (needle.is_empty() || body.starts_with(needle.as_str()))
            && !out
                .iter()
                .any(|existing| existing.trigger.eq_ignore_ascii_case(&trigger))
        {
            out.push(SlashSuggestion {
                trigger,
                label: format!("自定义 · {}", style.name.trim()),
                takes_text: true,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CustomLlmStyle;

    #[test]
    fn parses_language_style_polish_custom_and_action_commands() {
        let mut cfg = Settings::default();
        let legal = CustomLlmStyle {
            id: uuid::Uuid::new_v4(),
            name: "Legal".into(),
            short_label: "legal".into(),
            prompt: "Translate in formal legal prose.".into(),
        };
        let legal_code = legal.code();
        cfg.custom_styles.push(legal);

        assert_eq!(
            parse("/ja Hello world", &cfg),
            Some(SlashCommand::TargetLang {
                code: "ja",
                label: "日语",
                remainder: "Hello world",
            })
        );
        assert_eq!(
            parse("/TECH async trait", &cfg),
            Some(SlashCommand::Style {
                code: "technical".into(),
                label: "技术".into(),
                remainder: "async trait",
            })
        );
        assert_eq!(
            parse("/polish Make this clearer", &cfg),
            Some(SlashCommand::Polish {
                remainder: "Make this clearer",
            })
        );
        assert_eq!(
            parse("/legal Force majeure clause", &cfg),
            Some(SlashCommand::Style {
                code: legal_code,
                label: "legal".into(),
                remainder: "Force majeure clause",
            })
        );
        assert_eq!(
            parse("/flash", &cfg),
            Some(SlashCommand::Action(SlashAction::Flash))
        );
        assert_eq!(
            parse("/snip", &cfg),
            Some(SlashCommand::Action(SlashAction::Snip))
        );
        assert_eq!(
            parse("/anki", &cfg),
            Some(SlashCommand::Action(SlashAction::Anki))
        );
        assert_eq!(parse("/snip extra text", &cfg), None);
    }

    #[test]
    fn parse_chain_is_iterative_and_bounded_on_huge_chains() {
        let cfg = Settings::default();
        let chain = parse_chain("/ja /tech /polish hello", &cfg);
        assert!(chain.matched);
        assert_eq!(chain.target_lang, Some(("ja", "日语")));
        assert_eq!(chain.style, Some(("technical".into(), "技术".into())));
        assert!(chain.polish);
        assert_eq!(chain.remainder, "hello");

        // 500 repeated commands must terminate safely and flag `too_deep` instead of forwarding `/ja ...`.
        let huge = format!("{}hello", "/ja ".repeat(500));
        let bounded = parse_chain(&huge, &cfg);
        assert!(bounded.matched);
        assert!(bounded.too_deep);
        assert_eq!(bounded.target_lang, Some(("ja", "日语")));
        assert!(bounded.remainder.starts_with("/ja "));
    }

    #[test]
    fn ignores_unix_paths_and_urls() {
        let cfg = Settings::default();
        assert_eq!(parse("/usr/local/bin/glosyn", &cfg), None);
        assert_eq!(parse("/api/v1/users", &cfg), None);
        assert_eq!(parse("/en/docs/guide", &cfg), None);
        assert_eq!(parse("hello /ja world", &cfg), None);
    }

    #[test]
    fn suggestions_filter_leading_prefix_and_include_custom_styles() {
        let mut cfg = Settings {
            context_vocab_enabled: true,
            ..Default::default()
        };
        cfg.custom_styles.push(CustomLlmStyle {
            id: uuid::Uuid::new_v4(),
            name: "Legal".into(),
            short_label: "legal".into(),
            prompt: "Formal legal style".into(),
        });

        assert_eq!(suggestions("/", &cfg, 5).len(), 5);
        assert_eq!(
            suggestions("/te", &cfg, 5)
                .into_iter()
                .map(|s| s.trigger)
                .collect::<Vec<_>>(),
            vec!["/tech"]
        );
        assert_eq!(
            suggestions("/pol", &cfg, 5)
                .into_iter()
                .map(|s| s.trigger)
                .collect::<Vec<_>>(),
            vec!["/polish"]
        );
        assert_eq!(
            suggestions("/fl", &cfg, 5)
                .into_iter()
                .map(|s| s.trigger)
                .collect::<Vec<_>>(),
            vec!["/flash"]
        );
        assert_eq!(
            suggestions("/leg", &cfg, 5)
                .into_iter()
                .map(|s| s.trigger)
                .collect::<Vec<_>>(),
            vec!["/legal"]
        );
        assert!(suggestions("/ja hello", &cfg, 5).is_empty());
        assert!(suggestions("/usr/bin", &cfg, 5).is_empty());
    }
}
