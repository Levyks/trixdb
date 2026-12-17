//! What a statement needs the privilege to do, resolved by the frontend and
//! decided by the engine against the grants current on the statement's cut.

pub use trixdb_catalog::Action;

/// One privilege requirement. The engine checks them in order and refuses on
/// the first one the running rights do not meet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessRequirement {
    /// `action` on a table or view. Nothing is required of a name that
    /// resolves to nothing: executing the statement reports it.
    Relation {
        schema: String,
        name: String,
        action: Action,
        /// The statement may go on when the object is invisible to the user,
        /// because it is about to create one under this name.
        allow_invisible: bool,
    },
    /// `SELECT` on a sequence.
    Sequence {
        schema: String,
        name: String,
    },
    /// `EXECUTE` on a program unit.
    Execute {
        owner: String,
        unit: String,
    },
    /// Any privilege on the object; one the user cannot see does not exist.
    Visible {
        schema: String,
        name: String,
    },
    /// `SELECT` on an object that has to exist.
    Definition {
        schema: String,
        name: String,
    },
    System(&'static str),
    /// The user owns `schema`, or holds `any`.
    Owner {
        schema: String,
        any: &'static str,
    },
    /// Create in `schema`: `own` suffices in the user's schema, `any` anywhere.
    Create {
        schema: String,
        own: &'static str,
        any: &'static str,
    },
    /// As [`Self::Create`], but the user's own schema takes `own` only.
    CreateOwn {
        schema: String,
        own: &'static str,
        any: &'static str,
    },
    /// Create stored code that will run with the rights of `schema`.
    CreateUnit {
        schema: String,
        own: &'static str,
        any: &'static str,
        /// The schema of the table a trigger is declared on.
        table_schema: Option<String>,
    },
    /// Gather statistics on the table.
    Statistics {
        schema: String,
        name: String,
    },
    /// No created user may run this statement form.
    Refused(String),
}

impl AccessRequirement {
    pub fn relation(schema: impl Into<String>, name: impl Into<String>, action: Action) -> Self {
        Self::Relation {
            schema: schema.into(),
            name: name.into(),
            action,
            allow_invisible: false,
        }
    }
}

/// The requirements of one statement, in the order they are reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessPlan {
    pub requirements: Vec<AccessRequirement>,
}

impl AccessPlan {
    pub fn require(&mut self, requirement: AccessRequirement) {
        if !self.requirements.contains(&requirement) {
            self.requirements.push(requirement);
        }
    }
}

/// The base objects a view's owner has to be able to pass on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewAccess {
    pub relations: Vec<(String, String)>,
    pub units: Vec<(String, String)>,
}
