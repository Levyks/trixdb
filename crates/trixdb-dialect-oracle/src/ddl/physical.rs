//! Clauses that describe how Oracle lays out its files. They have no
//! counterpart here and no effect a statement could observe, so they are
//! checked for their form and dropped. Anything that would change what is
//! stored or returned does not belong in this module.

use sqlparser::tokenizer::Token;
use trixdb_core::DbError;

use super::reader::Reader;
use crate::raise;

/// Read one such clause, if the cursor is at one.
pub(super) fn attribute(reader: &mut Reader<'_>) -> Result<bool, DbError> {
    for word in ["PCTFREE", "PCTUSED", "INITRANS", "MAXTRANS", "PCTTHRESHOLD"] {
        if reader.eat(word) {
            reader.integer()?;
            return Ok(true);
        }
    }
    if reader.eat("TABLESPACE") {
        reader.name()?;
        return Ok(true);
    }
    if reader.eat("STORAGE") {
        reader.open()?;
        reader.skip_enclosed()?;
        return Ok(true);
    }
    if reader.eat("PARALLEL") {
        if reader.at_number() {
            reader.integer()?;
        } else if reader.eat_token(&Token::LParen) {
            reader.skip_enclosed()?;
        }
        return Ok(true);
    }
    if reader.eat("COMPRESS") {
        for words in [
            "BASIC",
            "FOR OLTP",
            "FOR ALL OPERATIONS",
            "FOR DIRECT_LOAD OPERATIONS",
            "FOR QUERY LOW",
            "FOR QUERY HIGH",
            "FOR QUERY",
            "FOR ARCHIVE LOW",
            "FOR ARCHIVE HIGH",
            "FOR ARCHIVE",
        ] {
            if reader.eat(words) {
                return Ok(true);
            }
        }
        if reader.at_number() {
            reader.integer()?;
        }
        return Ok(true);
    }
    if reader.eat("ROW STORE COMPRESS") || reader.eat("COLUMN STORE COMPRESS") {
        for words in ["BASIC", "ADVANCED", "FOR QUERY", "FOR ARCHIVE", "LOW", "HIGH"] {
            reader.eat(words);
        }
        return Ok(true);
    }
    if reader.eat("SEGMENT CREATION") {
        if reader.eat("IMMEDIATE") || reader.eat("DEFERRED") {
            return Ok(true);
        }
        return Err(raise::invalid_option());
    }
    if reader.eat("FLASH_CACHE") || reader.eat("CELL_FLASH_CACHE") || reader.eat("BUFFER_POOL") {
        reader.name()?;
        return Ok(true);
    }
    if reader.eat("RESULT_CACHE") {
        reader.open()?;
        reader.skip_enclosed()?;
        return Ok(true);
    }
    // Where large values live; their contents and limits do not depend on it.
    if reader.at("LOB") || reader.at("VARRAY") {
        let from = reader.position();
        let lob = reader.eat("LOB");
        if lob {
            if !reader.eat_token(&Token::LParen) {
                reader.rewind(from);
                return Ok(false);
            }
            reader.skip_enclosed()?;
        } else {
            reader.eat("VARRAY");
            reader.object_name()?;
        }
        if !reader.eat("STORE AS") {
            reader.rewind(from);
            return Ok(false);
        }
        for word in ["SECUREFILE", "BASICFILE", "LOB"] {
            reader.eat(word);
        }
        if matches!(reader.peek(), Some(Token::Word(_))) && !reader.at("LOB") {
            reader.name()?;
        }
        if reader.eat_token(&Token::LParen) {
            reader.skip_enclosed()?;
        }
        return Ok(true);
    }
    for words in [
        "LOGGING",
        "NOLOGGING",
        "FILESYSTEM_LIKE_LOGGING",
        "NOPARALLEL",
        "CACHE",
        "NOCACHE",
        "NOCOMPRESS",
        "ROWDEPENDENCIES",
        "NOROWDEPENDENCIES",
        "MONITORING",
        "NOMONITORING",
        "ROW STORE",
        "COLUMN STORE",
        "NO INMEMORY",
        "INMEMORY",
        "ORGANIZATION HEAP",
        "NO FLASHBACK ARCHIVE",
    ] {
        if reader.eat(words) {
            return Ok(true);
        }
    }
    Ok(false)
}
