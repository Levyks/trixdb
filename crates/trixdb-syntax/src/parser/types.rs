//! Data types, as each vendor spells them.

use smol_str::{SmolStr, format_smolstr};

use super::{Parser, Result};
use crate::ast::*;
use crate::keyword::Kw;
use crate::lexer::Tk;

impl Parser<'_> {
    /// `(n)`, or nothing.
    fn size(&mut self) -> Result<Option<u64>> {
        if !self.eat(Tk::LParen) {
            return Ok(None);
        }
        let size = self.parse_uint()?;
        self.expect(Tk::RParen)?;
        Ok(Some(size))
    }

    fn length(&mut self) -> Result<Length> {
        if !self.eat(Tk::LParen) {
            return Ok(Length::default());
        }
        let length = Some(self.parse_uint()?);
        let unit = if self.eat_kw(Kw::Char) || self.eat_word("CHARACTERS") {
            Some(LengthUnit::Char)
        } else if self.eat_kw(Kw::Byte) || self.eat_word("OCTETS") {
            Some(LengthUnit::Byte)
        } else {
            None
        };
        self.expect(Tk::RParen)?;
        Ok(Length { length, unit })
    }

    /// `[SIGNED | UNSIGNED]` after a number type of MySQL.
    fn unsigned(&mut self) -> bool {
        let _ = self.dialect.is_mysql() && self.eat_kw(Kw::Signed);
        self.eat_kw(Kw::Unsigned)
    }

    fn width(&mut self) -> Result<Width> {
        Ok(Width {
            digits: self.size()?,
            unsigned: self.unsigned(),
        })
    }

    fn precision(&mut self) -> Result<Precision> {
        let mut info = Precision::default();
        if self.eat(Tk::LParen) {
            info.precision = Some(self.parse_uint()?);
            if self.eat(Tk::Comma) {
                info.scale = Some(self.signed_int()?);
            }
            self.expect(Tk::RParen)?;
        }
        info.unsigned = self.unsigned();
        Ok(info)
    }

    /// An integer with an optional sign.
    pub fn signed_int(&mut self) -> Result<i64> {
        let first = self.position();
        let negative = self.eat(Tk::Minus);
        let _ = !negative && self.eat(Tk::Plus);
        let token = self.peek();
        let digits = self.text(token);
        if token.kind == Tk::Number {
            let value = if negative {
                format_smolstr!("-{digits}").parse()
            } else {
                digits.parse()
            };
            if let Ok(value) = value {
                self.at += 1;
                return Ok(value);
            }
        }
        self.at = first;
        Err(self.expected("an integer"))
    }

    fn time_zone(&mut self) -> Result<TimeZone> {
        if self.is_kw(Kw::Without) && self.nth(1).is(Kw::Time) {
            self.at += 1;
            self.expect_kws(&[Kw::Time, Kw::Zone])?;
        } else if self.is_kw(Kw::With) && self.nth(1).is(Kw::Time) {
            self.at += 1;
            self.expect_kws(&[Kw::Time, Kw::Zone])?;
            return Ok(TimeZone::With);
        } else if self.eat_kws(&[Kw::With, Kw::Local]) {
            self.expect_kws(&[Kw::Time, Kw::Zone])?;
            return Ok(TimeZone::WithLocal);
        }
        Ok(TimeZone::None)
    }

    pub fn parse_data_type(&mut self) -> Result<DataType> {
        let token = self.peek();
        let mysql = self.dialect.is_mysql();
        if token.kind != Tk::Word {
            if token.kind == Tk::QuotedName {
                return self.custom_type();
            }
            return Err(self.expected("a data type name"));
        }
        self.at += 1;
        Ok(match token.kw {
            Kw::Bool | Kw::Boolean => DataType::Boolean,
            Kw::Tinyint => DataType::TinyInt(self.width()?),
            Kw::Smallint | Kw::Int2 => DataType::SmallInt(self.width()?),
            Kw::Mediumint => DataType::MediumInt(self.width()?),
            Kw::Int | Kw::Integer | Kw::Int4 => DataType::Int(self.width()?),
            Kw::Bigint | Kw::Int8 => DataType::BigInt(self.width()?),
            Kw::Signed | Kw::Unsigned => {
                let _ = self.eat_kw(Kw::Integer) || self.eat_kw(Kw::Int);
                DataType::Whole {
                    unsigned: token.is(Kw::Unsigned),
                }
            }
            Kw::Decimal | Kw::Dec | Kw::Numeric => DataType::Decimal(self.precision()?),
            Kw::Fixed if mysql => DataType::Decimal(self.precision()?),
            Kw::Float => DataType::Float(self.precision()?),
            Kw::Real => DataType::Real {
                unsigned: self.unsigned(),
            },
            Kw::Double => {
                let _ = self.eat_kw(Kw::Precision);
                DataType::Double(self.precision()?)
            }
            Kw::Number if !mysql => self.number_type()?,
            Kw::BinaryFloat if !mysql => DataType::BinaryFloat,
            Kw::BinaryDouble if !mysql => DataType::BinaryDouble,
            Kw::Char | Kw::Character => {
                if self.eat_kw(Kw::Varying) {
                    DataType::Varchar(self.length()?)
                } else if self.is_kw(Kw::Long) || self.is_word("LARGE") {
                    self.expect_word("LARGE")?;
                    self.expect_kw(Kw::Object)?;
                    self.length()?;
                    DataType::Clob
                } else {
                    DataType::Char(self.length()?)
                }
            }
            Kw::Varchar => DataType::Varchar(self.length()?),
            Kw::Varchar2 if !mysql => DataType::Varchar(self.length()?),
            Kw::Nchar => DataType::Nchar(self.length()?),
            Kw::Nvarchar => DataType::Nvarchar(self.length()?),
            Kw::Nvarchar2 if !mysql => DataType::Nvarchar(self.length()?),
            Kw::National => {
                if self.eat_kw(Kw::Varchar) {
                    DataType::Nvarchar(self.length()?)
                } else if self.eat_kw(Kw::Char) || self.eat_kw(Kw::Character) {
                    if self.eat_kw(Kw::Varying) {
                        DataType::Nvarchar(self.length()?)
                    } else {
                        DataType::Nchar(self.length()?)
                    }
                } else {
                    return Err(self.expected("CHAR or VARCHAR after NATIONAL"));
                }
            }
            Kw::Clob => {
                self.length()?;
                DataType::Clob
            }
            Kw::Nclob => DataType::Nclob,
            Kw::Long if !mysql && self.eat_kw(Kw::Raw) => DataType::LongRaw,
            Kw::Long => DataType::Long,
            Kw::Raw if !mysql => DataType::Raw(self.size()?),
            Kw::Rowid if !mysql => DataType::RowId { universal: false },
            Kw::Urowid if !mysql => {
                self.size()?;
                DataType::RowId { universal: true }
            }
            Kw::Tinytext => DataType::Text(BlobSize::Tiny),
            Kw::Text => {
                self.size()?;
                DataType::Text(BlobSize::Regular)
            }
            Kw::Mediumtext => DataType::Text(BlobSize::Medium),
            Kw::Longtext => DataType::Text(BlobSize::Long),
            Kw::Tinyblob => DataType::Blob(BlobSize::Tiny),
            Kw::Blob => {
                self.size()?;
                DataType::Blob(BlobSize::Regular)
            }
            Kw::Mediumblob => DataType::Blob(BlobSize::Medium),
            Kw::Longblob => DataType::Blob(BlobSize::Long),
            Kw::Binary => DataType::Binary(self.size()?),
            Kw::Varbinary => DataType::Varbinary(self.size()?),
            Kw::Bit => DataType::Bit(self.size()?),
            Kw::Date => DataType::Date,
            Kw::Datetime => DataType::Datetime(self.size()?),
            Kw::Time => {
                let precision = self.size()?;
                self.time_zone()?;
                DataType::Time(precision)
            }
            Kw::Timestamp => DataType::Timestamp {
                precision: self.size()?,
                zone: self.time_zone()?,
            },
            Kw::Interval => self.interval_type()?,
            Kw::Json => DataType::Json,
            Kw::Uuid => DataType::Uuid,
            Kw::Year if mysql => DataType::Year(self.size()?),
            Kw::Enum => DataType::Enum(self.parenthesized(Self::parse_string)?),
            Kw::Set => DataType::Set(self.parenthesized(Self::parse_string)?),
            _ => {
                self.at -= 1;
                self.custom_type()?
            }
        })
    }

    fn number_type(&mut self) -> Result<DataType> {
        let (mut star, mut precision, mut scale) = (false, None, None);
        if self.eat(Tk::LParen) {
            star = self.eat(Tk::Star);
            if !star {
                precision = Some(self.parse_uint()?);
            }
            if self.eat(Tk::Comma) {
                scale = Some(self.signed_int()?);
            }
            self.expect(Tk::RParen)?;
        }
        Ok(DataType::Number {
            star,
            precision,
            scale,
        })
    }

    /// `YEAR[(p)] TO MONTH` or `DAY[(p)] TO SECOND[(f)]`
    fn interval_type(&mut self) -> Result<DataType> {
        if self.eat_kw(Kw::Year) {
            let precision = self.size()?;
            self.expect_kws(&[Kw::To, Kw::Month])?;
            return Ok(DataType::IntervalYearToMonth { precision });
        }
        if !self.eat_kw(Kw::Day) {
            return Err(self.expected("YEAR TO MONTH or DAY TO SECOND after INTERVAL"));
        }
        let day = self.size()?;
        self.expect_kws(&[Kw::To, Kw::Second])?;
        Ok(DataType::IntervalDayToSecond {
            day,
            fraction: self.size()?,
        })
    }

    fn custom_type(&mut self) -> Result<DataType> {
        let name = self.parse_object_name()?;
        let mut modifiers = Vec::new();
        if self.eat(Tk::LParen) {
            loop {
                let first = self.position();
                while !matches!(self.kind(), Tk::Comma | Tk::RParen | Tk::LParen | Tk::End) {
                    self.advance();
                }
                modifiers.push(SmolStr::new(self.text_from(first)));
                if !self.eat(Tk::Comma) {
                    break;
                }
            }
            self.expect(Tk::RParen)?;
        }
        Ok(DataType::Custom(Box::new((name, modifiers))))
    }

    /// The type of a cast, which MySQL spells in its own ways.
    pub fn parse_cast_type(&mut self) -> Result<DataType> {
        if !self.dialect.is_mysql() {
            return self.parse_data_type();
        }
        match self.kw() {
            Kw::Char | Kw::Character => {
                self.at += 1;
                let length = self.size()?;
                let charset = if self.eat_kw(Kw::Charset)
                    || self.eat_kws(&[Kw::Character, Kw::Set])
                    || self.eat_kws(&[Kw::Char, Kw::Set])
                {
                    self.parse_ident()?.value.to_lowercase().into()
                } else if self.eat_kw(Kw::Ascii) {
                    "latin1".into()
                } else if self.eat_kw(Kw::Unicode) {
                    "ucs2".into()
                } else {
                    return Ok(DataType::Char(Length { length, unit: None }));
                };
                Ok(DataType::CharIn { length, charset })
            }
            _ => self.parse_data_type(),
        }
    }
}
