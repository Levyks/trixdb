//! The bound form of the Oracle JSON clauses: the binder folds them into one
//! string argument which the evaluator decodes.

/// Marks the folded clause argument.
pub const MARK: &str = "TRIX$JSON:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Act {
    #[default]
    Unset,
    Null,
    Error,
    Default,
    EmptyArray,
    EmptyObject,
    True,
    False,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wrapper {
    #[default]
    Unset,
    Without,
    Unconditional,
    Conditional,
}

#[derive(Debug, Clone, Default)]
pub struct Spec {
    /// The `RETURNING` data type, as written.
    pub returning: Option<String>,
    pub wrapper: Wrapper,
    pub on_empty: Act,
    pub on_error: Act,
    pub default_empty: Option<String>,
    pub default_error: Option<String>,
}

impl Spec {
    /// The compact form the evaluator reads back: `wrapper|empty|error`.
    pub fn encode(&self) -> String {
        let act = |act: Act| match act {
            Act::Unset => 'U',
            Act::Null => 'N',
            Act::Error => 'E',
            Act::Default => 'D',
            Act::EmptyArray => 'A',
            Act::EmptyObject => 'O',
            Act::True => 'T',
            Act::False => 'F',
        };
        let wrapper = match self.wrapper {
            Wrapper::Unset => 'U',
            Wrapper::Without => 'W',
            Wrapper::Unconditional => 'A',
            Wrapper::Conditional => 'C',
        };
        format!(
            "{MARK}{wrapper}{}{}",
            act(self.on_empty),
            act(self.on_error)
        )
    }
}

/// Read an encoded spec: wrapper, empty action, error action.
pub fn decode(encoded: &str) -> Option<(Wrapper, Act, Act)> {
    let body = encoded.strip_prefix(MARK)?;
    let mut chars = body.chars();
    let wrapper = match chars.next()? {
        'W' => Wrapper::Without,
        'A' => Wrapper::Unconditional,
        'C' => Wrapper::Conditional,
        _ => Wrapper::Unset,
    };
    let act = |c: char| match c {
        'N' => Act::Null,
        'E' => Act::Error,
        'D' => Act::Default,
        'A' => Act::EmptyArray,
        'O' => Act::EmptyObject,
        'T' => Act::True,
        'F' => Act::False,
        _ => Act::Unset,
    };
    Some((wrapper, act(chars.next()?), act(chars.next()?)))
}
