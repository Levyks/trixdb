// use crate::high::Thing;
/* use crate::high::Thing; /* nested use crate::high::Other; */ still comment */
use crate::mid::Ok1;

const S: &str = "use crate::high::Thing; sqlparser::ast::Statement";
const R: &str = r#"crate::high::Thing "quoted" sqlparser::ast::Statement"#;

// The forbidden edge is hidden inside a nested use group:
use crate::{
    mid::{self as m, Ok2},
    high::{inner::{self, Deep}, Other},
};

pub fn parse(x: sqlparser::ast::Statement) -> usize {
    let _ = (m::Ok1, Ok1, Ok2, inner::Deep, Deep, Other);
    0
}

#[cfg(test)]
mod tests {
    use crate::high::Thing;
    use sqlparser::ast::Statement;
}

#[cfg(all(test, feature = "x"))]
fn only_in_tests() -> crate::high::Thing { unreachable!() }

#[cfg(not(test))]
fn production() -> Option<crate::mid::Ok1> { None }

#[test]
fn a_test_fn() { let _ = crate::high::Thing; }
