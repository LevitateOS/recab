//! Which of two versions of a program is newer. A program's author writes them
//! as they like, so this answers only what is certain: numbers at the same
//! place are compared, and everything else is no answer.

use std::cmp::Ordering;

/// `version` in parts, each with the separator before it. `None` when it has a
/// character that gives the parts another meaning (`1:2.0`, `2.0~rc1`).
fn parts(version: &str) -> Option<Vec<(Option<char>, &str)>> {
    let mut parts = Vec::new();
    let (mut before, mut rest) = (None, version);
    while let Some(at) = rest.find(|c: char| !c.is_ascii_alphanumeric()) {
        let separator = rest[at..].chars().next()?;
        if !matches!(separator, '.' | '-' | '+' | '_' | ' ') {
            return None;
        }
        parts.push((before, &rest[..at]));
        before = Some(separator);
        rest = &rest[at + 1..];
    }
    parts.push((before, rest));
    parts.iter().all(|(_, part)| !part.is_empty()).then_some(parts)
}

/// A part as the letters before its number and that number without zeros in
/// front: `12`, `R11585`, `fc45`.
fn number(part: &str) -> Option<(&str, &str)> {
    let digits = part.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let is_number = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| {
        let letters = &part[..part.len() - digits.len()];
        (letters, digits.trim_start_matches('0'))
    })
}

/// A year, or a day written as one number.
fn is_date(number: &str) -> bool {
    matches!(number.len(), 4 | 8) && (number.starts_with("19") || number.starts_with("20"))
}

/// Whether `a` is certainly an older version than `b`.
pub(crate) fn is_older(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (parts(a), parts(b)) else {
        return false;
    };
    for (at, (a, b)) in a.iter().zip(&b).enumerate() {
        if a.0 != b.0 {
            return false;
        }
        if a.1 == b.1 {
            continue;
        }
        let (Some((of_a, a)), Some((of_b, b))) = (number(a.1), number(b.1)) else {
            return false;
        };
        // A program that went from numbers to dates, or back.
        if of_a != of_b || (at == 0 && is_date(a) != is_date(b)) {
            return false;
        }
        match a.len().cmp(&b.len()).then_with(|| a.cmp(b)) {
            Ordering::Equal => {}
            order => return order == Ordering::Less,
        }
    }
    // `1.2` before `1.2.1`. What a word or a dash adds (`1.2.rc1`, `1.2-1`) can
    // be before `1.2` as well as after it.
    b.iter()
        .skip(a.len())
        .take_while(|(before, _)| *before == Some('.'))
        .map_while(|(_, part)| number(part).filter(|(letters, _)| letters.is_empty()))
        .any(|(_, number)| !number.is_empty())
}
