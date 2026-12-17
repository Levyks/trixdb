//! `PARTITION BY` clauses and the partition maintenance operations of
//! `ALTER TABLE`.

use sqlparser::ast::{Ident, ObjectName};
use sqlparser::tokenizer::Token;
use trixdb_core::DbError;

use super::reader::{Reader, StoredExpr};
use crate::raise;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionMethod {
    Range,
    List,
    Hash,
}

/// One value of a partition bound or list.
#[derive(Debug, Clone, PartialEq)]
pub enum BoundValue {
    Expr(StoredExpr),
    /// `MAXVALUE` of a range.
    MaxValue,
    /// `DEFAULT` of a list: every value no other partition names.
    Default,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PartitionItem {
    pub name: Option<Ident>,
    /// Exclusive upper bound, one value per key column.
    pub less_than: Option<Vec<BoundValue>>,
    /// Listed keys, each with one value per key column.
    pub values: Option<Vec<Vec<BoundValue>>>,
    pub subpartitions: Vec<PartitionItem>,
    /// `SUBPARTITIONS n`.
    pub subpartition_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Partitioning {
    pub method: PartitionMethod,
    pub columns: Vec<Ident>,
    pub interval: Option<StoredExpr>,
    /// `LIST ... AUTOMATIC`.
    pub automatic: bool,
    pub partitions: Vec<PartitionItem>,
    /// `PARTITIONS n` of a hash method.
    pub count: Option<u32>,
    /// The second level; its `partitions` are the subpartition template.
    pub sub: Option<Box<Partitioning>>,
    /// How long partitions are kept, a TrixDB extension.
    pub retention: Option<StoredExpr>,
}

/// What an operation names one partition by.
#[derive(Debug, Clone, PartialEq)]
pub enum PartitionRef {
    Named(Ident),
    /// `PARTITION FOR (values)`.
    For(Vec<StoredExpr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PartitionOp {
    Add {
        sub_of: Option<PartitionRef>,
        partitions: Vec<PartitionItem>,
    },
    Drop {
        sub: bool,
        partitions: Vec<PartitionRef>,
    },
    Truncate {
        sub: bool,
        partitions: Vec<PartitionRef>,
        cascade: bool,
    },
    /// `SPLIT PARTITION p AT (bound)`, `VALUES (list)` or `INTO (...)`.
    Split {
        partition: PartitionRef,
        at: Option<Vec<BoundValue>>,
        values: Option<Vec<Vec<BoundValue>>>,
        into: Vec<PartitionItem>,
    },
    Merge {
        partitions: Vec<PartitionRef>,
        /// `MERGE PARTITIONS a TO b`.
        through: bool,
        into: Option<PartitionItem>,
    },
    Exchange {
        sub: bool,
        partition: PartitionRef,
        table: ObjectName,
        /// `WITH`/`WITHOUT VALIDATION`.
        validated: bool,
        including_indexes: bool,
    },
    Move {
        sub: bool,
        partition: PartitionRef,
    },
    Rename {
        sub: bool,
        partition: PartitionRef,
        to: Ident,
    },
    Coalesce,
    ChangeValues {
        partition: PartitionRef,
        values: Vec<Vec<BoundValue>>,
        add: bool,
    },
    SetInterval(Option<StoredExpr>),
}

/// The operation and what it says about global indexes.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionChange {
    pub op: PartitionOp,
    /// `UPDATE [GLOBAL] INDEXES`.
    pub update_indexes: bool,
}

pub(super) fn partitioning(reader: &mut Reader<'_>) -> Result<Partitioning, DbError> {
    reader.expect("PARTITION BY")?;
    let mut clause = level(reader)?;
    if reader.eat("SUBPARTITION BY") {
        let mut sub = level(reader)?;
        if reader.eat("SUBPARTITION TEMPLATE") {
            if reader.at_number() {
                sub.count = Some(count(reader)?);
            } else {
                sub.partitions = reader.parenthesized(|reader| item(reader, "SUBPARTITION"))?;
            }
        } else if reader.eat("SUBPARTITIONS") {
            sub.count = Some(count(reader)?);
            store_in(reader)?;
        }
        clause.sub = Some(Box::new(sub));
    }
    loop {
        if reader.eat("PARTITIONS") {
            clause.count = Some(count(reader)?);
            store_in(reader)?;
        } else if reader.at_token(&Token::LParen) && clause.partitions.is_empty() {
            clause.partitions = reader.parenthesized(|reader| item(reader, "PARTITION"))?;
        } else if reader.eat("RETENTION") {
            clause.retention = Some(reader.enclosed()?);
        } else {
            break;
        }
    }
    Ok(clause)
}

fn store_in(reader: &mut Reader<'_>) -> Result<(), DbError> {
    if reader.eat("STORE IN") {
        reader.names()?;
    }
    Ok(())
}

fn count(reader: &mut Reader<'_>) -> Result<u32, DbError> {
    u32::try_from(reader.integer()?)
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(raise::missing_or_invalid_integer)
}

fn level(reader: &mut Reader<'_>) -> Result<Partitioning, DbError> {
    let method = if reader.eat("RANGE") {
        PartitionMethod::Range
    } else if reader.eat("LIST") {
        PartitionMethod::List
    } else if reader.eat("HASH") {
        PartitionMethod::Hash
    } else if reader.at("REFERENCE") || reader.at("SYSTEM") || reader.at("CONSISTENT") {
        return Err(DbError::Unsupported(
            "REFERENCE and SYSTEM partitioning are not supported".into(),
        ));
    } else {
        return Err(raise::missing_keyword("RANGE"));
    };
    let columns = reader.names()?;
    let automatic = method == PartitionMethod::List && reader.eat("AUTOMATIC");
    let interval = if method == PartitionMethod::Range && reader.eat("INTERVAL") {
        let interval = reader.enclosed()?;
        store_in(reader)?;
        Some(interval)
    } else {
        None
    };
    Ok(Partitioning {
        method,
        columns,
        interval,
        automatic,
        partitions: Vec::new(),
        count: None,
        sub: None,
        retention: None,
    })
}

fn bound_value(reader: &mut Reader<'_>) -> Result<BoundValue, DbError> {
    Ok(if reader.eat("MAXVALUE") {
        BoundValue::MaxValue
    } else if reader.eat("DEFAULT") {
        BoundValue::Default
    } else {
        BoundValue::Expr(reader.expr()?)
    })
}

/// `(v, v)` with one value per key, or `((a, b), (c, d))` for several columns.
fn listed_values(reader: &mut Reader<'_>) -> Result<Vec<Vec<BoundValue>>, DbError> {
    reader.parenthesized(|reader| {
        if reader.at_token(&Token::LParen) {
            reader.parenthesized(bound_value)
        } else {
            Ok(vec![bound_value(reader)?])
        }
    })
}

fn item(reader: &mut Reader<'_>, word: &str) -> Result<PartitionItem, DbError> {
    reader.expect(word)?;
    item_after(reader)
}

/// A partition description after the word `PARTITION`.
fn item_after(reader: &mut Reader<'_>) -> Result<PartitionItem, DbError> {
    let mut item = PartitionItem::default();
    if matches!(reader.peek(), Some(Token::Word(_))) && !reader.at("VALUES") {
        item.name = Some(reader.name()?);
    }
    if reader.eat("VALUES LESS THAN") {
        item.less_than = Some(if reader.at_token(&Token::LParen) {
            reader.parenthesized(bound_value)?
        } else {
            vec![bound_value(reader)?]
        });
    } else if reader.eat("VALUES") {
        item.values = Some(listed_values(reader)?);
    }
    loop {
        if reader.eat("SUBPARTITIONS") {
            item.subpartition_count = Some(count(reader)?);
            store_in(reader)?;
        } else if reader.at_token(&Token::LParen) && item.subpartitions.is_empty() {
            item.subpartitions =
                reader.parenthesized(|reader| self::item(reader, "SUBPARTITION"))?;
        } else if !super::physical::attribute(reader)? {
            return Ok(item);
        }
    }
}

/// The partitions a `LOCAL` index names.
pub(super) fn local_index_partitions(
    reader: &mut Reader<'_>,
) -> Result<Vec<PartitionItem>, DbError> {
    reader.parenthesized(|reader| item(reader, "PARTITION"))
}

fn reference(reader: &mut Reader<'_>) -> Result<PartitionRef, DbError> {
    if reader.eat("FOR") {
        return Ok(PartitionRef::For(reader.parenthesized(Reader::expr)?));
    }
    reader.name().map(PartitionRef::Named)
}

/// `PARTITION p [, q]` or `SUBPARTITION s`, and whether they are the latter.
fn references(reader: &mut Reader<'_>) -> Result<(bool, Vec<PartitionRef>), DbError> {
    let sub = if reader.eat("PARTITION") || reader.eat("PARTITIONS") {
        false
    } else if reader.eat("SUBPARTITION") || reader.eat("SUBPARTITIONS") {
        true
    } else {
        return Err(raise::invalid_alter_table_option());
    };
    Ok((sub, reader.list(reference)?))
}

fn one(reader: &mut Reader<'_>) -> Result<(bool, PartitionRef), DbError> {
    let sub = reader.eat("SUBPARTITION");
    if !sub {
        reader.expect("PARTITION")?;
    }
    Ok((sub, reference(reader)?))
}

/// A partition operation of `ALTER TABLE`, if one comes next.
pub(super) fn change(reader: &mut Reader<'_>) -> Result<Option<PartitionChange>, DbError> {
    let Some(op) = operation(reader)? else {
        return Ok(None);
    };
    let mut update_indexes = false;
    loop {
        if reader.eat("UPDATE GLOBAL INDEXES") || reader.eat("UPDATE INDEXES") {
            update_indexes = true;
        } else if reader.eat("INVALIDATE GLOBAL INDEXES") {
            update_indexes = false;
        } else if !(reader.eat("ONLINE") || super::physical::attribute(reader)?) {
            return Ok(Some(PartitionChange { op, update_indexes }));
        }
    }
}

fn operation(reader: &mut Reader<'_>) -> Result<Option<PartitionOp>, DbError> {
    let drops = [
        "DROP PARTITION",
        "DROP PARTITIONS",
        "DROP SUBPARTITION",
        "DROP SUBPARTITIONS",
    ];
    Ok(Some(if reader.eat("ADD PARTITION") {
        let mut partitions = vec![item_after(reader)?];
        while reader.eat_token(&Token::Comma) {
            partitions.push(item(reader, "PARTITION")?);
        }
        PartitionOp::Add {
            sub_of: None,
            partitions,
        }
    } else if drops.iter().any(|words| reader.at(words)) {
        reader.expect("DROP")?;
        let (sub, partitions) = references(reader)?;
        PartitionOp::Drop { sub, partitions }
    } else if reader.eat("TRUNCATE") {
        let (sub, partitions) = references(reader)?;
        let cascade = reader.eat("CASCADE");
        for words in ["DROP ALL STORAGE", "DROP STORAGE", "REUSE STORAGE"] {
            reader.eat(words);
        }
        PartitionOp::Truncate {
            sub,
            partitions,
            cascade,
        }
    } else if reader.eat("SPLIT") {
        split(reader)?
    } else if reader.eat("MERGE") {
        let (_, mut partitions) = references(reader)?;
        let through = reader.eat("TO");
        if through {
            partitions.push(reference(reader)?);
        }
        let into = if reader.eat("INTO") {
            Some(item(reader, "PARTITION")?)
        } else {
            None
        };
        PartitionOp::Merge {
            partitions,
            through,
            into,
        }
    } else if reader.eat("EXCHANGE") {
        exchange(reader)?
    } else if reader.at("MOVE PARTITION") || reader.at("MOVE SUBPARTITION") {
        reader.expect("MOVE")?;
        let (sub, partition) = one(reader)?;
        PartitionOp::Move { sub, partition }
    } else if reader.at("RENAME PARTITION") || reader.at("RENAME SUBPARTITION") {
        reader.expect("RENAME")?;
        let (sub, partition) = one(reader)?;
        reader.expect("TO")?;
        PartitionOp::Rename {
            sub,
            partition,
            to: reader.name()?,
        }
    } else if reader.eat("COALESCE PARTITION") {
        PartitionOp::Coalesce
    } else if reader.eat("MODIFY PARTITION") {
        modify(reader)?
    } else if reader.eat("SET INTERVAL") {
        reader.open()?;
        if reader.eat_token(&Token::RParen) {
            PartitionOp::SetInterval(None)
        } else {
            let interval = reader.expr()?;
            reader.close()?;
            PartitionOp::SetInterval(Some(interval))
        }
    } else {
        return Ok(None);
    }))
}

fn split(reader: &mut Reader<'_>) -> Result<PartitionOp, DbError> {
    let (_, partition) = one(reader)?;
    let at = if reader.eat("AT") {
        Some(reader.parenthesized(bound_value)?)
    } else {
        None
    };
    let values = if reader.eat("VALUES") {
        Some(listed_values(reader)?)
    } else {
        None
    };
    let into = if reader.eat("INTO") {
        reader.parenthesized(|reader| {
            if reader.eat("SUBPARTITION") {
                item_after(reader)
            } else {
                item(reader, "PARTITION")
            }
        })?
    } else {
        Vec::new()
    };
    Ok(PartitionOp::Split {
        partition,
        at,
        values,
        into,
    })
}

fn exchange(reader: &mut Reader<'_>) -> Result<PartitionOp, DbError> {
    let (sub, partition) = one(reader)?;
    reader.expect("WITH TABLE")?;
    let table = reader.object_name()?;
    let (mut validated, mut including_indexes) = (true, false);
    loop {
        if reader.eat("INCLUDING INDEXES") {
            including_indexes = true;
        } else if reader.eat("EXCLUDING INDEXES") {
            including_indexes = false;
        } else if reader.eat("WITH VALIDATION") {
            validated = true;
        } else if reader.eat("WITHOUT VALIDATION") {
            validated = false;
        } else {
            return Ok(PartitionOp::Exchange {
                sub,
                partition,
                table,
                validated,
                including_indexes,
            });
        }
    }
}

fn modify(reader: &mut Reader<'_>) -> Result<PartitionOp, DbError> {
    let partition = reference(reader)?;
    if reader.at("ADD VALUES") || reader.at("DROP VALUES") {
        let add = reader.eat("ADD VALUES");
        if !add {
            reader.expect("DROP VALUES")?;
        }
        return Ok(PartitionOp::ChangeValues {
            partition,
            values: listed_values(reader)?,
            add,
        });
    }
    if reader.eat("ADD SUBPARTITION") {
        return Ok(PartitionOp::Add {
            sub_of: Some(partition),
            partitions: vec![item_after(reader)?],
        });
    }
    Err(raise::invalid_alter_table_option())
}
