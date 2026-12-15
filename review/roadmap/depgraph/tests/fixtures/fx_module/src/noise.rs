// Lifetimes, chars and strings that must not confuse the lexer.
pub fn f<'a>(x: &'a str) -> (&'a str, char, u8, &'static str) {
    (x, '\'', b'x', "\" crate::high::X \\")
}
macro_rules! m { () => { $crate::high::Thing }; }
pub fn raw() -> &'static str { r##"crate::high::"# Thing"## }
