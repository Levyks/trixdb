//! The `LIKE` matcher every dialect and dictionary filter shares.
//!
//! `%` stands for any run and `_` for one character. A mismatch only ever
//! returns to the last `%` seen, so a pattern costs at most the product of
//! both lengths, and a match allocates nothing.

/// One element of a pattern.
enum Item {
    One(char),
    AnyOne,
    AnyRun,
}

/// The element starting at byte `at` and the offset after it.
fn item(pattern: &str, at: usize, escape: Option<char>) -> Option<(Item, usize)> {
    let mut rest = pattern[at..].chars();
    let first = rest.next()?;
    let after = at + first.len_utf8();
    if Some(first) == escape {
        // An escape at the end stands for itself.
        return Some(match rest.next() {
            Some(next) => (Item::One(next), after + next.len_utf8()),
            None => (Item::One(first), after),
        });
    }
    Some((
        match first {
            '%' => Item::AnyRun,
            '_' => Item::AnyOne,
            other => Item::One(other),
        },
        after,
    ))
}

/// Match `text` with characters compared exactly.
pub fn like(text: &str, pattern: &str, escape: Option<char>) -> bool {
    // After a `%` the next literal run is searched for, not tried everywhere.
    matches(
        text,
        pattern,
        escape,
        |a, b| a == b,
        |from, run| {
            let end = run
                .find(|c| c == '%' || c == '_' || Some(c) == escape)
                .unwrap_or(run.len());
            from.find(&run[..end])
        },
    )
}

/// Match `text` with characters compared by `same`.
pub fn like_by(
    text: &str,
    pattern: &str,
    escape: Option<char>,
    same: impl Fn(char, char) -> bool,
) -> bool {
    matches(text, pattern, escape, same, |_, _| Some(0))
}

/// Match a name against a dictionary filter such as `SHOW TABLES LIKE`, which
/// ignores case and escapes with a backslash.
pub fn like_name(name: &str, pattern: &str) -> bool {
    like_by(name, pattern, Some('\\'), |a, b| {
        a == b || a.to_lowercase().eq(b.to_lowercase())
    })
}

/// `skip(text, pattern)` is how far into `text` the first place is where
/// `pattern`, which follows a `%`, can start; `None` when there is none.
fn matches(
    text: &str,
    pattern: &str,
    escape: Option<char>,
    same: impl Fn(char, char) -> bool,
    skip: impl Fn(&str, &str) -> Option<usize>,
) -> bool {
    let (mut t, mut p) = (0, 0);
    // The pattern after the last `%` and the text it was last tried at.
    let mut retry: Option<(usize, usize)> = None;
    loop {
        let next = text[t..].chars().next();
        match (item(pattern, p, escape), next) {
            (None, None) => return true,
            (Some((Item::AnyRun, after)), _) => {
                if after == pattern.len() {
                    return true;
                }
                let Some(ahead) = skip(&text[t..], &pattern[after..]) else {
                    return false;
                };
                (t, p) = (t + ahead, after);
                retry = Some((p, t));
                continue;
            }
            (Some((Item::AnyOne, after)), Some(c)) => {
                (t, p) = (t + c.len_utf8(), after);
                continue;
            }
            (Some((Item::One(wanted), after)), Some(c)) if same(wanted, c) => {
                (t, p) = (t + c.len_utf8(), after);
                continue;
            }
            _ => {}
        }
        let Some((start, tried)) = retry else {
            return false;
        };
        let Some(passed) = text[tried..].chars().next() else {
            return false;
        };
        let from = tried + passed.len_utf8();
        let Some(ahead) = skip(&text[from..], &pattern[start..]) else {
            return false;
        };
        (t, p) = (from + ahead, start);
        retry = Some((p, t));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition, by trying every length of every run.
    fn reference(text: &[char], pattern: &[char], escape: Option<char>) -> bool {
        let Some((&first, rest)) = pattern.split_first() else {
            return text.is_empty();
        };
        let (literal, rest) = match rest.split_first() {
            Some((&next, after)) if Some(first) == escape => (Some(next), after),
            _ if Some(first) == escape => (Some(first), rest),
            _ if first == '%' => {
                return (0..=text.len()).any(|skip| reference(&text[skip..], rest, escape));
            }
            _ => ((first != '_').then_some(first), rest),
        };
        text.split_first().is_some_and(|(c, tail)| {
            literal.is_none_or(|wanted| wanted == *c) && reference(tail, rest, escape)
        })
    }

    #[test]
    fn every_short_pattern_matches_its_definition() {
        fn words(alphabet: &[char], longest: usize) -> Vec<String> {
            let mut all = vec![String::new()];
            let mut from = 0;
            for _ in 0..longest {
                let to = all.len();
                for at in from..to {
                    for c in alphabet {
                        all.push(format!("{}{c}", all[at]));
                    }
                }
                from = to;
            }
            all
        }
        let texts = words(&['a', 'é', '%'], 4);
        for pattern in words(&['a', 'é', '%', '_', '\\'], 4) {
            let chars: Vec<char> = pattern.chars().collect();
            for text in &texts {
                let spread: Vec<char> = text.chars().collect();
                for escape in [None, Some('\\'), Some('%'), Some('a')] {
                    let expected = reference(&spread, &chars, escape);
                    assert_eq!(like(text, &pattern, escape), expected, "{text} {pattern}");
                    assert_eq!(
                        like_by(text, &pattern, escape, |a, b| a == b),
                        expected,
                        "{text} {pattern}"
                    );
                }
            }
        }
    }

    #[test]
    fn many_runs_do_not_multiply() {
        let text = "a".repeat(20_000);
        let pattern = format!("{}%b", "%a".repeat(20));
        let started = std::time::Instant::now();
        assert!(!like(&text, &pattern, None));
        assert!(!like_by(&text, &pattern, None, |a, b| a == b));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn dictionary_filters_ignore_case_and_escape() {
        assert!(like_name("Abbc", "a%_c"));
        assert!(!like_name("a", "a_"));
        assert!(like_name("MY_TABLE", "my\\_t%"));
        assert!(!like_name("MYXTABLE", "my\\_t%"));
    }
}
