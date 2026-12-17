//! Regular expressions. MySQL uses ICU; what its syntax shares with the
//! `regex` crate is accepted, the rest (back references, look-around) is
//! refused as a syntax error instead of being read differently.

use std::sync::Mutex;

use regex::{Regex, RegexBuilder};
use trixdb_core::{DbError, Value};

use super::error;
use super::eval::Args;
use super::func::Func;
use super::{Class, CompareMode, aggregate_collation};

type Result<T> = std::result::Result<T, DbError>;

/// Compiled patterns kept for the next row.
const KEPT: usize = 32;

/// Compile `pattern`. `flags` are those of `REGEXP_LIKE`.
pub fn compile(pattern: &str, ignore_case: bool, flags: &str) -> Result<Regex> {
    static CACHE: Mutex<Vec<(String, bool, String, Regex)>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((.., regex)) = cache
        .iter()
        .find(|(p, i, f, _)| p == pattern && *i == ignore_case && f == flags)
    {
        return Ok(regex.clone());
    }
    if pattern.is_empty() {
        return Err(error(3685, "Illegal argument to a regular expression."));
    }
    let (mut case, mut multi, mut dot, mut unix) = (ignore_case, false, false, false);
    for flag in flags.chars() {
        match flag {
            'c' => case = false,
            'i' => case = true,
            'm' => multi = true,
            'n' => dot = true,
            'u' => unix = true,
            _ => return Err(super::wrong_arguments("regexp_like")),
        }
    }
    let regex = RegexBuilder::new(&translated(pattern))
        .case_insensitive(case)
        .multi_line(multi)
        .dot_matches_new_line(dot)
        .crlf(!unix)
        .size_limit(8_000_000)
        .build()
        .map_err(|e| syntax_error(pattern, &e))?;
    if cache.len() >= KEPT {
        cache.remove(0);
    }
    cache.push((
        pattern.to_string(),
        ignore_case,
        flags.to_string(),
        regex.clone(),
    ));
    Ok(regex)
}

/// ICU spellings of what `regex` writes otherwise.
fn translated(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(r"[\t\p{Zs}]"),
            Some('R') => out.push_str(r"(?:\r\n|[\n\x0B\x0C\r\x{85}\x{2028}\x{2029}])"),
            Some('Z') => out.push_str(r"\z"),
            Some('e') => out.push_str(r"\x1B"),
            Some('Q') => {
                let rest: String = chars.by_ref().collect();
                let (literal, after) = rest.split_once("\\E").unwrap_or((&rest, ""));
                out.push_str(&regex::escape(literal));
                out.push_str(&translated(after));
                return out;
            }
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

fn syntax_error(pattern: &str, failure: &regex::Error) -> DbError {
    let text = failure.to_string();
    let (code, message) = if text.contains("unclosed group") || text.contains("unopened group") {
        (
            3691,
            "Mismatched parenthesis in regular expression.".to_string(),
        )
    } else if text.contains("unclosed character class") {
        (
            3696,
            "The regular expression contains an unclosed bracket expression.".to_string(),
        )
    } else if text.contains("unclosed counted repetition")
        || text.contains("repetition quantifier expects a valid decimal")
    {
        (
            3692,
            "Incorrect description of a {min,max} interval.".to_string(),
        )
    } else if text.contains("invalid repetition count range") {
        (
            3693,
            "The maximum is less than the minumum in a {min,max} interval.".to_string(),
        )
    } else if text.contains("unrecognized escape") || text.contains("incomplete escape") {
        (
            3687,
            "Unrecognized escape sequence in regular expression.".to_string(),
        )
    } else if matches!(failure, regex::Error::CompiledTooBig(_)) {
        (
            3699,
            "Timeout exceeded in regular expression match.".to_string(),
        )
    } else {
        // ICU counts the character after the one that fails.
        let at = text
            .lines()
            .find_map(|line| line.find('^').map(|at| at.saturating_sub(3)))
            .unwrap_or(pattern.chars().count());
        (
            3688,
            format!("Syntax error in regular expression on line 1, character {at}."),
        )
    };
    error(code, message)
}

/// The text, pattern and flags of a call, compiled; `None` for a NULL.
fn prepare(args: &Args<'_>, flags_at: usize, name: &str) -> Result<Option<(String, Regex)>> {
    let (a, b) = (args.ty(0), args.ty(1));
    if a.is_binary_text() != b.is_binary_text()
        && a.class != Class::Null
        && b.class != Class::Null
        && (a.is_binary_text() || b.is_binary_text())
    {
        return Err(error(
            3995,
            format!(
                "Character set '{}' cannot be used in conjunction with '{}' in call to {name}.",
                b.collation.name(),
                a.collation.name()
            ),
        ));
    }
    let (collation, _) = aggregate_collation(name, &[a, b], args.env().connection_collation, true)?;
    let (Some(text), Some(pattern)) = (args.text(0)?, args.text(1)?) else {
        return Ok(None);
    };
    let flags = if args.len() > flags_at {
        match args.text(flags_at)? {
            Some(flags) => flags,
            None => return Ok(None),
        }
    } else {
        String::new()
    };
    Ok(Some((
        text,
        compile(&pattern, collation.ignores_case(), &flags)?,
    )))
}

/// An optional integer argument; `None` in the outer option for NULL.
fn optional(args: &Args<'_>, at: usize, default: i64) -> Result<Option<i64>> {
    if args.len() <= at {
        return Ok(Some(default));
    }
    Ok(args
        .int(at)?
        .map(|v| v.clamp(i64::MIN.into(), i64::MAX.into()) as i64))
}

pub(super) fn call(func: Func, args: &Args<'_>) -> Result<Value> {
    let out_of_bounds = || error(3686, "Index out of bounds in regular expression search.");
    Ok(match func {
        Func::RegexpLike(negated) => match prepare(args, 2, "regexp_like")? {
            Some((text, regex)) => Value::Bool(regex.is_match(&text) != negated),
            None => Value::Null,
        },
        Func::RegexpInstr | Func::RegexpSubstr => {
            let instr = func == Func::RegexpInstr;
            let name = if instr {
                "regexp_instr"
            } else {
                "regexp_substr"
            };
            let prepared = prepare(args, if instr { 5 } else { 4 }, name)?;
            let (Some((text, regex)), Some(position), Some(occurrence)) =
                (prepared, optional(args, 2, 1)?, optional(args, 3, 1)?)
            else {
                return Ok(Value::Null);
            };
            let after = if instr {
                match optional(args, 4, 0)? {
                    Some(0) => false,
                    Some(1) => true,
                    Some(_) => {
                        return Err(super::wrong_arguments(
                            "regexp_instr: return_option must be 1 or 0.",
                        ));
                    }
                    None => return Ok(Value::Null),
                }
            } else {
                false
            };
            let start = byte_offset(&text, position).ok_or_else(out_of_bounds)?;
            let found = regex
                .find_iter(&text)
                .filter(|found| found.start() >= start)
                .nth(occurrence.max(1) as usize - 1);
            match (found, instr) {
                (None, true) => Value::Int64(0),
                (None, false) => Value::Null,
                (Some(found), true) => {
                    let end = if after { found.end() } else { found.start() };
                    Value::Int64(text[..end].chars().count() as i64 + 1)
                }
                (Some(found), false) => Value::Varchar(found.as_str().to_string()),
            }
        }
        _ => {
            let prepared = prepare(args, 5, "regexp_replace")?;
            let replacement = args.text(2)?;
            let (Some((text, regex)), Some(replacement), Some(position), Some(occurrence)) = (
                prepared,
                replacement,
                optional(args, 3, 1)?,
                optional(args, 4, 0)?,
            ) else {
                return Ok(Value::Null);
            };
            let start = byte_offset(&text, position).ok_or_else(out_of_bounds)?;
            let mut out = text[..start].to_string();
            let mut at = start;
            for (count, found) in regex
                .captures_iter(&text)
                .filter(|found| found.get(0).is_some_and(|all| all.start() >= start))
                .enumerate()
            {
                let Some(all) = found.get(0) else { continue };
                if occurrence > 0 && count as i64 + 1 != occurrence {
                    continue;
                }
                out.push_str(&text[at..all.start()]);
                expand(&replacement, &found, &mut out)?;
                at = all.end();
            }
            out.push_str(&text[at..]);
            Value::Varchar(out)
        }
    })
}

/// The byte where the character counted `position` from one starts.
fn byte_offset(text: &str, position: i64) -> Option<usize> {
    let before = usize::try_from(position.checked_sub(1)?).ok()?;
    if before == 0 {
        return Some(0);
    }
    text.char_indices()
        .map(|(at, _)| at)
        .chain([text.len()])
        .nth(before)
}

/// `$n` and `\c` in a replacement.
fn expand(replacement: &str, found: &regex::Captures<'_>, out: &mut String) -> Result<()> {
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '$' => {
                let mut group = None;
                while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
                    let next = group.unwrap_or(0) * 10 + digit as usize;
                    if group.is_some() && next >= found.len() {
                        break;
                    }
                    group = Some(next);
                    chars.next();
                }
                match group {
                    Some(group) if group < found.len() => {
                        out.push_str(found.get(group).map_or("", |m| m.as_str()));
                    }
                    Some(_) => {
                        return Err(error(
                            3686,
                            "Index out of bounds in regular expression search.",
                        ));
                    }
                    None => {
                        return Err(error(3887, "A capture group has an invalid name."));
                    }
                }
            }
            c => out.push(c),
        }
    }
    let _ = CompareMode::Int;
    Ok(())
}
