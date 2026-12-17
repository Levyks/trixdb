//! The options of `CREATE SEQUENCE`, `ALTER SEQUENCE` and identity columns,
//! which come in any order.

use sqlparser::ast::ObjectName;
use trixdb_core::DbError;

use super::reader::Reader;
use crate::raise;

/// The options as written; `None` inside an option is its `NO` form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SequenceOptions {
    pub start: Option<StartWith>,
    pub restart: bool,
    pub increment: Option<i128>,
    pub min_value: Option<Option<i128>>,
    pub max_value: Option<Option<i128>>,
    pub cycle: Option<bool>,
    pub cache: Option<Option<i128>>,
    pub order: Option<bool>,
    pub keep: Option<bool>,
    pub session: Option<bool>,
    /// `SCALE`, with whether it is `EXTEND`ed.
    pub scale: Option<Option<bool>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartWith {
    Value(i128),
    /// `LIMIT VALUE`: past the highest value an identity column holds.
    LimitValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateSequence {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub options: SequenceOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterSequence {
    pub name: ObjectName,
    pub if_exists: bool,
    pub options: SequenceOptions,
}

/// Set an option once.
fn once<T>(slot: &mut Option<T>, value: T, word: &str) -> Result<(), DbError> {
    if slot.replace(value).is_some() {
        return Err(raise::duplicate_sequence_option(word));
    }
    Ok(())
}

pub(super) fn options(reader: &mut Reader<'_>) -> Result<SequenceOptions, DbError> {
    let mut options = SequenceOptions::default();
    loop {
        if reader.eat("START WITH") || reader.eat("START") {
            let start = if reader.eat("LIMIT VALUE") {
                StartWith::LimitValue
            } else {
                StartWith::Value(reader.integer()?)
            };
            once(&mut options.start, start, "START WITH")?;
        } else if reader.eat("RESTART") {
            options.restart = true;
        } else if reader.eat("INCREMENT BY") || reader.eat("INCREMENT") {
            let value = reader.integer()?;
            once(&mut options.increment, value, "INCREMENT BY")?;
        } else if reader.eat("MINVALUE") {
            let value = reader.integer()?;
            once(&mut options.min_value, Some(value), "MINVALUE/NOMINVALUE")?;
        } else if reader.eat("NOMINVALUE") || reader.eat("NO MINVALUE") {
            once(&mut options.min_value, None, "MINVALUE/NOMINVALUE")?;
        } else if reader.eat("MAXVALUE") {
            let value = reader.integer()?;
            once(&mut options.max_value, Some(value), "MAXVALUE/NOMAXVALUE")?;
        } else if reader.eat("NOMAXVALUE") || reader.eat("NO MAXVALUE") {
            once(&mut options.max_value, None, "MAXVALUE/NOMAXVALUE")?;
        } else if reader.eat("CYCLE") {
            once(&mut options.cycle, true, "CYCLE/NOCYCLE")?;
        } else if reader.eat("NOCYCLE") || reader.eat("NO CYCLE") {
            once(&mut options.cycle, false, "CYCLE/NOCYCLE")?;
        } else if reader.eat("CACHE") {
            let value = reader.integer()?;
            once(&mut options.cache, Some(value), "CACHE/NOCACHE")?;
        } else if reader.eat("NOCACHE") || reader.eat("NO CACHE") {
            once(&mut options.cache, None, "CACHE/NOCACHE")?;
        } else if reader.eat("ORDER") {
            once(&mut options.order, true, "ORDER/NOORDER")?;
        } else if reader.eat("NOORDER") || reader.eat("NO ORDER") {
            once(&mut options.order, false, "ORDER/NOORDER")?;
        } else if reader.eat("KEEP") {
            once(&mut options.keep, true, "KEEP/NOKEEP")?;
        } else if reader.eat("NOKEEP") || reader.eat("NO KEEP") {
            once(&mut options.keep, false, "KEEP/NOKEEP")?;
        } else if reader.eat("SESSION") {
            once(&mut options.session, true, "SESSION/GLOBAL")?;
        } else if reader.eat("GLOBAL") {
            once(&mut options.session, false, "SESSION/GLOBAL")?;
        } else if reader.eat("SCALE") {
            let extend = reader.eat("EXTEND");
            if !extend {
                reader.eat("NOEXTEND");
            }
            once(&mut options.scale, Some(extend), "SCALE/NOSCALE")?;
        } else if reader.eat("NOSCALE") {
            once(&mut options.scale, None, "SCALE/NOSCALE")?;
        } else if !reader.eat("NOSHARD") {
            return Ok(options);
        }
    }
}

pub(super) fn create(reader: &mut Reader<'_>) -> Result<CreateSequence, DbError> {
    let if_not_exists = reader.eat("IF NOT EXISTS");
    Ok(CreateSequence {
        name: reader
            .object_name()
            .map_err(|_| raise::invalid_sequence_name())?,
        if_not_exists,
        options: options(reader)?,
    })
}

pub(super) fn alter(reader: &mut Reader<'_>) -> Result<AlterSequence, DbError> {
    let if_exists = reader.eat("IF EXISTS");
    let name = reader
        .object_name()
        .map_err(|_| raise::invalid_sequence_name())?;
    let options = options(reader)?;
    if options == SequenceOptions::default() {
        return Err(if reader.at_end() {
            raise::no_alter_sequence_option()
        } else {
            raise::invalid_option()
        });
    }
    Ok(AlterSequence {
        name,
        if_exists,
        options,
    })
}
