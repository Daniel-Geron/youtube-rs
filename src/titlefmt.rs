//! Title capitalization as DeArrow does it by default: Title Case (or Sentence case), with
//! shouting calmed down, short joining words in lowercase, acronyms, brand names and numbers
//! left alone, emoji and "fancy" Unicode letters cleaned up, and "!!!" / "???" trimmed.
//!
//! Written for this app (DeArrow's own formatter is GPL). Only letters that have a case
//! change, so Hebrew, Arabic or Japanese titles stay as they are.

use crate::store::TitleFormat;

/// `title` as `how` says. In DeArrow's titles a leading `>` marks a word whose capitals must
/// stay; the marks are dropped.
pub fn format(title: &str, how: TitleFormat) -> String {
    if how == TitleFormat::Off {
        return title.split_whitespace().map(unmark).collect::<Vec<_>>().join(" ");
    }
    let cleaned = clean_symbols(title);
    let words: Vec<&str> = if cleaned.split_whitespace().next().is_some() { cleaned.split_whitespace().collect() } else { title.split_whitespace().collect() };
    if words.is_empty() {
        return String::new();
    }
    let shouting = words.iter().filter(|w| is_caps(w)).count() * 2 > words.len();
    let titled = is_title_case(&words);
    let out: Vec<String> = (0..words.len())
        .map(|i| {
            let cx = Cx { words: &words, i, shouting, titled, sentence: how == TitleFormat::SentenceCase };
            word(words[i], &cx, Part::Whole)
        })
        .collect();
    trim_punctuation(&out)
}

/// Which part of a hyphenated word ("Up-to-Date") this is.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Whole,
    First,
    Middle,
    Last,
}

/// Where a word is in its title.
struct Cx<'a> {
    words: &'a [&'a str],
    i: usize,
    /// most words are in capitals
    shouting: bool,
    /// the title was written in Title Case
    titled: bool,
    sentence: bool,
}

impl Cx<'_> {
    fn starts_sentence(&self) -> bool {
        self.i == 0 || is_break(self.words[self.i - 1])
    }
    fn ends_sentence(&self) -> bool {
        let w = self.words[self.i];
        self.i + 1 == self.words.len() || (ends_with_break(w)) || self.words.get(self.i + 1).is_some_and(|n| is_delimiter(n))
    }
    /// Capitals can be believed (an acronym, not shouting) when the title and the words around
    /// aren't in capitals.
    fn trust_caps(&self) -> bool {
        let caps = |j: Option<usize>| j.and_then(|j| self.words.get(j)).is_some_and(|w| is_caps(w) && known(w).is_none());
        !self.shouting && !caps(self.i.checked_sub(1)) && !caps(Some(self.i + 1))
    }
}

/// One word, or one part of a hyphenated one.
fn word(w: &str, cx: &Cx, part: Part) -> String {
    if let Some(rest) = w.strip_prefix('>').filter(|r| !r.is_empty()) {
        return rest.to_string();
    }
    if keep_as_is(w) {
        return w.to_string();
    }
    if let Some(k) = known(w) {
        return k;
    }
    // hyphenated or slashed: each part on its own ("Hands-On", "AC/DC", "Up-to-Date")
    if part == Part::Whole {
        if let Some(parts) = split_compound(w) {
            let n = parts.iter().filter(|p| **p != "-" && **p != "/").count();
            let mut out = String::new();
            let mut k = 0;
            for p in parts {
                if p == "-" || p == "/" {
                    out.push_str(p);
                } else {
                    out.push_str(&word(p, cx, if k == 0 { Part::First } else if k + 1 == n { Part::Last } else { Part::Middle }));
                    k += 1;
                }
            }
            return out;
        }
    }
    if is_i(w) {
        return capitalize(w);
    }
    if is_dotted(w) || (is_mixed(w) && !is_caps(w)) {
        return w.to_string();
    }
    if is_caps(w) && cx.trust_caps() && (acronym_like(w) || (cx.sentence && !cx.titled && letter_count(w) == 1)) {
        return w.to_string();
    }
    let start = matches!(part, Part::Whole | Part::First) && cx.starts_sentence();
    if cx.sentence {
        if start {
            capitalize(w)
        } else if !cx.titled && !cx.shouting && starts_upper(w) && !is_caps(w) {
            // capitalized in a title that isn't Title Case: probably a name
            w.to_string()
        } else {
            w.to_lowercase()
        }
    } else {
        // the last part of "Hands-On" is capitalized like the end of a sentence
        let end = part == Part::Last || (part == Part::Whole && cx.ends_sentence());
        if !start && !end && is_small(w) { w.to_lowercase() } else { capitalize(w) }
    }
}

fn unmark(w: &str) -> &str {
    w.strip_prefix('>').filter(|r| !r.is_empty()).unwrap_or(w)
}

/// The word without the punctuation around it.
fn core(w: &str) -> &str {
    w.trim_matches(|c: char| !c.is_alphanumeric())
}

fn letter_count(w: &str) -> usize {
    w.chars().filter(|c| c.is_alphabetic()).count()
}

/// Has a letter with case and no lowercase ones: "WOW", "HANDS-ON".
fn is_caps(w: &str) -> bool {
    w.chars().any(char::is_uppercase) && !w.chars().any(char::is_lowercase) && !is_dotted(w)
}

fn starts_upper(w: &str) -> bool {
    w.chars().find(|c| c.is_alphabetic()).is_some_and(char::is_uppercase)
}

/// A capital after the first letter, and lowercase letters too: "iPhone", "McDonald's".
fn is_mixed(w: &str) -> bool {
    let mut letters = w.chars().filter(|c| c.is_alphabetic());
    letters.next();
    letters.any(char::is_uppercase) && w.chars().any(char::is_lowercase)
}

/// "U.S.A.", "e.g."
fn is_dotted(w: &str) -> bool {
    let c = w.trim_start_matches(|c: char| !c.is_alphanumeric()).trim_end_matches([',', ';', ':', ')', ']', '"', '\'']);
    let chars: Vec<char> = c.chars().collect();
    chars.len() >= 3 && chars.chunks(2).all(|p| p[0].is_alphabetic() && p.get(1).is_none_or(|d| *d == '.')) && chars[1] == '.'
}

/// "I", "I'm", "I've", "I'll", "I'd"
fn is_i(w: &str) -> bool {
    let c = core(w).to_lowercase();
    c == "i" || ["i'm", "i've", "i'll", "i'd", "i’m", "i’ve", "i’ll", "i’d"].contains(&c.as_str())
}

/// Links, hashtags, @handles, subreddits and anything with a digit ("4K", "60fps", "PS5", "3rd").
fn keep_as_is(w: &str) -> bool {
    let lower = w.to_lowercase();
    lower.contains("://")
        || lower.starts_with("www.")
        || (w.starts_with('#') && !is_caps(w))
        || w.starts_with('@')
        || lower.starts_with("r/")
        || lower.starts_with("u/")
        || w.chars().any(|c| c.is_ascii_digit())
}

/// Two or three capitals that aren't a shouted everyday word ("NBA", not "WOW").
fn acronym_like(w: &str) -> bool {
    let n = letter_count(w);
    (2..=3).contains(&n) && !EVERYDAY.contains(&core(w).to_lowercase().as_str())
}

fn is_small(w: &str) -> bool {
    SMALL.contains(&core(w).to_lowercase().as_str())
}

/// Brand names and acronyms written their own way, whatever case the title has them in.
fn known(w: &str) -> Option<String> {
    let c = core(w);
    if c.is_empty() {
        return None;
    }
    let lower = c.to_lowercase();
    let canon = KNOWN.iter().find(|k| k.to_lowercase() == lower)?;
    let start = w.find(c)?;
    Some(format!("{}{canon}{}", &w[..start], &w[start + c.len()..]))
}

/// "Hands-On" → ["Hands", "-", "On"]; None for a plain word (or a dash between spaces).
fn split_compound(w: &str) -> Option<Vec<&str>> {
    let inner = |i: usize| i > 0 && i + 1 < w.len();
    if !w.char_indices().any(|(i, c)| (c == '-' || c == '/') && inner(i)) {
        return None;
    }
    let mut parts = vec![];
    let mut last = 0;
    for (i, c) in w.char_indices() {
        if (c == '-' || c == '/') && inner(i) {
            parts.push(&w[last..i]);
            parts.push(&w[i..i + 1]);
            last = i + 1;
        }
    }
    parts.push(&w[last..]);
    Some(parts.into_iter().filter(|p| !p.is_empty()).collect())
}

/// Uppercase first letter, the rest lowercase.
fn capitalize(w: &str) -> String {
    let mut out = String::with_capacity(w.len());
    let mut done = false;
    for c in w.chars() {
        if !done && c.is_alphabetic() {
            out.extend(c.to_uppercase());
            done = true;
        } else if done {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// A word on its own that separates parts of a title: "-", "|", ":"...
fn is_delimiter(w: &str) -> bool {
    matches!(w, "-" | "–" | "—" | "|" | ":" | "~" | "•" | "·" | "/" | "+" | "&")
}

fn ends_with_break(w: &str) -> bool {
    w.ends_with([':', '.', '?', '!']) && !is_dotted(w) && !ABBREVIATIONS.contains(&core(w).to_lowercase().as_str())
}

/// After this word a new sentence starts.
fn is_break(w: &str) -> bool {
    (is_delimiter(w) && w != "&" && w != "+") || ends_with_break(w)
}

/// Written in Title Case: no longer word after the first starts in lowercase.
fn is_title_case(words: &[&str]) -> bool {
    let mut capitals = 0;
    for (i, w) in words.iter().enumerate() {
        if is_mixed(w) || known(w).is_some() {
            continue;
        }
        if starts_upper(w) {
            capitals += 1;
        } else if i > 0 && letter_count(w) > 3 && w.chars().next().is_some_and(char::is_alphabetic) && !is_small(w) && !is_caps(w) {
            return false;
        }
    }
    capitals > 0
}

/// "Wow!!! This" → "Wow. This", "Really???" → "Really?", and nothing shouted at the end.
fn trim_punctuation(words: &[String]) -> String {
    let mut out: Vec<String> = vec![];
    for (i, w) in words.iter().enumerate() {
        let last = i + 1 == words.len();
        let bare = w.trim_end_matches(['!', '?', '.', '‼', '⁉']);
        let tail = &w[bare.len()..];
        let question = tail.contains(['?', '⁉']);
        let bang = tail.contains(['!', '‼']);
        let w = if tail.is_empty() || bare.is_empty() || is_dotted(w) {
            w.clone()
        } else if question {
            format!("{bare}?")
        } else if last {
            bare.to_string()
        } else if bang {
            if words.get(i + 1).is_some_and(|n| is_delimiter(n)) { bare.to_string() } else { format!("{bare}.") }
        } else {
            w.clone()
        };
        out.push(w);
    }
    out.join(" ")
}

/// Emoji out, and "fancy" letters (𝐁𝐎𝐋𝐃, ⓒⓘⓡⓒⓛⓔⓓ, ｆｕｌｌｗｉｄｔｈ) to plain ones.
fn clean_symbols(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        if let Some(p) = plain(c) {
            out.push(p);
        } else if c == '‼' {
            out.push_str("!!");
        } else if c == '⁉' {
            out.push_str("?!");
        } else if is_emoji(c) {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn plain(c: char) -> Option<char> {
    let cp = c as u32;
    let letter = |i: u32| char::from_u32(if i < 26 { 'A' as u32 + i } else { 'a' as u32 + i - 26 });
    match cp {
        // Mathematical Alphanumeric Symbols: 13 alphabets of A–Z a–z, then 5 sets of digits
        0x1D400..=0x1D6A3 => letter((cp - 0x1D400) % 52),
        0x1D7CE..=0x1D7FF => char::from_u32('0' as u32 + (cp - 0x1D7CE) % 10),
        // fullwidth ASCII
        0xFF01..=0xFF5E => char::from_u32(cp - 0xFEE0),
        0x24B6..=0x24CF => char::from_u32('A' as u32 + cp - 0x24B6),
        0x24D0..=0x24E9 => char::from_u32('a' as u32 + cp - 0x24D0),
        0x249C..=0x24B5 => char::from_u32('a' as u32 + cp - 0x249C),
        // squared, negative circled and negative squared capitals
        0x1F130..=0x1F149 => char::from_u32('A' as u32 + cp - 0x1F130),
        0x1F150..=0x1F169 => char::from_u32('A' as u32 + cp - 0x1F150),
        0x1F170..=0x1F189 => char::from_u32('A' as u32 + cp - 0x1F170),
        _ => match c {
            // letters the math alphabets borrow from Letterlike Symbols
            'ℎ' => Some('h'),
            'ℯ' => Some('e'),
            'ℊ' => Some('g'),
            'ℴ' => Some('o'),
            'ℬ' => Some('B'),
            'ℰ' => Some('E'),
            'ℱ' => Some('F'),
            'ℋ' | 'ℌ' | 'ℍ' => Some('H'),
            'ℐ' | 'ℑ' => Some('I'),
            'ℒ' => Some('L'),
            'ℳ' => Some('M'),
            'ℛ' | 'ℜ' | 'ℝ' => Some('R'),
            'ℭ' | 'ℂ' => Some('C'),
            'ℨ' | 'ℤ' => Some('Z'),
            'ℕ' => Some('N'),
            'ℙ' => Some('P'),
            'ℚ' => Some('Q'),
            _ => None,
        },
    }
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1F0FF | 0x1F1E6..=0x1F1FF | 0x1F300..=0x1FAFF
        | 0x2600..=0x27BF | 0x2B05..=0x2B07 | 0x2B1B | 0x2B1C | 0x2B50 | 0x2B55
        | 0x231A | 0x231B | 0x23E9..=0x23FA | 0x2934 | 0x2935 | 0x3030 | 0x303D | 0x3297 | 0x3299
        | 0xFE0E | 0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F)
}

/// Joining words that stay lowercase inside a title.
/// ("up", "off" and "out" are left out: they're usually part of a verb, as in "Give You Up".)
const SMALL: &[&str] = &["a", "an", "the", "and", "but", "or", "nor", "for", "so", "yet", "as", "at", "by", "in", "of", "on", "per", "to", "via", "vs", "v", "with", "from", "into", "onto", "than"];

/// Everyday words that are two or three letters long, so in capitals they're shouting.
const EVERYDAY: &[&str] = &[
    "a", "i", "an", "the", "and", "but", "or", "for", "so", "yet", "as", "at", "by", "in", "of", "off", "on", "to", "up", "is", "it", "its", "be", "do", "go", "no",
    "not", "yes", "new", "old", "big", "bad", "hot", "top", "all", "any", "are", "was", "has", "had", "can", "did", "get", "got", "how", "why", "who", "you", "our",
    "out", "now", "one", "two", "six", "ten", "wow", "my", "me", "we", "he", "she", "him", "her", "his", "man", "men", "day", "way", "war", "win", "won", "run",
    "ran", "see", "saw", "eat", "ate", "bye", "hey", "hi", "oh", "end", "fun", "fan", "boy", "guy", "car", "cat", "dog", "god", "job", "lie", "key", "sky", "sea",
    "sun", "art", "act", "age", "air", "box", "cut", "die", "dry", "fly", "fix", "joy", "law", "let", "low", "mad", "mom", "dad", "pay", "put", "red", "sad",
    "say", "set", "sit", "tea", "try", "use", "via", "vs", "far", "few", "own", "off", "too", "ago", "yet", "ask", "buy", "sell", "kid", "pro", "max", "mini",
];

/// Words ending in a dot that don't end a sentence.
const ABBREVIATIONS: &[&str] = &["vs", "v", "mr", "mrs", "ms", "dr", "st", "ft", "feat", "vol", "ep", "pt", "no", "jr", "sr", "inc", "ltd", "etc", "approx", "prof"];

/// Spelled their own way.
const KNOWN: &[&str] = &[
    "iPhone", "iPad", "iPod", "iOS", "iPadOS", "macOS", "MacBook", "iMac", "AirPods", "YouTube", "TikTok", "PlayStation", "Xbox", "MrBeast", "ChatGPT", "OpenAI",
    "SpaceX", "LinkedIn", "GitHub", "JavaScript", "TypeScript", "PowerPoint", "WhatsApp", "PayPal", "eBay", "McDonald's", "McDonalds", "NASA", "NVIDIA", "ASMR",
    "HDMI", "NATO", "FIFA", "UEFA", "LGBT", "LGBTQ", "OLED", "AMOLED", "IMAX", "NCAA", "ESPN", "MKBHD", "LEGO", "USSR", "ADHD", "IKEA", "ASUS", "NASCAR", "SWAT",
    "DLSS", "UNESCO", "NYPD", "COVID", "WWII", "DIY", "FAQ", "UFC", "WWE", "NBA", "NFL", "NHL", "MLB", "GTA", "RPG", "FPS", "PC", "TV", "USA", "UK", "AI", "VR",
    "CPU", "GPU", "SSD", "RTX", "AMD", "HDR", "USB", "API", "BBC", "CNN", "HBO", "FBI", "CIA", "NSA", "CEO", "DJ", "MVP", "UFO", "POV", "ASAP", "OK", "LOL", "OMG",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn tc(t: &str) -> String {
        format(t, TitleFormat::TitleCase)
    }
    fn sc(t: &str) -> String {
        format(t, TitleFormat::SentenceCase)
    }

    #[test]
    fn title_case() {
        assert_eq!(tc("I BOUGHT THE WORLD'S LARGEST MYSTERY BOX!!!"), "I Bought the World's Largest Mystery Box");
        assert_eq!(tc("the best iphone 15 review: is it worth it?"), "The Best iPhone 15 Review: Is It Worth It?");
        assert_eq!(tc("How NASA built the James Webb telescope"), "How NASA Built the James Webb Telescope");
        assert_eq!(tc("hands-on with the new pixel"), "Hands-On with the New Pixel");
        assert_eq!(tc("Me at the zoo"), "Me at the Zoo");
        assert_eq!(tc("Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film"), "Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film");
        assert_eq!(tc("Rick Astley - Never Gonna Give You Up (Official Music Video)"), "Rick Astley - Never Gonna Give You Up (Official Music Video)");
        assert_eq!(tc("WOW!!! This is AMAZING"), "Wow. This Is Amazing");
        assert_eq!(tc("Why is the NBA so popular???"), "Why Is the NBA so Popular?");
        assert_eq!(tc("what to look out for"), "What to Look Out For");
        assert_eq!(tc("wait... what happened"), "Wait... What Happened");
        assert_eq!(tc("an up-to-date guide to USB-C"), "An Up-to-Date Guide to USB-C");
        assert_eq!(tc("Mac vs PC"), "Mac vs PC");
    }

    #[test]
    fn sentence_case() {
        assert_eq!(sc("The Best iPhone 15 Review: Is It Worth It?"), "The best iPhone 15 review: Is it worth it?");
        assert_eq!(sc("I tried living like Steve Jobs for a week"), "I tried living like Steve Jobs for a week");
        assert_eq!(sc("THIS CHANGES EVERYTHING"), "This changes everything");
    }

    #[test]
    fn cleans_symbols() {
        assert_eq!(tc("Morning routine 🌅☕ (2025)"), "Morning Routine (2025)");
        assert_eq!(tc("𝐁𝐄𝐒𝐓 moments ever"), "Best Moments Ever");
        assert_eq!(tc("🔥🔥🔥"), "🔥🔥🔥");
    }

    #[test]
    fn leaves_other_scripts_and_marks() {
        assert_eq!(tc("שיר חדש - 2025"), "שיר חדש - 2025");
        assert_eq!(tc(">iPhone review: the >USB-C one"), "iPhone Review: The USB-C One");
        assert_eq!(format(">iPhone review", TitleFormat::Off), "iPhone review");
        assert_eq!(format("KEEP IT!!!", TitleFormat::Off), "KEEP IT!!!");
    }
}
