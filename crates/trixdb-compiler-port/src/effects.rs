//! What a statement can do, computed once by the compiler.

/// The effects a statement can have, including those of nested queries, CTE
/// bodies and expressions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    /// Reads rows.
    pub reads: bool,
    /// Inserts, updates or deletes rows (also through a view, and from a CTE
    /// body).
    pub writes: bool,
    /// Creates, alters or drops definitions, accounts or statistics.
    pub changes_schema: bool,
    /// Advances a sequence (`NEXTVAL`).
    pub allocates_sequence: bool,
    /// Takes row locks (`FOR UPDATE`, also in a subquery).
    pub locks_rows: bool,
    /// May run stored code: a function call, or a write that can fire triggers.
    pub invokes_code: bool,
}

impl Effects {
    pub const NONE: Effects = Effects {
        reads: false,
        writes: false,
        changes_schema: false,
        allocates_sequence: false,
        locks_rows: false,
        invokes_code: false,
    };

    /// Transaction control and session settings: nothing a restriction covers.
    pub const fn none() -> Effects {
        Self::NONE
    }

    /// Reads only.
    pub const fn read() -> Effects {
        Effects {
            reads: true,
            ..Self::NONE
        }
    }

    /// Runs stored code and nothing the code does not itself do: the effect of
    /// an anonymous block or `CALL`. Each statement inside is admitted on its
    /// own, so a restriction applies to what the code writes and not to the
    /// fact that it ran.
    pub const fn code() -> Effects {
        Effects {
            invokes_code: true,
            ..Self::NONE
        }
    }

    /// Gathers optimizer statistics (`ANALYZE`, `DBMS_STATS`). They are
    /// published in memory and nothing is written to storage, so no session or
    /// transaction restriction applies; it reads the table.
    pub const fn statistics() -> Effects {
        Effects {
            reads: true,
            ..Self::NONE
        }
    }

    /// A definition change.
    pub const fn schema() -> Effects {
        Effects {
            changes_schema: true,
            ..Self::NONE
        }
    }

    /// Whether a read-only session refuses it.
    #[inline]
    pub fn refused_by_read_only_session(&self) -> bool {
        self.writes || self.changes_schema || self.allocates_sequence || self.locks_rows
    }

    /// Whether a `READ ONLY` transaction refuses it. Oracle lets definition
    /// changes (which commit and end the transaction) and `NEXTVAL` through.
    #[inline]
    pub fn refused_by_read_only_transaction(&self) -> bool {
        self.writes || self.locks_rows
    }

    /// Whether running it changes anything a restriction protects.
    #[inline]
    pub fn has_effect(&self) -> bool {
        self.refused_by_read_only_session()
    }

    /// A write effect.
    pub const fn write() -> Effects {
        Effects {
            reads: true,
            writes: true,
            invokes_code: true,
            ..Self::NONE
        }
    }
}
