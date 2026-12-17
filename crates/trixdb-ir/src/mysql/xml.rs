//! `EXTRACTVALUE` and `UPDATEXML` over fragments of XML, with the part of
//! XPath that selects elements and attributes.

use trixdb_core::{DbError, Value};

use super::error;
use super::eval::Args;
use super::func::Func;

type Result<T> = std::result::Result<T, DbError>;

#[derive(Debug)]
struct Node {
    /// Empty for text.
    name: String,
    text: String,
    attributes: Vec<(String, String)>,
    children: Vec<usize>,
    /// Byte range in the source.
    range: (usize, usize),
}

struct Document {
    nodes: Vec<Node>,
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

impl Document {
    /// Read a fragment; the error is what MySQL says about it.
    fn parse(source: &str) -> std::result::Result<Self, String> {
        let node = |name: &str, start: usize| Node {
            name: name.to_string(),
            text: String::new(),
            attributes: Vec::new(),
            children: Vec::new(),
            range: (start, start),
        };
        let mut nodes = vec![node("", 0)];
        let mut open = vec![0usize];
        let mut at = 0;
        let place = |at: usize| {
            let line = source[..at].matches('\n').count() + 1;
            let column = at - source[..at].rfind('\n').map_or(0, |p| p + 1);
            format!("parse error at line {line} pos {}", column + 1)
        };
        while at < source.len() {
            let rest = &source[at..];
            let parent = *open.last().unwrap_or(&0);
            if let Some(after) = rest.strip_prefix("<!--") {
                at += 4 + after.find("-->").ok_or_else(|| place(at))? + 3;
            } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
                let end = after.find("]]>").ok_or_else(|| place(at))?;
                let mut text = node("", at);
                text.text = after[..end].to_string();
                at += 9 + end + 3;
                text.range.1 = at;
                nodes.push(text);
                let id = nodes.len() - 1;
                nodes[parent].children.push(id);
            } else if rest.starts_with("<?") || rest.starts_with("<!") {
                at += rest.find('>').ok_or_else(|| place(at))? + 1;
            } else if let Some(after) = rest.strip_prefix("</") {
                let end = after.find('>').ok_or_else(|| place(at))?;
                let name = after[..end].trim();
                if open.len() < 2 || nodes[parent].name != name {
                    let expected = if open.len() < 2 {
                        "END-OF-INPUT wanted".to_string()
                    } else {
                        format!("'</{}>' wanted", nodes[parent].name)
                    };
                    return Err(format!(
                        "{}: '</{name}>' unexpected ({expected})",
                        place(at + 2 + end)
                    ));
                }
                at += 2 + end + 1;
                nodes[parent].range.1 = at;
                open.pop();
            } else if let Some(after) = rest.strip_prefix('<') {
                let len = after
                    .find(|c: char| c.is_whitespace() || matches!(c, '>' | '/'))
                    .ok_or_else(|| place(source.len()))?;
                if len == 0 {
                    return Err(place(at + 1));
                }
                let mut element = node(&after[..len], at);
                let mut inner = &after[len..];
                let closed = loop {
                    inner = inner.trim_start();
                    if let Some(rest) = inner.strip_prefix("/>") {
                        inner = rest;
                        break true;
                    }
                    if let Some(rest) = inner.strip_prefix('>') {
                        inner = rest;
                        break false;
                    }
                    let (name, rest) = inner.split_once('=').ok_or_else(|| place(source.len()))?;
                    let rest = rest.trim_start();
                    let quote = rest
                        .chars()
                        .next()
                        .filter(|c| matches!(c, '"' | '\''))
                        .ok_or_else(|| place(source.len() - rest.len()))?;
                    let end = rest[1..].find(quote).ok_or_else(|| place(source.len()))?;
                    element
                        .attributes
                        .push((name.trim().to_string(), unescape(&rest[1..=end])));
                    inner = &rest[end + 2..];
                };
                at = source.len() - inner.len();
                element.range.1 = at;
                nodes.push(element);
                let id = nodes.len() - 1;
                nodes[parent].children.push(id);
                if !closed {
                    open.push(id);
                }
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                if !rest[..end].trim().is_empty() {
                    let mut text = node("", at);
                    text.text = unescape(&rest[..end]);
                    text.range.1 = at + end;
                    nodes.push(text);
                    let id = nodes.len() - 1;
                    nodes[parent].children.push(id);
                }
                at += end;
            }
        }
        if open.len() > 1 {
            let name = &nodes[*open.last().unwrap_or(&0)].name;
            return Err(format!(
                "{}: unexpected END-OF-INPUT ('</{name}>' wanted)",
                place(source.len())
            ));
        }
        Ok(Self { nodes })
    }

    /// The text directly inside an element.
    fn text(&self, id: usize) -> String {
        if self.nodes[id].name.is_empty() && id != 0 {
            return self.nodes[id].text.clone();
        }
        self.nodes[id]
            .children
            .iter()
            .filter(|child| self.nodes[**child].name.is_empty())
            .map(|child| self.nodes[*child].text.as_str())
            .collect()
    }

    fn descendants(&self, id: usize, out: &mut Vec<usize>) {
        for child in &self.nodes[id].children {
            out.push(*child);
            self.descendants(*child, out);
        }
    }
}

/// What a path selects.
#[derive(Debug, Clone, PartialEq)]
enum Found {
    Node(usize),
    Attribute(usize, String),
}

fn syntax(path: &str) -> DbError {
    error(1105, format!("XPATH syntax error: '{path}'"))
}

fn select(document: &Document, path: &str, from: &[usize]) -> Result<Vec<Found>> {
    let mut found: Vec<usize> = from.to_vec();
    let mut rest = path.trim();
    if rest.starts_with('/') {
        found = vec![0];
    }
    if rest.is_empty() {
        return Err(syntax(path));
    }
    let mut deep = false;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("//") {
            deep = true;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('/') {
            rest = after;
        }
        let end = rest
            .find(|c: char| {
                !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '*' | '@' | ':' | '(' | ')'))
            })
            .unwrap_or(rest.len());
        let step = &rest[..end];
        if step.is_empty() {
            return Err(syntax(rest));
        }
        rest = &rest[end..];
        let step = step.strip_prefix("child::").unwrap_or(step);
        let mut scope = Vec::new();
        for id in &found {
            if deep {
                if step.starts_with('@') {
                    scope.push(*id);
                }
                document.descendants(*id, &mut scope);
            } else if step.starts_with('@') || step == "." || step == "self::*" {
                scope.push(*id);
            } else {
                scope.extend(&document.nodes[*id].children);
            }
        }
        deep = false;
        if let Some(name) = step.strip_prefix('@') {
            if !rest.is_empty() {
                return Err(syntax(rest));
            }
            return Ok(scope
                .into_iter()
                .flat_map(|id| {
                    document.nodes[id]
                        .attributes
                        .iter()
                        .filter(|(known, _)| name == "*" || known == name)
                        .map(move |(_, value)| Found::Attribute(id, value.clone()))
                })
                .collect());
        }
        let mut next: Vec<usize> = scope
            .into_iter()
            .filter(|id| match step {
                "*" => !document.nodes[*id].name.is_empty(),
                "text()" => document.nodes[*id].name.is_empty(),
                "." | "node()" | "self::*" => true,
                name => document.nodes[*id].name == name,
            })
            .collect();
        while let Some(after) = rest.strip_prefix('[') {
            let end = after.find(']').ok_or_else(|| syntax(rest))?;
            let test = after[..end].trim();
            next = filter(document, next, test)?;
            rest = &after[end + 1..];
        }
        found = next;
    }
    Ok(found.into_iter().map(Found::Node).collect())
}

fn filter(document: &Document, nodes: Vec<usize>, test: &str) -> Result<Vec<usize>> {
    let last = nodes.len();
    if test == "last()" {
        return Ok(nodes.last().copied().into_iter().collect());
    }
    if let Ok(position) = test
        .trim_start_matches("position()")
        .trim_start()
        .trim_start_matches('=')
        .trim()
        .parse::<usize>()
    {
        return Ok((1..=last)
            .filter(|at| *at == position)
            .map(|at| nodes[at - 1])
            .collect());
    }
    let (left, wanted) = match test.split_once("!=") {
        Some((left, right)) => (left, Some((right, false))),
        None => match test.split_once('=') {
            Some((left, right)) => (left, Some((right, true))),
            None => (test, None),
        },
    };
    let wanted = wanted.map(|(text, equal)| {
        (
            text.trim()
                .trim_matches(|c| matches!(c, '"' | '\''))
                .to_string(),
            equal,
        )
    });
    let mut out = Vec::new();
    for id in nodes {
        let values: Vec<String> = select(document, left.trim(), &[id])?
            .iter()
            .map(|found| value_of(document, found))
            .collect();
        let holds = match &wanted {
            None => !values.is_empty(),
            Some((text, equal)) => values.iter().any(|value| (value == text) == *equal),
        };
        if holds {
            out.push(id);
        }
    }
    Ok(out)
}

fn value_of(document: &Document, found: &Found) -> String {
    match found {
        Found::Node(id) => document.text(*id),
        Found::Attribute(_, value) => value.clone(),
    }
}

pub(super) fn call(func: Func, args: &Args<'_>) -> Result<Value> {
    let (Some(source), Some(path)) = (args.text(0)?, args.text(1)?) else {
        return Ok(Value::Null);
    };
    let document = match Document::parse(&source) {
        Ok(document) => document,
        Err(why) => {
            args.env()
                .warn(1525, format!("Incorrect XML value: '{why}'"))?;
            return Ok(Value::Null);
        }
    };
    if func == Func::ExtractValue {
        if let Some(inner) = path
            .trim()
            .strip_prefix("count(")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let count = select(&document, inner, &[0])?.len();
            return Ok(args.out(count.to_string()));
        }
        let parts: Vec<String> = path
            .split('|')
            .map(|path| select(&document, path, &[0]))
            .collect::<Result<Vec<_>>>()?
            .concat()
            .iter()
            .map(|found| value_of(&document, found))
            .filter(|text| !text.is_empty())
            .collect();
        return Ok(args.out(parts.join(" ")));
    }
    let Some(new) = args.text(2)? else {
        return Ok(Value::Null);
    };
    match select(&document, &path, &[0])?.as_slice() {
        // Only a single element is replaced.
        [Found::Node(id)] if *id != 0 => {
            let (start, end) = document.nodes[*id].range;
            Ok(args.out(format!("{}{new}{}", &source[..start], &source[end..])))
        }
        _ => Ok(args.out(source)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(source: &str, path: &str) -> Vec<String> {
        let document = Document::parse(source).unwrap();
        select(&document, path, &[0])
            .unwrap()
            .iter()
            .map(|found| value_of(&document, found))
            .collect()
    }

    #[test]
    fn paths_select_elements_and_attributes() {
        let source = "<a><b x=\"1\">one</b><b x=\"2\">two</b><c><b>three</b></c></a>";
        assert_eq!(values(source, "/a/b"), ["one", "two"]);
        assert_eq!(values(source, "//b"), ["one", "two", "three"]);
        assert_eq!(values(source, "/a/b[2]"), ["two"]);
        assert_eq!(values(source, "/a/b[@x=\"1\"]"), ["one"]);
        assert_eq!(values(source, "/a/b/@x"), ["1", "2"]);
        assert!(Document::parse("<a><b></a>").is_err());
    }
}
