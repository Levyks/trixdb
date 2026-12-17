//! `CREATE INDEX` and `ALTER INDEX`.

use sqlparser::ast::{Ident, ObjectName};
use sqlparser::tokenizer::Token;
use trixdb_core::DbError;

use super::partition::{PartitionItem, Partitioning};
use super::reader::{Reader, StoredExpr};
use crate::raise;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IndexMethod {
    #[default]
    Normal,
    Unique,
    Bitmap,
}

/// How the entries of an index of a partitioned table are divided.
#[derive(Debug, Clone, PartialEq)]
pub enum IndexPartitioning {
    /// Like the table, each partition optionally named.
    Local(Vec<PartitionItem>),
    Global(Box<Partitioning>),
}

/// The options with an effect a client can see. Storage, logging and
/// parallelism describe Oracle's files and are read only to be checked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexOptions {
    pub partitioning: Option<IndexPartitioning>,
    pub invisible: Option<bool>,
    pub unusable: bool,
    pub reverse: bool,
    /// Columns of a compressed prefix, zero for all of them.
    pub compress: Option<u32>,
    pub tablespace: Option<Ident>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexKey {
    pub expr: StoredExpr,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateIndex {
    pub name: ObjectName,
    pub if_not_exists: bool,
    pub table: ObjectName,
    pub method: IndexMethod,
    pub keys: Vec<IndexKey>,
    pub options: IndexOptions,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlterIndexOp {
    Rename(Ident),
    Rebuild {
        partition: Option<Ident>,
        options: IndexOptions,
    },
    Unusable {
        partition: Option<Ident>,
    },
    Visible(bool),
    Enable(bool),
    RenamePartition(Ident, Ident),
    DropPartition(Ident),
    /// Changes nothing this engine keeps: `COALESCE`, `COMPILE`, storage.
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlterIndex {
    pub name: ObjectName,
    pub if_exists: bool,
    pub op: AlterIndexOp,
}

/// `CREATE INDEX` after the word `CREATE`.
pub(super) fn create(reader: &mut Reader<'_>) -> Result<CreateIndex, DbError> {
    let method = if reader.eat("UNIQUE") {
        IndexMethod::Unique
    } else if reader.eat("BITMAP") {
        IndexMethod::Bitmap
    } else {
        IndexMethod::Normal
    };
    reader.expect("INDEX")?;
    let if_not_exists = reader.eat("IF NOT EXISTS");
    let name = reader.object_name()?;
    if !reader.eat("ON") {
        return Err(raise::missing_keyword("ON"));
    }
    if reader.at("CLUSTER") {
        return Err(DbError::Unsupported("cluster indexes are not supported".into()));
    }
    let table = reader.object_name()?;
    if matches!(reader.peek(), Some(Token::Word(_))) {
        // An alias, which only bitmap join indexes give a meaning.
        reader.name()?;
    }
    let keys = reader.parenthesized(|reader| {
        let expr = reader.expr()?;
        let descending = reader.eat("DESC");
        if !descending {
            reader.eat("ASC");
        }
        Ok(IndexKey { expr, descending })
    })?;
    if reader.at("FROM") {
        return Err(DbError::Unsupported(
            "bitmap join indexes are not supported".into(),
        ));
    }
    Ok(CreateIndex {
        name,
        if_not_exists,
        table,
        method,
        keys,
        options: options(reader)?,
    })
}

pub(super) fn options(reader: &mut Reader<'_>) -> Result<IndexOptions, DbError> {
    let mut options = IndexOptions::default();
    loop {
        if reader.eat("LOCAL") {
            let partitions = if reader.at_token(&Token::LParen) {
                super::partition::local_index_partitions(reader)?
            } else {
                Vec::new()
            };
            options.partitioning = Some(IndexPartitioning::Local(partitions));
        } else if reader.eat("GLOBAL") {
            if reader.at("PARTITION BY") {
                let partitioning = super::partition::partitioning(reader)?;
                options.partitioning = Some(IndexPartitioning::Global(Box::new(partitioning)));
            }
        } else if reader.eat("VISIBLE") {
            options.invisible = Some(false);
        } else if reader.eat("INVISIBLE") {
            options.invisible = Some(true);
        } else if reader.eat("UNUSABLE") {
            options.unusable = true;
        } else if reader.eat("USABLE") || reader.eat("NOREVERSE") {
        } else if reader.eat("REVERSE") {
            options.reverse = true;
        } else if reader.eat("COMPRESS") {
            options.compress = Some(if reader.at_number() {
                u32::try_from(reader.integer()?).map_err(|_| raise::missing_or_invalid_integer())?
            } else {
                reader.eat("ADVANCED LOW");
                reader.eat("ADVANCED HIGH");
                0
            });
        } else if reader.eat("NOCOMPRESS") {
            options.compress = None;
        } else if reader.eat("TABLESPACE") {
            options.tablespace = Some(reader.name()?);
        } else if reader.eat("ONLINE")
            || reader.eat("OFFLINE")
            || reader.eat("COMPUTE STATISTICS")
            || reader.eat("SORT")
            || reader.eat("NOSORT")
        {
        } else if reader.at("INDEXTYPE") {
            return Err(DbError::Unsupported("domain indexes are not supported".into()));
        } else if !super::physical::attribute(reader)? {
            return Ok(options);
        }
    }
}

/// `ALTER INDEX` after those words.
pub(super) fn alter(reader: &mut Reader<'_>) -> Result<AlterIndex, DbError> {
    let if_exists = reader.eat("IF EXISTS");
    let name = reader.object_name()?;
    let partition = |reader: &mut Reader<'_>| {
        if reader.eat("PARTITION") || reader.eat("SUBPARTITION") {
            reader.name().map(Some)
        } else {
            Ok(None)
        }
    };
    let op = if reader.eat("REBUILD") {
        AlterIndexOp::Rebuild {
            partition: partition(reader)?,
            options: options(reader)?,
        }
    } else if reader.eat("RENAME TO") {
        AlterIndexOp::Rename(reader.name()?)
    } else if reader.eat("RENAME PARTITION") || reader.eat("RENAME SUBPARTITION") {
        let from = reader.name()?;
        reader.expect("TO")?;
        AlterIndexOp::RenamePartition(from, reader.name()?)
    } else if reader.eat("DROP PARTITION") {
        AlterIndexOp::DropPartition(reader.name()?)
    } else if reader.eat("UNUSABLE") {
        reader.eat("ONLINE");
        AlterIndexOp::Unusable { partition: None }
    } else if reader.eat("MODIFY PARTITION") || reader.eat("MODIFY SUBPARTITION") {
        let name = reader.name()?;
        if reader.eat("UNUSABLE") {
            AlterIndexOp::Unusable {
                partition: Some(name),
            }
        } else {
            reader.eat("COALESCE");
            while super::physical::attribute(reader)? {}
            AlterIndexOp::Nothing
        }
    } else if reader.eat("VISIBLE") {
        AlterIndexOp::Visible(true)
    } else if reader.eat("INVISIBLE") {
        AlterIndexOp::Visible(false)
    } else if reader.eat("ENABLE") {
        AlterIndexOp::Enable(true)
    } else if reader.eat("DISABLE") {
        AlterIndexOp::Enable(false)
    } else if reader.eat("COALESCE") {
        reader.eat("CLEANUP");
        AlterIndexOp::Nothing
    } else if reader.eat("COMPILE")
        || reader.eat("MONITORING USAGE")
        || reader.eat("NOMONITORING USAGE")
        || reader.eat("SHRINK SPACE COMPACT")
        || reader.eat("SHRINK SPACE")
        || super::physical::attribute(reader)?
    {
        while super::physical::attribute(reader)? {}
        AlterIndexOp::Nothing
    } else {
        return Err(raise::invalid_alter_index_option());
    };
    Ok(AlterIndex {
        name,
        if_exists,
        op,
    })
}
