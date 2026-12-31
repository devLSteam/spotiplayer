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

/// A word and when it is sung, counted from the start of the song, or from that
/// of its line where it says so.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    /// Whether a space follows.
    pub spaced: bool,
    pub start_ms: u32,
    pub length_ms: u32,
}

/// A word as somebody else wrote it down, with the time it is really sung.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Sung {
    pub text: String,
    pub start_ms: u32,
    pub end_ms: u32,
}

/// Guesses when the words of a line are sung, counted from its start, as
/// Spotify only tells when lines begin. Words with more syllables take longer,
/// and so do commas and the end. Empty if the words cannot be shown one by one.
fn guess_words(text: &str, line_ms: Option<u32>) -> Vec<Word> {
    /// Nobody sings slower than this for a whole line; the rest is a pause.
    const SLOWEST: f32 = 430.0;
    const USUAL: f32 = 300.0;
    let right_to_left =
        |c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}');
    if text.chars().any(right_to_left) {
        return Vec::new();
    }
    let parts = parts(text);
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

/// What is shown one by one, and whether a space follows.
fn parts(text: &str) -> Vec<(String, bool)> {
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
    parts
}

/// Written without spaces and sung one by one.
fn ideograph(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
}

/// What two people write alike: small letters without any signs.
fn plain(word: &str) -> Vec<char> {
    let letters = word.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// How sure it is that both are the same word, from 0 to 1.
fn alike(a: &[char], b: &[char]) -> f32 {
    if a == b {
        return 1.0;
    }
    // Such as "goin'" and "going".
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let longest = a.len().max(b.len());
    if same >= 3 && same + 2 >= longest {
        0.6
    } else {
        0.0
    }
}

/// A part of a line of the lyrics on the way to its time.
struct Place {
    line: usize,
    plain: Vec<char>,
    guess_ms: u32,
}

/// Words further apart in time are not the same, just written alike.
const FAR_MS: u32 = 5000;

/// Which of the timed words each place belongs to. Both keep their order.
fn pair(places: &[Place], heard: &[(Vec<char>, u32, u32)]) -> Vec<Option<usize>> {
    let (rows, columns) = (places.len() + 1, heard.len() + 1);
    let mut best = vec![0.0f32; rows * columns];
    let score = |row: usize, column: usize| {
        let (place, (plain, start, _)) = (&places[row], &heard[column]);
        let apart = place.guess_ms.abs_diff(*start);
        if apart > FAR_MS {
            return 0.0;
        }
        // The nearest of several, as in a chorus.
        alike(&place.plain, plain) * (1.0 - 0.5 * apart as f32 / FAR_MS as f32)
    };
    for row in 1..rows {
        for column in 1..columns {
            let both = score(row - 1, column - 1);
            let paired = best[(row - 1) * columns + column - 1] + both;
            let above = best[(row - 1) * columns + column];
            let left = best[row * columns + column - 1];
            best[row * columns + column] = match both > 0.0 {
                true => paired.max(above).max(left),
                false => above.max(left),
            };
        }
    }
    let mut pairs = vec![None; places.len()];
    let (mut row, mut column) = (rows - 1, columns - 1);
    while row > 0 && column > 0 {
        let here = best[row * columns + column];
        if here == best[(row - 1) * columns + column] {
            row -= 1;
        } else if here == best[row * columns + column - 1] {
            column -= 1;
        } else {
            (row, column) = (row - 1, column - 1);
            pairs[row] = Some(column);
        }
    }
    pairs
}

/// The words of all lines, and how many of the lines have real times. Those
/// that nobody wrote down are guessed. Lines begin with their first word then,
/// as Spotify is often some tenths of a second off.
pub fn time_words(lines: &mut [Line], sung: &[Sung]) -> (Vec<Vec<Word>>, usize) {
    let texts = lines.iter().filter(|line| !line.text.is_empty());
    let (count, first) = (texts.clone().count(), texts.clone().next());
    let begins = first.and_then(|line| line.start_ms);
    let apart = begins.zip(sung.first()).map(|(line, word)| {
        // Another version of the song may just begin much later.
        i64::from(line) - i64::from(word.start_ms)
    });
    let before = lines.to_vec();
    let (words, real) = follow(lines, sung);
    let Some(apart) = apart.filter(|apart| real * 4 < count && apart.abs() > 2000) else {
        return (words, real);
    };
    let moved = |ms: u32| (i64::from(ms) + apart).max(0) as u32;
    let sung: Vec<Sung> = sung
        .iter()
        .map(|word| Sung {
            text: word.text.clone(),
            start_ms: moved(word.start_ms),
            end_ms: moved(word.end_ms),
        })
        .collect();
    let mut other = before;
    match follow(&mut other, &sung) {
        (words, more) if more > real => {
            lines.clone_from_slice(&other);
            (words, more)
        }
        _ => (words, real),
    }
}

fn follow(lines: &mut [Line], sung: &[Sung]) -> (Vec<Vec<Word>>, usize) {
    let next_start = |lines: &[Line], n: usize| lines.get(n + 1).and_then(|next| next.start_ms);
    let mut words: Vec<Vec<Word>> = Vec::with_capacity(lines.len());
    for (n, line) in lines.iter().enumerate() {
        let start = line.start_ms.unwrap_or(0);
        let length = next_start(lines, n).map(|next| next.saturating_sub(start));
        let mut guessed = guess_words(&line.text, length.filter(|_| line.start_ms.is_some()));
        guessed.iter_mut().for_each(|word| word.start_ms += start);
        words.push(guessed);
    }
    if sung.is_empty() || lines.iter().any(|line| line.start_ms.is_none()) {
        return (words, 0);
    }
    let mut heard = Vec::new();
    for word in sung {
        let parts = parts(&word.text);
        let each = word.end_ms.saturating_sub(word.start_ms) / parts.len().max(1) as u32;
        for (n, (part, _)) in parts.iter().enumerate() {
            let start = word.start_ms + n as u32 * each;
            let plain = plain(part);
            if !plain.is_empty() {
                heard.push((plain, start, start + each));
            }
        }
    }
    let mut places = Vec::new();
    for (line, words) in words.iter().enumerate() {
        places.extend(words.iter().map(|word| Place {
            line,
            plain: plain(&word.text),
            guess_ms: word.start_ms,
        }));
    }
    // Nobody sings that much. It would take too much memory.
    if places.len().saturating_mul(heard.len()) > 16_000_000 {
        return (words, 0);
    }
    let pairs = pair(&places, &heard);
    let shift = shift(&places, &pairs, &heard);
    let mut real = 0;
    let mut first = 0;
    for n in 0..lines.len() {
        let count = words[n].len();
        let pairs = &pairs[first..first + count];
        let placed = &places[first..first + count];
        first += count;
        let letters = placed.iter().filter(|place| !place.plain.is_empty());
        let times: Vec<Option<(u32, u32)>> = pairs
            .iter()
            .map(|pair| {
                let (_, start, end) = &heard[(*pair)?];
                let moved = |ms: u32| (i64::from(ms) + shift).max(0) as u32;
                Some((moved(*start), moved(*end)))
            })
            .collect();
        let known = times.iter().flatten().count();
        if known == 0 || known * 10 < letters.count() * 6 || rushed(&times) {
            continue;
        }
        let start = lines[n].start_ms.unwrap_or(0);
        fill(&mut words[n], &times);
        real += 1;
        let begins = words[n][0].start_ms;
        let before = n.checked_sub(1).and_then(|n| lines[n].start_ms);
        let after = next_start(lines, n).unwrap_or(u32::MAX);
        if begins.abs_diff(start) < 1500 && begins < after && before.is_none_or(|b| b < begins) {
            lines[n].start_ms = Some(begins);
        }
    }
    (words, real)
}

/// How much later the song begins here than where the words were written down.
/// Small differences are those of the lines, as the words are more exact.
fn shift(places: &[Place], pairs: &[Option<usize>], heard: &[(Vec<char>, u32, u32)]) -> i64 {
    let mut apart = Vec::new();
    let mut line = None;
    for (place, pair) in places.iter().zip(pairs) {
        if line.replace(place.line) != Some(place.line) {
            // Only the first word of a line is not a guess.
            apart.extend(pair.map(|pair| i64::from(place.guess_ms) - i64::from(heard[pair].1)));
        }
    }
    apart.sort_unstable();
    let middle = apart.get(apart.len() / 2).copied().unwrap_or(0);
    if apart.len() >= 4 && middle.abs() > 400 {
        middle
    } else {
        0
    }
}

/// Some were timed by a machine that got lost, which then puts many words into
/// one moment.
fn rushed(times: &[Option<(u32, u32)>]) -> bool {
    let starts: Vec<u32> = times.iter().flatten().map(|(start, _)| *start).collect();
    let fast = starts
        .windows(2)
        .filter(|two| two[1] - two[0].min(two[1]) < 60);
    fast.count() * 3 > starts.len()
}

/// Gives the words of a line their times. The ones in between share what is
/// left there.
fn fill(words: &mut [Word], times: &[Option<(u32, u32)>]) {
    /// Held notes are that long, and what is longer is a pause.
    const LONGEST: u32 = 2000;
    const USUAL: u32 = 220;
    let known: Vec<usize> = (0..words.len()).filter(|n| times[*n].is_some()).collect();
    let mut starts: Vec<u32> = vec![0; words.len()];
    for (n, start) in starts.iter_mut().enumerate() {
        if let Some((known, _)) = times[n] {
            *start = known;
            continue;
        }
        let before = known.iter().rev().find(|k| **k < n);
        let after = known.iter().find(|k| **k > n);
        let time = |n: usize| times[n].unwrap_or_default();
        *start = match (before, after) {
            (Some(&a), Some(&b)) => {
                let (from, to) = (time(a).0, time(b).0);
                from + to.saturating_sub(from) * (n - a) as u32 / (b - a) as u32
            }
            (Some(&a), None) => {
                let (from, end) = time(a);
                end.min(from + LONGEST) + USUAL * (n - a - 1) as u32
            }
            (None, Some(&b)) => time(b).0.saturating_sub(USUAL * (b - n) as u32),
            (None, None) => 0,
        };
    }
    for n in 0..words.len() {
        let next = starts.get(n + 1).copied().unwrap_or(u32::MAX);
        let end = times[n].map_or(starts[n] + USUAL, |(_, end)| end).min(next);
        words[n].start_ms = starts[n];
        words[n].length_ms = end.saturating_sub(starts[n]).clamp(60, LONGEST);
    }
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

    fn line(start_ms: u32, text: &str) -> Line {
        Line {
            start_ms: Some(start_ms),
            text: text.into(),
        }
    }

    fn sung(words: &[(&str, u32, u32)]) -> Vec<Sung> {
        let word = |(text, start_ms, end_ms): &(&str, u32, u32)| Sung {
            text: (*text).into(),
            start_ms: *start_ms,
            end_ms: *end_ms,
        };
        words.iter().map(word).collect()
    }

    fn starts(words: &[Word]) -> Vec<u32> {
        words.iter().map(|word| word.start_ms).collect()
    }

    #[test]
    fn real_times_go_before_guesses() {
        let mut lines = [
            line(1000, "Singing in the rain"),
            line(5000, ""),
            line(6000, "Singing, just singing"),
            line(9000, "Nobody knows this one"),
        ];
        let known = sung(&[
            ("singin'", 1200, 2000),
            ("in", 2100, 2200),
            // "the" is missing.
            ("Rain!", 2900, 4500),
            ("Singing", 6100, 6500),
            ("just", 7000, 7300),
            ("singing", 7400, 8000),
        ]);
        let (words, real) = time_words(&mut lines, &known);
        assert_eq!(real, 2);
        assert_eq!(starts(&words[0]), [1200, 2100, 2500, 2900]);
        assert_eq!(words[0][3].length_ms, 1600);
        assert_eq!(words[0][0].text, "Singing");
        assert_eq!(starts(&words[2]), [6100, 7000, 7400]);
        // The line begins with its first word.
        assert_eq!(lines[0].start_ms, Some(1200));
        assert_eq!(words[3][0].start_ms, 9000);
        assert!(words[1].is_empty());
    }

    #[test]
    fn follows_a_longer_intro() {
        let texts = ["One day", "Two nights", "Three weeks", "Four years"];
        let mut lines: Vec<_> = (1..).zip(texts).map(|(n, t)| line(n * 4000, t)).collect();
        let mut known = Vec::new();
        for (n, text) in (1..).zip(texts) {
            let (one, two) = text.split_once(' ').unwrap();
            let start = n * 4000 + 20_000;
            known.extend(sung(&[
                (one, start, start + 400),
                (two, start + 500, start + 900),
            ]));
        }
        let (words, real) = time_words(&mut lines, &known);
        assert_eq!(real, 4);
        assert_eq!(starts(&words[3]), [16_000, 16_500]);
    }

    #[test]
    fn follows_another_beginning() {
        let texts = ["One day", "Two nights", "Three weeks", "Four years"];
        let mut lines: Vec<_> = (1..).zip(texts).map(|(n, t)| line(n * 4000, t)).collect();
        let mut known = Vec::new();
        for (n, text) in (1..).zip(texts) {
            let (one, two) = text.split_once(' ').unwrap();
            let start = n * 4000 - 1500;
            known.extend(sung(&[
                (one, start, start + 400),
                (two, start + 500, start + 900),
            ]));
        }
        let (words, real) = time_words(&mut lines, &known);
        assert_eq!(real, 4);
        assert_eq!(starts(&words[2]), [12_000, 12_500]);
    }

    #[test]
    fn guesses_where_the_times_make_no_sense() {
        let text = "all of it at once";
        let mut lines = [line(1000, text), line(4000, "夜の街")];
        let known: Vec<_> = (0..)
            .zip(text.split(' '))
            .map(|(n, word)| (word, 1000 + n * 10, 1010 + n * 10))
            .chain([("夜の街", 4000, 5500)])
            .collect();
        let (words, real) = time_words(&mut lines, &sung(&known));
        assert_eq!(real, 1);
        assert!(words[0][4].start_ms > 1500);
        assert_eq!(starts(&words[1]), [4000, 4500, 5000]);
        // Without times of the lines, there is nothing to follow.
        let mut plain = [Line {
            start_ms: None,
            text: text.into(),
        }];
        assert_eq!(time_words(&mut plain, &sung(&known)).1, 0);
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
