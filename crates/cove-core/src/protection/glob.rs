//! The glob of protection patterns.

/// Whether `text` matches `pattern`: `*` any characters except `/`, `**` any characters, `?` one character
/// except `/`; everything else matches itself.
#[must_use]
pub fn pattern_matches(pattern: &str, text: &str) -> bool {
    matches(
        &pattern.chars().collect::<Vec<_>>(),
        &text.chars().collect::<Vec<_>>(),
        false,
    )
}

/// Whether the status context `text` matches `pattern`: `*` any characters (also `/`), `?` one character.
pub(crate) fn matches_context(pattern: &str, text: &str) -> bool {
    matches(
        &pattern.chars().collect::<Vec<_>>(),
        &text.chars().collect::<Vec<_>>(),
        true,
    )
}

fn matches(pattern: &[char], text: &[char], star_crosses: bool) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => {
            let double = rest.first() == Some(&'*');
            let rest = if double {
                let skip = rest.iter().take_while(|c| **c == '*').count();
                &rest[skip..]
            } else {
                rest
            };
            let crosses = star_crosses || double;
            for used in 0..=text.len() {
                if matches(rest, &text[used..], star_crosses) {
                    return true;
                }
                if used < text.len() && text[used] == '/' && !crosses {
                    break;
                }
            }
            false
        }
        Some(('?', rest)) => match text.split_first() {
            Some((c, tail)) if star_crosses || *c != '/' => matches(rest, tail, star_crosses),
            _ => false,
        },
        Some((c, rest)) => match text.split_first() {
            Some((t, tail)) if t == c => matches(rest, tail, star_crosses),
            _ => false,
        },
    }
}

/// How specific a pattern is, as a sort key (larger: more specific): whether it has no wildcard, the number
/// of characters that are not wildcards, the fewer wildcard characters the better.
pub(crate) fn specificity(pattern: &str) -> (bool, usize, std::cmp::Reverse<usize>) {
    let total = pattern.chars().count();
    let literal = pattern.chars().filter(|c| !matches!(c, '*' | '?')).count();
    (literal == total, literal, std::cmp::Reverse(total - literal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_star_stays_in_a_segment_and_double_star_crosses() {
        assert!(pattern_matches("main", "main"));
        assert!(!pattern_matches("main", "main2"));
        assert!(pattern_matches("release/*", "release/1.0"));
        assert!(!pattern_matches("release/*", "release/1.0/rc"));
        assert!(pattern_matches("release/**", "release/1.0/rc"));
        assert!(pattern_matches("*", "main"));
        assert!(!pattern_matches("*", "a/b"));
        assert!(pattern_matches("**", "a/b"));
        assert!(pattern_matches("v?.?", "v1.2"));
        assert!(!pattern_matches("v?", "v/"));
        assert!(pattern_matches("a*c", "abbc"));
    }

    #[test]
    fn contexts_match_across_slashes() {
        assert!(matches_context("ci/*", "ci/build/linux"));
        assert!(matches_context("ci/build", "ci/build"));
        assert!(!matches_context("ci/build", "ci/build2"));
    }

    #[test]
    fn specificity_counts_literals() {
        assert!(specificity("main") > specificity("main*"));
        assert!(specificity("release/*") > specificity("release/**"));
        assert!(specificity("release/1.0") > specificity("release/*"));
    }
}
