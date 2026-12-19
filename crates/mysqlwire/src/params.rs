use std::collections::HashMap;

/// A binary protocol parameter, borrowing variable-length data from the
/// request or the statement's long-data buffer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Parameter<'a> {
    Null,
    Signed(i64),
    Unsigned(u64),
    Float(f64),
    Bytes(&'a [u8]),
    Date(&'a [u8]),
    DateTime(&'a [u8]),
    Time(&'a [u8]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParameterType {
    pub code: u8,
    pub unsigned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidParameters;

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], InvalidParameters> {
    let (head, tail) = input.split_at_checked(n).ok_or(InvalidParameters)?;
    *input = tail;
    Ok(head)
}

fn length(input: &mut &[u8]) -> Result<usize, InvalidParameters> {
    let tag = take(input, 1)?[0];
    let value = match tag {
        0..=250 => u64::from(tag),
        252 => {
            let b = take(input, 2)?;
            u64::from(u16::from_le_bytes([b[0], b[1]]))
        }
        253 => {
            let b = take(input, 3)?;
            u64::from(u32::from_le_bytes([b[0], b[1], b[2], 0]))
        }
        254 => u64::from_le_bytes(take(input, 8)?.try_into().map_err(|_| InvalidParameters)?),
        _ => return Err(InvalidParameters),
    };
    usize::try_from(value).map_err(|_| InvalidParameters)
}

/// Decode the parameter section of COM_STMT_EXECUTE. Type changes are
/// published only after the entire body has been validated.
pub fn parameters<'a>(
    mut input: &'a [u8],
    count: usize,
    types: &mut Vec<ParameterType>,
    long: &'a HashMap<u16, Vec<u8>>,
    values: &mut Vec<Parameter<'a>>,
) -> Result<(), InvalidParameters> {
    values.clear();
    if count == 0 {
        return if input.is_empty() {
            Ok(())
        } else {
            Err(InvalidParameters)
        };
    }
    if count > usize::from(u16::MAX) {
        return Err(InvalidParameters);
    }
    let nulls = take(&mut input, count.div_ceil(8))?;
    let new_types = take(&mut input, 1)?[0];
    let raw_types = match new_types {
        0 if types.len() == count => None,
        1 => Some(take(&mut input, count * 2)?),
        _ => return Err(InvalidParameters),
    };
    for i in 0..count {
        let ty = match raw_types {
            Some(raw) => ParameterType {
                code: raw[2 * i],
                unsigned: raw[2 * i + 1] & 0x80 != 0,
            },
            None => types[i],
        };
        let value = if nulls[i / 8] & (1 << (i % 8)) != 0 {
            Parameter::Null
        } else if let Some(bytes) = long.get(&(i as u16)) {
            Parameter::Bytes(bytes)
        } else {
            match ty.code {
                6 => Parameter::Null,
                1 | 2 | 3 | 8 | 9 | 13 => {
                    let size = match ty.code {
                        1 => 1,
                        2 | 13 => 2,
                        3 | 9 => 4,
                        _ => 8,
                    };
                    let bytes = take(&mut input, size)?;
                    let mut full = [0u8; 8];
                    full[..size].copy_from_slice(bytes);
                    let n = u64::from_le_bytes(full);
                    if ty.unsigned {
                        Parameter::Unsigned(n)
                    } else {
                        let shift = 64 - size * 8;
                        Parameter::Signed(((n << shift) as i64) >> shift)
                    }
                }
                4 => Parameter::Float(f64::from(f32::from_le_bytes(
                    take(&mut input, 4)?
                        .try_into()
                        .map_err(|_| InvalidParameters)?,
                ))),
                5 => Parameter::Float(f64::from_le_bytes(
                    take(&mut input, 8)?
                        .try_into()
                        .map_err(|_| InvalidParameters)?,
                )),
                7 | 10 | 11 | 12 => {
                    let len = usize::from(take(&mut input, 1)?[0]);
                    let bytes = take(&mut input, len)?;
                    match ty.code {
                        10 => Parameter::Date(bytes),
                        11 => Parameter::Time(bytes),
                        _ => Parameter::DateTime(bytes),
                    }
                }
                0 | 15 | 16 | 245..=255 => {
                    let len = length(&mut input)?;
                    Parameter::Bytes(take(&mut input, len)?)
                }
                _ => return Err(InvalidParameters),
            }
        };
        values.push(value);
    }
    if !input.is_empty() {
        return Err(InvalidParameters);
    }
    if let Some(raw) = raw_types {
        types.clear();
        types.extend(raw.as_chunks::<2>().0.iter().map(|b| ParameterType {
            code: b[0],
            unsigned: b[1] & 0x80 != 0,
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_types_reuse_and_atomic_failure() {
        let mut types = Vec::new();
        let long = HashMap::new();
        let mut values = Vec::new();
        // Nine parameters span two bitmap bytes.
        let mut packet = vec![0xfe, 0x01, 1];
        for _ in 0..9 {
            packet.extend_from_slice(&[1, 0x80]);
        }
        packet.push(255);
        parameters(&packet, 9, &mut types, &long, &mut values).unwrap();
        assert_eq!(values[0], Parameter::Unsigned(255));
        assert!(values[1..].iter().all(|v| *v == Parameter::Null));
        let saved = types.clone();
        assert!(parameters(&[0, 1, 5, 0, 0], 1, &mut types, &long, &mut values).is_err());
        assert_eq!(types, saved);
        parameters(&[1, 0], 1, &mut types, &long, &mut values).unwrap_err();
    }

    #[test]
    fn long_data_and_reused_types() {
        let mut types = vec![ParameterType {
            code: 253,
            unsigned: false,
        }];
        let long = HashMap::from([(0, b"hello".to_vec())]);
        let mut values = Vec::new();
        parameters(&[0, 0], 1, &mut types, &long, &mut values).unwrap();
        assert_eq!(values, [Parameter::Bytes(b"hello")]);
    }
}
