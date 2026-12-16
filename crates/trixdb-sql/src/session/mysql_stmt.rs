//! Running MySQL session statements.
//!
//! They read or change session state rather than data. The MySQL frontend owns
//! their grammar; this adapter turns each parsed command into a parser-free
//! engine `SessionChange` (plus a scalar evaluation where needed).

use trixdb_engine::SessionChangeAuthorization;
use trixdb_core::DbError;
use crate::catalog::CatalogState;
use crate::rights::EffectiveRights;



/// System-authorization snapshot for MySQL database DDL through the engine's
/// session-change dispatcher.
pub(super) struct MysqlSessionAuthorization {
    pub(super) rights: EffectiveRights,
}

impl SessionChangeAuthorization for MysqlSessionAuthorization {
    fn authorize_system(
        &self,
        cut: &CatalogState,
        privilege: Option<&str>,
    ) -> Result<(), DbError> {
        if let Some(who) = &self.rights.principal {
            let access = crate::security::Access::of_subject(cut, who.as_subject())
                .ok_or_else(|| crate::rights::no_longer_exists(&who.name))?;
            if let Some(privilege) = privilege
                && !access.has_system(privilege)
            {
                return Err(DbError::InsufficientPrivileges(privilege.to_string()));
            }
        }
        Ok(())
    }
}
