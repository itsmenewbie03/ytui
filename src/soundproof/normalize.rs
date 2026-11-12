use std::sync::OnceLock;

use regex_lite::Regex;

fn topic_suffix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s*-\s*topic$").expect("valid topic regex"))
}

fn whitespace_run() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("valid whitespace regex"))
}

fn credit_separator() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)\s*[,&]\s*|\s+(?:x|×|feat\.?|ft\.?|featuring|vs\.?)\s+"#)
            .expect("valid separator regex")
    })
}

#[allow(dead_code)]
pub fn display_name(name: &str) -> String {
    let trimmed = name.trim();
    let without_topic = topic_suffix().replace(trimmed, "");
    whitespace_run()
        .replace_all(without_topic.trim(), " ")
        .into_owned()
}

pub fn artist_id_from_name(name: &str) -> String {
    let display = display_name(name);
    if display.is_empty() {
        return String::new();
    }
    let mut id = String::with_capacity(display.len());
    for ch in display.chars() {
        for lower in ch.to_lowercase() {
            if lower.is_whitespace() {
                id.push('-');
            } else {
                id.push(lower);
            }
        }
    }
    let mut collapsed = String::with_capacity(id.len());
    let mut prev_dash = false;
    for ch in id.chars() {
        if ch == '-' {
            if !prev_dash {
                collapsed.push('-');
            }
            prev_dash = true;
        } else {
            prev_dash = false;
            collapsed.push(ch);
        }
    }
    collapsed.trim_matches('-').to_owned()
}

pub fn split_artist_credit(credit: &str) -> Vec<String> {
    let display = display_name(credit);
    if display.is_empty() {
        return Vec::new();
    }
    credit_separator()
        .split(&display)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_topic_and_whitespace() {
        assert_eq!(display_name("  Taylor   Swift - Topic  "), "Taylor Swift");
        assert_eq!(artist_id_from_name("Taylor Swift"), "taylor-swift");
    }

    #[test]
    fn strips_only_trailing_topic_suffix() {
        assert_eq!(
            display_name("Artist - Topic - Live"),
            "Artist - Topic - Live"
        );
    }

    #[test]
    fn splits_common_credit_separators() {
        let parts = split_artist_credit("A, B & C feat. D x E");
        assert_eq!(parts, vec!["A", "B", "C", "D", "E"]);
    }

    #[test]
    fn keeps_band_joiners_intact() {
        let parts = split_artist_credit("Florence + the Machine and Guests");
        assert_eq!(parts, vec!["Florence + the Machine and Guests"]);
    }
}
