//! Takes out what shouldn't be kept, let alone sent to a model: keys,
//! passwords, and ways to reach people.
//!
//! It works by what things look like, so it can miss a password that looks
//! like a word. It would rather take too much: a record of how someone
//! decides never needs any of this.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// What each pattern is replaced with, in the order they're tried: whole
/// blocks first, then things with a known shape, then anything that looks
/// random.
static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
            "[secret]",
        ),
        // user:password@ in an address.
        (r"(?i)\b([a-z][a-z0-9+.-]*://)[^\s/@:]*:[^\s/@]+@", "${1}[secret]@"),
        // Keys that say whose they are.
        (
            r"\b(?:sk|pk|rk)[-_][A-Za-z0-9_-]{12,}|\b(?:gh[pousr]_|github_pat_|glpat-|npm_|hf_|xox[a-z]-|shpat_|SG\.|sbp_|sb_secret_|dop_v1_|AIza|ya29\.|AGE-SECRET-KEY-)[A-Za-z0-9_.-]{8,}",
            "[secret]",
        ),
        (r"\b(?:AKIA|ASIA)[A-Z0-9]{12,}\b", "[secret]"),
        (r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}(?:\.[A-Za-z0-9_-]*)?", "[secret]"),
        (r"(?i)\b(bearer|basic)\s+[A-Za-z0-9+/=._~-]{12,}", "${1} [secret]"),
        // A password by its name: PASSWORD=…, "api_key": "…", --token ….
        (
            r#"(?i)\b([a-z0-9_.-]*(?:password|passwd|passphrase|secret|token|api[-_ ]?key|access[-_ ]?key|private[-_ ]?key|credential)s?)("?\s*[:=]\s*"?'?)[^\s"',;]+"#,
            "${1}${2}[secret]",
        ),
        (
            r"(?i)(--?(?:password|passwd|token|secret|api[-_]?key)[ =])\S+",
            "${1}[secret]",
        ),
        (
            r"(?i)\b(password|passphrase|passcode)( is | was )\S+",
            "${1}${2}[secret]",
        ),
        // People.
        (r"(?i)\b[a-z0-9._%+-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)+\b", "[email]"),
        (r"(?:\+\d{1,3}[ .-]?)?\(?\b\d{3}\)?[ .-]\d{3}[ .-]\d{4}\b", "[phone]"),
        // Card and account numbers.
        (r"\b\d(?:[ -]?\d){12,18}\b", "[number]"),
        (r"\b\d{3}-\d{2}-\d{4}\b", "[number]"),
    ]
    .into_iter()
    .map(|(pattern, with)| (Regex::new(pattern).expect("a valid pattern"), with))
    .collect()
});

/// Long runs of letters and digits, which may be a key of an unknown kind.
static RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/_=-]{28,}").expect("a valid pattern"));

/// `text` without anything that looks like a secret or a way to reach
/// someone.
pub fn removed(text: &str) -> String {
    let mut text = Cow::Borrowed(text);
    for (pattern, with) in PATTERNS.iter() {
        if let Cow::Owned(changed) = pattern.replace_all(&text, *with) {
            text = Cow::Owned(changed);
        }
    }
    RUN.replace_all(&text, |run: &regex::Captures<'_>| {
        if looks_random(&run[0]) {
            "[secret]".to_string()
        } else {
            run[0].to_string()
        }
    })
    .into_owned()
}

/// Whether a long run is a key rather than a path or a long name: some piece
/// of it between separators is long and mixes digits with letters all
/// through.
fn looks_random(run: &str) -> bool {
    run.split(['/', '-', '_', '=']).any(|piece| {
        let digits = piece.bytes().filter(u8::is_ascii_digit).count();
        let letters = piece.bytes().filter(u8::is_ascii_alphabetic).count();
        piece.len() >= 20 && digits >= 3 && letters >= 3
    })
}
