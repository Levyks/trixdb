use std::collections::HashMap;

use crate::params::{InvalidParameters, ParameterType};

#[derive(Debug)]
pub enum Command<'a> {
    Quit,
    InitDb(&'a [u8]),
    Query(&'a [u8]),
    Ping,
    Prepare(&'a [u8]),
    Execute {
        id: u32,
        flags: u8,
        parameters: &'a [u8],
    },
    LongData {
        id: u32,
        parameter: u16,
        data: &'a [u8],
    },
    Close(u32),
    Reset(u32),
    ResetConnection,
    Unsupported(u8),
}

pub fn command(input: &[u8]) -> Result<Command<'_>, InvalidParameters> {
    let (&code, body) = input.split_first().ok_or(InvalidParameters)?;
    let id = || -> Result<u32, InvalidParameters> {
        Ok(u32::from_le_bytes(
            body.get(..4)
                .ok_or(InvalidParameters)?
                .try_into()
                .map_err(|_| InvalidParameters)?,
        ))
    };
    Ok(match code {
        1 if body.is_empty() => Command::Quit,
        2 => Command::InitDb(body),
        3 => Command::Query(body),
        14 if body.is_empty() => Command::Ping,
        22 => Command::Prepare(body),
        23 => {
            if body.len() < 9 || body[5..9] != [1, 0, 0, 0] {
                return Err(InvalidParameters);
            }
            Command::Execute {
                id: id()?,
                flags: body[4],
                parameters: &body[9..],
            }
        }
        24 => {
            let p = body.get(4..6).ok_or(InvalidParameters)?;
            Command::LongData {
                id: id()?,
                parameter: u16::from_le_bytes([p[0], p[1]]),
                data: &body[6..],
            }
        }
        25 if body.len() == 4 => Command::Close(id()?),
        26 if body.len() == 4 => Command::Reset(id()?),
        31 if body.is_empty() => Command::ResetConnection,
        1 | 14 | 25 | 26 | 31 => return Err(InvalidParameters),
        _ => Command::Unsupported(code),
    })
}

/// Per-statement protocol state. Reset releases long data and retains the
/// last parameter types, as subsequent executions may reuse them.
#[derive(Default)]
pub struct Statement {
    pub parameter_count: usize,
    pub types: Vec<ParameterType>,
    pub long: HashMap<u16, Vec<u8>>,
}

impl Statement {
    pub fn reset(&mut self) {
        self.long.clear();
    }
}

/// The connection budget includes all pending long-data fragments.
#[derive(Default)]
pub struct LongDataBudget {
    used: usize,
}

impl LongDataBudget {
    pub fn append(
        &mut self,
        statement: &mut Statement,
        count: usize,
        index: u16,
        data: &[u8],
        limit: usize,
    ) -> Result<(), InvalidParameters> {
        if usize::from(index) >= count {
            return Err(InvalidParameters);
        }
        let charge = data
            .len()
            .checked_add(usize::from(!statement.long.contains_key(&index)))
            .ok_or(InvalidParameters)?;
        let next = self.used.checked_add(charge).ok_or(InvalidParameters)?;
        if next > limit {
            return Err(InvalidParameters);
        }
        // Charge each entry even for an empty value, which differs from no long data.
        statement
            .long
            .entry(index)
            .or_default()
            .extend_from_slice(data);
        self.used = next;
        Ok(())
    }

    pub fn clear(&mut self, statement: &mut Statement) {
        for data in statement.long.values() {
            self.used = self.used.saturating_sub(data.len().saturating_add(1));
        }
        statement.reset();
    }

    pub fn used(&self) -> usize {
        self.used
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_and_long_data_are_bounded() {
        assert!(command(&[23, 1]).is_err());
        assert!(command(&[25, 1, 0, 0, 0, 1]).is_err());
        assert!(matches!(
            command(&[24, 1, 0, 0, 0, 2, 0, 42]),
            Ok(Command::LongData {
                id: 1,
                parameter: 2,
                data: [42]
            })
        ));
        let mut budget = LongDataBudget::default();
        let mut first = Statement::default();
        let mut second = Statement::default();
        budget.append(&mut first, 1, 0, b"abc", 4).unwrap();
        assert!(budget.append(&mut second, 1, 0, b"ab", 4).is_err());
        budget.clear(&mut first);
        budget.append(&mut second, 1, 0, b"ab", 4).unwrap();
        assert_eq!(budget.used(), 3);
    }
}
