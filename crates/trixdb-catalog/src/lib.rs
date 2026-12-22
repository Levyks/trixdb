//! Versioned immutable catalog, persisted metadata, principals, statistics,
//! creation contexts, and copy-based upgrades for TrixDB (T3, T5, G11, G13).

pub mod catalog;
pub mod catalog_codec;
pub mod creation;
pub mod format;
pub mod principal;
pub mod relation;
pub mod statistics;
pub mod unit;

pub use catalog::*;
pub use creation::{
    BindSettings, CompiledSlot, CreationContext, DefinitionCache, DefinitionKey,
    DefinitionLanguage, MySqlLanguage, RightsPolicy, bound_table_expressions,
};
pub use format::{CATALOG_MAJOR, CATALOG_MINOR, CatalogHeader, FeatureBits, tag_registry};
pub use principal::{
    Action, BUILTIN_ROLES, CONNECT_ID, DBA_ID, GrantKey, META_GRANT, META_PRINCIPAL, ObjectClass,
    ObjectRef, PUBLIC_ID, Principal, PrincipalKind, Privilege, RESOURCE_ID, SYS_ID,
    SYSTEM_PRIVILEGES, builtin_role_id, decode_grant_key, decode_grant_value, decode_principal,
    encode_grant_value, encode_principal, grant_key, principal_key,
};
pub use relation::{
    BoundRequest, ColumnFilter, RelationCursor, RelationHost, RelationRequest, RelationSubject,
    TriggerSummary, VirtualRelation,
};
pub use statistics::{
    COMMON_VALUES, ColumnStats, HISTOGRAM_BUCKETS, HistogramBucket, SAMPLE_BYTES, SAMPLE_ROWS,
    StatisticsStore, TableStats,
};
pub use unit::{EventSchedule, EventTimes, IntervalField, UnitAttributes};
