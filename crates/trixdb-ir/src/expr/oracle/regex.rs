//! Oracle regular expressions: POSIX extended syntax with the Perl-influenced
//! extensions, back-references included, matched by backtracking as Oracle
//! does. The first alternative that leads to a match wins. The `regex` crate
//! has neither back-references nor that rule for nested groups.

use std::cell::RefCell;
use std::rc::Rc;

use trixdb_core::{DbError, FunctionFault};

/// Steps one match attempt may take before it is given up.
const STEP_LIMIT: u64 = 20_000_000;
/// Nested groups and repetitions one match may recurse through.
const DEPTH_LIMIT: u32 = 3_000;

#[derive(Debug)]
enum Node {
    Char(char),
    Any,
    Set {
        items: Vec<Item>,
        negated: bool,
    },
    LineStart,
    LineEnd,
    TextStart,
    TextEnd,
    /// `\Z`: the end, or before a final line break.
    TextEndBreak,
    Group {
        index: usize,
        body: Box<Node>,
    },
    Back(usize),
    Concat(Vec<Node>),
    Alternate(Vec<Node>),
    Repeat {
        body: Box<Node>,
        min: u32,
        max: u32,
        lazy: bool,
    },
}

#[derive(Debug, Clone, Copy)]
enum Item {
    Range(char, char),
    Class(Class, bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Alpha,
    Digit,
    Alnum,
    Upper,
    Lower,
    Space,
    Blank,
    Cntrl,
    Punct,
    Print,
    Graph,
    Xdigit,
    Word,
}

impl Class {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "alpha" => Self::Alpha,
            "digit" => Self::Digit,
            "alnum" => Self::Alnum,
            "upper" => Self::Upper,
            "lower" => Self::Lower,
            "space" => Self::Space,
            "blank" => Self::Blank,
            "cntrl" => Self::Cntrl,
            "punct" => Self::Punct,
            "print" => Self::Print,
            "graph" => Self::Graph,
            "xdigit" => Self::Xdigit,
            _ => return None,
        })
    }

    fn holds(self, c: char) -> bool {
        match self {
            Self::Alpha => c.is_alphabetic(),
            Self::Digit => c.is_ascii_digit(),
            Self::Alnum => c.is_alphanumeric(),
            Self::Upper => c.is_uppercase(),
            Self::Lower => c.is_lowercase(),
            Self::Space => c.is_whitespace(),
            Self::Blank => matches!(c, ' ' | '\t'),
            Self::Cntrl => c.is_control(),
            Self::Punct => c.is_ascii_punctuation() || !c.is_ascii() && !c.is_alphanumeric(),
            Self::Print => !c.is_control(),
            Self::Graph => !c.is_control() && !c.is_whitespace(),
            Self::Xdigit => c.is_ascii_hexdigit(),
            Self::Word => c.is_alphanumeric() || c == '_',
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Flags {
    ignore_case: bool,
    dot_newline: bool,
    multi_line: bool,
    skip_space: bool,
}

#[derive(Debug)]
pub(super) struct Regex {
    root: Node,
    groups: usize,
    flags: Flags,
}

fn refuse(fault: FunctionFault) -> DbError {
    DbError::Function(fault)
}

fn too_complex() -> DbError {
    DbError::ResourceExceeded("the regular expression is too complex for its input".into())
}

struct Parser<'a> {
    chars: &'a [char],
    at: usize,
    groups: usize,
    depth: u32,
    skip_space: bool,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<char> {
        if self.skip_space {
            while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
                self.at += 1;
            }
        }
        self.chars.get(self.at).copied()
    }

    fn eat(&mut self, wanted: char) -> bool {
        let found = self.peek() == Some(wanted);
        if found {
            self.at += 1;
        }
        found
    }

    fn alternation(&mut self) -> Result<Node, DbError> {
        self.depth += 1;
        if self.depth > 200 {
            return Err(too_complex());
        }
        let mut branches = vec![self.concat()?];
        while self.eat('|') {
            branches.push(self.concat()?);
        }
        self.depth -= 1;
        Ok(if branches.len() == 1 {
            branches.remove(0)
        } else {
            Node::Alternate(branches)
        })
    }

    fn concat(&mut self) -> Result<Node, DbError> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            parts.push(self.repeated(atom)?);
        }
        Ok(Node::Concat(parts))
    }

    fn repeated(&mut self, mut atom: Node) -> Result<Node, DbError> {
        loop {
            let (min, max) = match self.peek() {
                Some('*') => (0, u32::MAX),
                Some('+') => (1, u32::MAX),
                Some('?') => (0, 1),
                Some('{') => match self.interval()? {
                    Some(bounds) => bounds,
                    None => return Ok(atom),
                },
                _ => return Ok(atom),
            };
            self.at += 1;
            let lazy = self.eat('?');
            atom = Node::Repeat {
                body: Box::new(atom),
                min,
                max,
                lazy,
            };
        }
    }

    /// `{m}`, `{m,}` or `{m,n}`, with the position left on the closing brace.
    /// Anything else is literal text.
    fn interval(&mut self) -> Result<Option<(u32, u32)>, DbError> {
        let body: String = self.chars[self.at + 1..]
            .iter()
            .take_while(|c| **c != '}')
            .collect();
        let end = self.at + 1 + body.chars().count();
        if end >= self.chars.len() {
            return Ok(None);
        }
        let number = |text: &str| text.parse::<u32>().ok();
        let bounds = match body.split_once(',') {
            None => number(&body).map(|n| (n, n)),
            Some((low, "")) => number(low).map(|n| (n, u32::MAX)),
            Some((low, high)) => number(low).zip(number(high)),
        };
        match bounds {
            Some((low, high)) if low > high => Err(refuse(FunctionFault::RegexInterval)),
            Some(bounds) => {
                self.at = end;
                Ok(Some(bounds))
            }
            None => Ok(None),
        }
    }

    fn atom(&mut self) -> Result<Node, DbError> {
        let c = self.chars[self.at];
        self.at += 1;
        Ok(match c {
            '.' => Node::Any,
            '^' => Node::LineStart,
            '$' => Node::LineEnd,
            '(' => {
                // Oracle has no group that does not capture.
                self.groups += 1;
                let index = self.groups;
                let body = self.alternation()?;
                if !self.eat(')') {
                    return Err(refuse(FunctionFault::UnsupportedRegex));
                }
                Node::Group {
                    index,
                    body: Box::new(body),
                }
            }
            '[' => self.bracket()?,
            // A repetition of nothing stands for itself.
            '*' | '+' | '?' => Node::Char(c),
            '\\' => {
                let Some(&next) = self.chars.get(self.at) else {
                    return Ok(Node::Char('\\'));
                };
                self.at += 1;
                let class = |class, negated| Node::Set {
                    items: vec![Item::Class(class, negated)],
                    negated: false,
                };
                match next {
                    '1'..='9' => {
                        let index = next as usize - '0' as usize;
                        if index > self.groups {
                            return Err(refuse(FunctionFault::RegexReference));
                        }
                        Node::Back(index)
                    }
                    'd' => class(Class::Digit, false),
                    'D' => class(Class::Digit, true),
                    'w' => class(Class::Word, false),
                    'W' => class(Class::Word, true),
                    's' => class(Class::Space, false),
                    'S' => class(Class::Space, true),
                    'A' => Node::TextStart,
                    'z' => Node::TextEnd,
                    'Z' => Node::TextEndBreak,
                    other => Node::Char(other),
                }
            }
            other => Node::Char(other),
        })
    }

    fn bracket(&mut self) -> Result<Node, DbError> {
        let unclosed = || refuse(FunctionFault::RegexBracket);
        let negated = self.chars.get(self.at) == Some(&'^');
        self.at += usize::from(negated);
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let &c = self.chars.get(self.at).ok_or_else(unclosed)?;
            if c == ']' && !first {
                self.at += 1;
                return Ok(Node::Set { items, negated });
            }
            first = false;
            let low = match self.bracket_element(c)? {
                BracketElement::Class(class) => {
                    items.push(Item::Class(class, false));
                    continue;
                }
                BracketElement::Char(low) => low,
            };
            let is_range = self.chars.get(self.at) == Some(&'-')
                && self.chars.get(self.at + 1).is_some_and(|c| *c != ']');
            if !is_range {
                items.push(Item::Range(low, low));
                continue;
            }
            self.at += 1;
            let &c = self.chars.get(self.at).ok_or_else(unclosed)?;
            match self.bracket_element(c)? {
                BracketElement::Char(high) if low <= high => items.push(Item::Range(low, high)),
                _ => return Err(refuse(FunctionFault::RegexRange)),
            }
        }
    }

    fn bracket_element(&mut self, c: char) -> Result<BracketElement, DbError> {
        let kind = self.chars.get(self.at + 1).copied();
        if let ('[', Some(kind @ (':' | '.' | '='))) = (c, kind) {
            let start = self.at + 2;
            let length = self
                .chars
                .get(start..)
                .unwrap_or_default()
                .windows(2)
                .position(|pair| pair == [kind, ']'])
                .ok_or_else(|| refuse(FunctionFault::RegexBracket))?;
            let name: String = self.chars[start..start + length].iter().collect();
            self.at = start + length + 2;
            if kind == ':' {
                return Class::named(&name)
                    .map(BracketElement::Class)
                    .ok_or_else(|| refuse(FunctionFault::RegexClass));
            }
            let mut chars = name.chars();
            return match (chars.next(), chars.next()) {
                (Some(single), None) => Ok(BracketElement::Char(single)),
                _ => Err(refuse(FunctionFault::RegexCollation)),
            };
        }
        self.at += 1;
        Ok(BracketElement::Char(c))
    }
}

enum BracketElement {
    Class(Class),
    Char(char),
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

pub(super) type Captures = Vec<Option<(usize, usize)>>;

/// What remains to be matched after the current node.
enum Next<'a> {
    Done,
    List(&'a [Node], &'a Next<'a>),
    /// Close group `index` opened at the position.
    Close(usize, usize, &'a Next<'a>),
    /// Continue a repetition that has matched `count` times, last at `from`.
    Again {
        node: &'a Node,
        count: u32,
        from: usize,
        next: &'a Next<'a>,
    },
}

type Found = Result<Option<usize>, DbError>;

struct Matcher<'a> {
    text: &'a [char],
    flags: Flags,
    captures: Captures,
    steps: u64,
    depth: u32,
}

impl Matcher<'_> {
    fn same(&self, a: char, b: char) -> bool {
        a == b || self.flags.ignore_case && fold(a) == fold(b)
    }

    fn in_set(&self, items: &[Item], c: char) -> bool {
        let ignore_case = self.flags.ignore_case;
        let upper = || c.to_uppercase().next().unwrap_or(c);
        items.iter().any(|item| match *item {
            Item::Range(low, high) => {
                let range = low..=high;
                range.contains(&c)
                    || ignore_case && (range.contains(&fold(c)) || range.contains(&upper()))
            }
            Item::Class(class, negated) => {
                let any_case = ignore_case && matches!(class, Class::Upper | Class::Lower);
                (class.holds(c) || any_case && c.is_alphabetic()) != negated
            }
        })
    }

    /// Whether `c` matches a node that consumes exactly one character.
    fn single(&self, node: &Node, c: char) -> Option<bool> {
        Some(match node {
            Node::Char(wanted) => self.same(*wanted, c),
            Node::Any => self.flags.dot_newline || c != '\n',
            Node::Set { items, negated } => self.in_set(items, c) != *negated,
            _ => return None,
        })
    }

    fn count_step(&mut self) -> Result<(), DbError> {
        self.steps += 1;
        if self.steps > STEP_LIMIT {
            return Err(too_complex());
        }
        Ok(())
    }

    fn run(&mut self, node: &Node, at: usize, next: &Next<'_>) -> Found {
        self.count_step()?;
        self.depth += 1;
        if self.depth > DEPTH_LIMIT {
            return Err(too_complex());
        }
        let found = self.step(node, at, next);
        self.depth -= 1;
        found
    }

    fn step(&mut self, node: &Node, at: usize, next: &Next<'_>) -> Found {
        let text = self.text;
        if let Some(&c) = text.get(at)
            && let Some(matched) = self.single(node, c)
        {
            return if matched {
                self.resume(next, at + 1)
            } else {
                Ok(None)
            };
        }
        let end = text.len();
        let multi_line = self.flags.multi_line;
        let holds = match node {
            Node::Char(_) | Node::Any | Node::Set { .. } => false,
            Node::LineStart => at == 0 || multi_line && text[at - 1] == '\n',
            Node::LineEnd => at == end || multi_line && text[at] == '\n',
            Node::TextStart => at == 0,
            Node::TextEnd => at == end,
            Node::TextEndBreak => at == end || at + 1 == end && text[at] == '\n',
            Node::Group { index, body } => {
                return self.run(body, at, &Next::Close(*index, at, next));
            }
            Node::Back(index) => {
                let Some((from, to)) = self.captures[*index] else {
                    return Ok(None);
                };
                let length = to - from;
                let repeated = at + length <= end
                    && (0..length).all(|i| self.same(text[from + i], text[at + i]));
                return if repeated {
                    self.resume(next, at + length)
                } else {
                    Ok(None)
                };
            }
            Node::Concat(parts) => return self.resume(&Next::List(parts, next), at),
            Node::Alternate(branches) => {
                for branch in branches {
                    let saved = self.captures.clone();
                    if let Some(end) = self.run(branch, at, next)? {
                        return Ok(Some(end));
                    }
                    self.captures = saved;
                }
                return Ok(None);
            }
            Node::Repeat {
                body,
                min,
                max,
                lazy,
            } => {
                // A body of one character needs no recursion per repetition.
                return if matches!(**body, Node::Char(_) | Node::Any | Node::Set { .. }) {
                    self.repeat_single(body, (*min, *max, *lazy), at, next)
                } else {
                    self.repeat(node, 0, usize::MAX, at, next)
                };
            }
        };
        if holds {
            self.resume(next, at)
        } else {
            Ok(None)
        }
    }

    fn repeat_single(
        &mut self,
        body: &Node,
        (min, max, lazy): (u32, u32, bool),
        at: usize,
        next: &Next<'_>,
    ) -> Found {
        let min = min as usize;
        let most = self.text[at..]
            .iter()
            .take(max as usize)
            .take_while(|c| self.single(body, **c) == Some(true))
            .count();
        if most < min {
            return Ok(None);
        }
        for tried in 0..=most - min {
            let count = if lazy { min + tried } else { most - tried };
            self.count_step()?;
            let saved = self.captures.clone();
            if let Some(end) = self.resume(next, at + count)? {
                return Ok(Some(end));
            }
            self.captures = saved;
        }
        Ok(None)
    }

    fn repeat(
        &mut self,
        node: &Node,
        count: u32,
        from: usize,
        at: usize,
        next: &Next<'_>,
    ) -> Found {
        let Node::Repeat {
            body,
            min,
            max,
            lazy,
        } = node
        else {
            return Err(DbError::Internal("not a repetition".into()));
        };
        let again = Next::Again {
            node,
            count: count + 1,
            from: at,
            next,
        };
        // An empty round makes no progress: further ones would not either.
        if from == at {
            return self.resume(next, at);
        }
        if count < *min {
            return self.run(body, at, &again);
        }
        let saved = self.captures.clone();
        if *lazy {
            if let Some(end) = self.resume(next, at)? {
                return Ok(Some(end));
            }
            self.captures = saved;
            return if count < *max {
                self.run(body, at, &again)
            } else {
                Ok(None)
            };
        }
        if count < *max {
            if let Some(end) = self.run(body, at, &again)? {
                return Ok(Some(end));
            }
            self.captures = saved;
        }
        self.resume(next, at)
    }

    fn resume(&mut self, next: &Next<'_>, at: usize) -> Found {
        match next {
            Next::Done => Ok(Some(at)),
            Next::List(parts, rest) => match parts.split_first() {
                None => self.resume(rest, at),
                Some((first, [])) => self.run(first, at, rest),
                Some((first, others)) => self.run(first, at, &Next::List(others, rest)),
            },
            Next::Close(index, from, rest) => {
                let saved = self.captures[*index].replace((*from, at));
                let found = self.resume(rest, at)?;
                if found.is_none() {
                    self.captures[*index] = saved;
                }
                Ok(found)
            }
            Next::Again {
                node,
                count,
                from,
                next,
            } => self.repeat(node, *count, *from, at, next),
        }
    }
}

impl Regex {
    fn new(pattern: &str, flags: &str) -> Result<Self, DbError> {
        let mut parsed = Flags::default();
        for flag in flags.chars() {
            match flag {
                'i' => parsed.ignore_case = true,
                'c' => parsed.ignore_case = false,
                'n' => parsed.dot_newline = true,
                'm' => parsed.multi_line = true,
                'x' => parsed.skip_space = true,
                _ => return Err(refuse(FunctionFault::IllegalArgument)),
            }
        }
        if pattern.len() > 512 {
            return Err(refuse(FunctionFault::RegexTooLong));
        }
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = Parser {
            chars: &chars,
            at: 0,
            groups: 0,
            depth: 0,
            skip_space: parsed.skip_space,
        };
        let root = parser.alternation()?;
        if parser.at < chars.len() {
            return Err(refuse(FunctionFault::UnsupportedRegex));
        }
        Ok(Self {
            root,
            groups: parser.groups,
            flags: parsed,
        })
    }

    /// The first match starting at `from` or later: the whole match, then the
    /// groups, as character positions.
    pub(super) fn find(&self, text: &[char], from: usize) -> Result<Option<Captures>, DbError> {
        let mut matcher = Matcher {
            text,
            flags: self.flags,
            captures: vec![None; self.groups + 1],
            steps: 0,
            depth: 0,
        };
        for start in from..=text.len() {
            matcher.captures.fill(None);
            if let Some(end) = matcher.run(&self.root, start, &Next::Done)? {
                matcher.captures[0] = Some((start, end));
                return Ok(Some(matcher.captures));
            }
        }
        Ok(None)
    }

    /// Every non-overlapping match from `from` on, until `visit` stops it.
    pub(super) fn each(
        &self,
        text: &[char],
        from: usize,
        mut visit: impl FnMut(&Captures) -> bool,
    ) -> Result<(), DbError> {
        let mut at = from;
        while at <= text.len() {
            let Some(found) = self.find(text, at)? else {
                return Ok(());
            };
            let (start, end) = found[0].unwrap_or((at, at));
            if !visit(&found) {
                return Ok(());
            }
            at = if end > start { end } else { end + 1 };
        }
        Ok(())
    }
}

type CachedRegex = (String, String, Rc<Regex>);

thread_local! {
    static CACHE: RefCell<Vec<CachedRegex>> = const { RefCell::new(Vec::new()) };
}

/// Compile a pattern, keeping the few patterns a statement evaluates per row.
pub(super) fn compile(pattern: &str, flags: &str) -> Result<Rc<Regex>, DbError> {
    CACHE.with_borrow_mut(|cache| {
        if let Some((_, _, regex)) = cache.iter().find(|(p, f, _)| p == pattern && f == flags) {
            return Ok(Rc::clone(regex));
        }
        let regex = Rc::new(Regex::new(pattern, flags)?);
        if cache.len() == 8 {
            cache.remove(0);
        }
        cache.push((pattern.to_string(), flags.to_string(), Rc::clone(&regex)));
        Ok(regex)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(pattern: &str, flags: &str, text: &str) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        let captures = Regex::new(pattern, flags)
            .unwrap()
            .find(&chars, 0)
            .unwrap()?;
        let (from, to) = captures[0].unwrap();
        Some(chars[from..to].iter().collect())
    }

    #[test]
    fn syntax_and_back_references() {
        assert_eq!(found("(a|ab)(c|bcd)", "", "abcd").as_deref(), Some("abcd"));
        assert_eq!(found(r"(.)\1", "", "hello").as_deref(), Some("ll"));
        assert_eq!(
            found("[[:digit:]]{2,3}", "", "a12345").as_deref(),
            Some("123")
        );
        assert_eq!(found("a.*?c", "", "abcabc").as_deref(), Some("abc"));
        assert_eq!(found("^b", "m", "a\nb").as_deref(), Some("b"));
        assert_eq!(found("a b", "x", "ab").as_deref(), Some("ab"));
        assert_eq!(found("[]a]+", "", "x]a").as_deref(), Some("]a"));
        assert_eq!(found("A.B", "i", "a\nb"), None);
        assert_eq!(found("(a*)*b", "", "aaaa"), None);
        assert_eq!(found("(ab)*", "", "ababx").as_deref(), Some("abab"));
        assert!(Regex::new("(a", "").is_err());
        assert!(Regex::new("a", "q").is_err());
    }

    #[test]
    fn long_text_needs_no_recursion_per_character() {
        let text = "a".repeat(100_000);
        assert_eq!(found("a*", "", &text).map(|m| m.len()), Some(100_000));
    }
}
