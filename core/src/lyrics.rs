//! Lyrics as Spotify shows them.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Lyrics {
    /// In the LRC format if `synced`, plain lines otherwise.
    pub text: String,
    pub synced: bool,
}

/// A line to sing along with.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Line {
    /// `None` if the lyrics are not synced.
    pub start_ms: Option<u32>,
    pub text: String,
}

/// A word and when it is sung, counted from the start of its line.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    /// Whether a space follows.
    pub spaced: bool,
    pub start_ms: u32,
    pub length_ms: u32,
}

/// Guesses when the words of a line are sung, as Spotify only tells when lines
/// begin. Words with more syllables take longer, and so do commas and the end.
/// Empty if the words cannot be shown one by one.
pub fn guess_words(text: &str, line_ms: Option<u32>) -> Vec<Word> {
    /// Nobody sings slower than this for a whole line; the rest is a pause.
    const SLOWEST: f32 = 430.0;
    const USUAL: f32 = 300.0;
    let right_to_left =
        |c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}');
    if text.chars().any(right_to_left) {
        return Vec::new();
    }
    let mut parts: Vec<(String, bool)> = Vec::new();
    for word in text.split_whitespace() {
        let mut open = false;
        for c in word.chars() {
            // Punctuation stays with what is before it.
            match parts.last_mut() {
                Some((part, _))
                    if open
                        && !(ideograph(c)
                            || part.chars().any(ideograph) && c.is_alphanumeric()) =>
                {
                    part.push(c)
                }
                _ => parts.push((c.into(), false)),
            }
            open = true;
        }
        if let Some((_, spaced)) = parts.last_mut() {
            *spaced = true;
        }
    }
    // These would not fit into a line.
    if parts.iter().any(|(part, _)| part.chars().count() > 22) {
        return Vec::new();
    }
    let last = parts.len().saturating_sub(1);
    let weigh = |(i, (part, _)): (usize, &(String, bool))| {
        let held = if i == last { 1.4 } else { 1.0 };
        let pause = match part.chars().last() {
            Some(',' | ';' | ':') => 0.5,
            Some('.' | '!' | '?' | '…') => 0.8,
            _ => 0.0,
        };
        let sung = (0.4 + syllables(part) as f32) * held;
        (sung, if i == last { 0.0 } else { pause })
    };
    let weights: Vec<(f32, f32)> = parts.iter().enumerate().map(weigh).collect();
    let total: f32 = weights.iter().map(|(sung, pause)| sung + pause).sum();
    let each = match line_ms {
        // Singers breathe before the next line.
        Some(ms) => (ms as f32 * 0.94 / total.max(1.0)).min(SLOWEST),
        None => USUAL,
    };
    let mut at = 0.0;
    let timed = parts
        .into_iter()
        .zip(weights)
        .map(|((text, spaced), (sung, pause))| {
            let start = at;
            at += (sung + pause) * each;
            Word {
                text,
                spaced,
                start_ms: start as u32,
                length_ms: (sung * each) as u32,
            }
        });
    timed.collect()
}

/// Written without spaces and sung one by one.
fn ideograph(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
}

/// Roughly, by counting groups of vowels.
fn syllables(word: &str) -> usize {
    const VOWELS: &str = "aeiouyàáâãäåæèéêëìíîïòóôõöøœùúûüýÿąęıőűаеёиоуыэюяіїєαεηιουωάέήίόύώ";
    let mut groups = 0;
    let mut inside = false;
    for c in word.to_lowercase().chars() {
        let vowel = VOWELS.contains(c);
        groups += usize::from(vowel && !inside);
        inside = vowel;
    }
    // For scripts that are not known here, and numbers.
    let letters = word.chars().filter(|c| c.is_alphanumeric()).count();
    groups.max(letters.div_ceil(5)).max(1)
}

/// Reads only what is needed, so that other changes to the answer do not
/// matter. `None` without any words.
pub(crate) fn lines(json: &[u8]) -> Option<Vec<Line>> {
    let answer: Value = serde_json::from_slice(json).ok()?;
    let lyrics = &answer["lyrics"];
    let kind = lyrics["syncType"].as_str();
    let synced = matches!(kind, Some("LINE_SYNCED" | "SYLLABLE_SYNCED"));
    let line = |line: &Value| {
        // Sent as text, but a number would do as well.
        let start = &line["startTimeMs"];
        let ms = start.as_u64().or_else(|| start.as_str()?.parse().ok());
        Line {
            start_ms: synced.then_some(ms.unwrap_or(0) as u32),
            text: line["words"].as_str().unwrap_or_default().trim().into(),
        }
    };
    let lines: Vec<Line> = lyrics["lines"].as_array()?.iter().map(line).collect();
    lines
        .iter()
        .any(|line| !line.text.is_empty())
        .then_some(lines)
}

/// The lyrics as they are written into files.
pub(crate) fn to_file(lines: &[Line]) -> Lyrics {
    let mut text = String::new();
    for line in lines {
        if let Some(ms) = line.start_ms {
            let (minutes, seconds) = (ms / 60_000, ms / 1000 % 60);
            text += &format!("[{minutes:02}:{seconds:02}.{:02}]", ms % 1000 / 10);
        }
        text += &line.text;
        text.push('\n');
    }
    let synced = lines.iter().any(|line| line.start_ms.is_some());
    Lyrics { text, synced }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &[u8]) -> Option<Lyrics> {
        lines(json).map(|lines| to_file(&lines))
    }

    #[test]
    fn reads_lyrics() {
        let answer = |kind: &str| {
            format!(
                r#"{{"lyrics":{{"syncType":"{kind}","lines":[
                    {{"startTimeMs":"960","words":"One"}},
                    {{"startTimeMs":"83450","words":""}}]}}}}"#
            )
        };
        let synced = parse(answer("LINE_SYNCED").as_bytes()).unwrap();
        assert_eq!(synced.text, "[00:00.96]One\n[01:23.45]\n");
        assert!(synced.synced);
        let plain = parse(answer("UNSYNCED").as_bytes()).unwrap();
        assert_eq!(plain.text, "One\n\n");
        assert!(!plain.synced);
        let line = &lines(answer("LINE_SYNCED").as_bytes()).unwrap()[1];
        assert_eq!((line.start_ms, line.text.as_str()), (Some(83_450), ""));
        assert_eq!(parse(b"{}"), None);
        assert_eq!(parse(b"no json"), None);
        assert_eq!(parse(br#"{"lyrics":{"lines":[{"words":""}]}}"#), None);
    }

    #[test]
    fn guesses_when_words_are_sung() {
        let words = guess_words("Hum, wonderful engine", Some(3000));
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["Hum,", "wonderful", "engine"]);
        assert_eq!(words[0].start_ms, 0);
        assert!(words[1].length_ms > words[0].length_ms);
        // The comma is a pause.
        assert!(words[1].start_ms > words[0].start_ms + words[0].length_ms);
        let end = words[2].start_ms + words[2].length_ms;
        assert!((2700..=3000).contains(&end), "{end}");
        // A long wait after the line is not sung.
        let words = guess_words("Two words", Some(20_000));
        assert!(words[1].start_ms + words[1].length_ms < 2500);
    }

    #[test]
    fn splits_what_has_no_spaces() {
        let words = guess_words("夜の、街 ok", None);
        let texts: Vec<_> = words.iter().map(|w| (w.text.as_str(), w.spaced)).collect();
        assert_eq!(
            texts,
            [("夜", false), ("の、", false), ("街", true), ("ok", true)]
        );
        assert!(guess_words("", Some(1000)).is_empty());
        assert!(guess_words("ليل طويل", Some(1000)).is_empty());
        assert!(guess_words(&"a".repeat(40), Some(1000)).is_empty());
    }
}
