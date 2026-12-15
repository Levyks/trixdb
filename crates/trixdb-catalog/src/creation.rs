//! Creation contexts and persisted executable definition metadata (T3, T5, G13).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use trixdb_core::{DbError, Dialect};

/// Session binding settings captured with a stored definition (G13.A).
///
/// Only settings that affect how stored text parses, binds and evaluates are
/// persisted. Credentials, connection resources, current transaction options
/// and other session-local state are deliberately excluded.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BindSettings {
    /// `NLS_DATE_FORMAT` captured at creation, when set.
    pub date_format: Option<String>,
    /// `NLS_TIMESTAMP_FORMAT` captured at creation, when set.
    pub timestamp_format: Option<String>,
    /// Session time zone offset in minutes east of UTC.
    pub time_zone_minutes: i16,
    /// Named session time zone region, when set.
    pub time_zone_region: Option<String>,
}

impl Default for BindSettings {
    fn default() -> Self {
        Self {
            date_format: None,
            timestamp_format: None,
            time_zone_minutes: 0,
            time_zone_region: None,
        }
    }
}

impl BindSettings {
    pub fn is_default(&self) -> bool {
        self.date_format.is_none()
            && self.timestamp_format.is_none()
            && self.time_zone_minutes == 0
            && self.time_zone_region.is_none()
    }
}

/// The language context under which a stored object was created.
/// Persisted with tables, views, defaults, checks, and program units so stored
/// expressions always re-parse and re-bind under their definition context.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CreationContext {
    pub dialect: Dialect,
    pub schema: String,
    pub empty_string_as_null: bool,
    /// Creation-captured binding settings (G13.A). Older catalog objects
    /// without the field decode to defaults.
    #[serde(default)]
    pub settings: BindSettings,
}

impl Default for CreationContext {
    fn default() -> Self {
        Self {
            dialect: Dialect::Oracle,
            schema: "DEFAULT".to_string(),
            empty_string_as_null: true,
            settings: BindSettings::default(),
        }
    }
}

impl CreationContext {
    pub fn new(dialect: Dialect, schema: impl Into<String>, empty_string_as_null: bool) -> Self {
        Self {
            dialect,
            schema: schema.into(),
            empty_string_as_null,
            settings: BindSettings::default(),
        }
    }
}

/// Execution rights policy for stored definitions (G13, Decision D7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RightsPolicy {
    /// Execute with the owning schema/principal's privileges (Oracle default / triggers).
    #[default]
    Definer,
    /// Execute with the invoking caller's privileges (`AUTHID CURRENT_USER`).
    CurrentUser,
}

impl RightsPolicy {
    pub fn tag(self) -> u8 {
        match self {
            Self::Definer => 1,
            Self::CurrentUser => 2,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Definer,
            2 => Self::CurrentUser,
            _ => return None,
        })
    }
}

/// Kind of persisted executable definition (G13.A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DefinitionKind {
    View,
    ColumnDefault,
    GeneratedColumn,
    CheckConstraint,
    ExpressionIndex,
    Procedure,
    Function,
    Package,
    Trigger,
}

impl DefinitionKind {
    pub fn tag(self) -> u8 {
        match self {
            Self::View => 1,
            Self::ColumnDefault => 2,
            Self::GeneratedColumn => 3,
            Self::CheckConstraint => 4,
            Self::ExpressionIndex => 5,
            Self::Procedure => 6,
            Self::Function => 7,
            Self::Package => 8,
            Self::Trigger => 9,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::View,
            2 => Self::ColumnDefault,
            3 => Self::GeneratedColumn,
            4 => Self::CheckConstraint,
            5 => Self::ExpressionIndex,
            6 => Self::Procedure,
            7 => Self::Function,
            8 => Self::Package,
            9 => Self::Trigger,
            _ => return None,
        })
    }
}

/// The catalog object class a dependency names (G13.B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DependencyKind {
    Table,
    View,
    Sequence,
    ProgramUnit,
}

impl DependencyKind {
    pub fn tag(self) -> u8 {
        match self {
            Self::Table => 1,
            Self::View => 2,
            Self::Sequence => 3,
            Self::ProgramUnit => 4,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Table,
            2 => Self::View,
            3 => Self::Sequence,
            4 => Self::ProgramUnit,
            _ => return None,
        })
    }
}

/// Dependency edge tracked on a stored definition (G13.B).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Dependency {
    pub target_schema: String,
    pub target_name: String,
    pub target_id: Option<u32>,
    pub target_version: u64,
    /// What kind of object the edge targets.
    pub kind: DependencyKind,
}

impl Dependency {
    /// Whether this edge still names the same live object on `catalog`.
    pub fn is_valid(&self, catalog: &crate::catalog::CatalogState) -> bool {
        match self.kind {
            DependencyKind::Table => catalog
                .table(&self.target_schema, &self.target_name)
                .is_some_and(|table| {
                    self.target_id.is_none_or(|id| id == table.id)
                }),
            DependencyKind::View => catalog
                .view(&self.target_schema, &self.target_name)
                .is_some_and(|view| self.target_id.is_none_or(|id| id == view.id)),
            DependencyKind::Sequence => catalog
                .sequence(&self.target_schema, &self.target_name)
                .is_some_and(|sequence| {
                    self.target_id.is_none_or(|id| id == sequence.id)
                }),
            DependencyKind::ProgramUnit => {
                use crate::catalog::ProgramUnitKind;
                let found = [
                    ProgramUnitKind::Procedure,
                    ProgramUnitKind::Function,
                    ProgramUnitKind::PackageSpec,
                    ProgramUnitKind::PackageBody,
                    ProgramUnitKind::Trigger,
                ]
                .into_iter()
                .find_map(|kind| {
                    catalog.program_unit(&self.target_schema, kind, &self.target_name)
                });
                found.is_some_and(|unit| {
                    // A replaced unit increments its version; a dropped and
                    // recreated unit starts again but keeps the same name, so
                    // callers also compare the recorded version.
                    self.target_id
                        .is_none_or(|id| u64::from(id) == (unit.id & 0xffff_ffff))
                        && (self.target_version == 0 || self.target_version == unit.version)
                })
            }
        }
    }
}

/// Persisted executable definition metadata carrying immutable creation context,
/// rights policy, owner identity, and recorded dependencies (G13.A/B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub id: u64,
    pub kind: DefinitionKind,
    pub source: Arc<str>,
    pub creation: CreationContext,
    pub rights: RightsPolicy,
    pub owner_id: u64,
    pub references: Arc<[Dependency]>,
}

impl Definition {
    /// Stable definition identity for an object key. Object replacement keeps
    /// the identity; versions on the owning object track redefinition.
    pub fn stable_id(kind: DefinitionKind, schema: &str, name: &str) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |byte: u8| {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        };
        mix(kind.tag());
        for byte in schema.as_bytes() {
            mix(*byte);
        }
        mix(0);
        for byte in name.as_bytes() {
            mix(*byte);
        }
        hash
    }

    /// Validate every recorded dependency against `catalog`. Returns an error
    /// naming the object when a dependency was dropped or recreated under the
    /// same name with another identity/version.
    pub fn validate_dependencies(
        &self,
        catalog: &crate::catalog::CatalogState,
    ) -> Result<(), DbError> {
        for reference in self.references.iter() {
            if !reference.is_valid(catalog) {
                return Err(DbError::InvalidObject(format!(
                    "definition {} was compiled against {}.{} which changed, was dropped or was recreated",
                    self.id, reference.target_schema, reference.target_name
                )));
            }
        }
        Ok(())
    }

    /// A compact dependency fingerprint used as a compiled-artifact cache key
    /// alongside the definition's own version.
    pub fn dependency_fingerprint(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |byte: u8| {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        };
        for reference in self.references.iter() {
            for byte in reference.target_schema.bytes() {
                mix(byte);
            }
            mix(0);
            for byte in reference.target_name.bytes() {
                mix(byte);
            }
            mix(0);
            mix(reference.kind.tag());
            for byte in reference.target_id.unwrap_or(0).to_be_bytes() {
                mix(byte);
            }
            for byte in reference.target_version.to_be_bytes() {
                mix(byte);
            }
        }
        hash
    }
}
