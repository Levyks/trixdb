//! The `ALTER SESSION` parameters that are recorded and displayed without
//! changing behavior.

/// Separately validated registry of recorded-only `ALTER SESSION` display
/// parameters. Unknown parameters are refused by `ALTER SESSION` parsing and
/// again when the session records the value; this registry is the
/// only way the values are reflected through `NLS_SESSION_PARAMETERS`.
pub const DISPLAY_PARAMETER_DEFAULTS: &[(&str, &str)] = &[
    ("NLS_LANGUAGE", "AMERICAN"),
    ("NLS_TERRITORY", "AMERICA"),
    ("NLS_CURRENCY", "$"),
    ("NLS_NUMERIC_CHARACTERS", ".,"),
    ("NLS_SORT", "BINARY"),
    ("NLS_COMP", "BINARY"),
    ("NLS_CALENDAR", "GREGORIAN"),
    ("NLS_LENGTH_SEMANTICS", "BYTE"),
    (
        "NLS_TIMESTAMP_TZ_FORMAT",
        "YYYY-MM-DD HH24:MI:SS.FF TZH:TZM",
    ),
    ("SQL_TRACE", "FALSE"),
    ("STATISTICS_LEVEL", "TYPICAL"),
    ("OPTIMIZER_MODE", "ALL_ROWS"),
    ("CURSOR_SHARING", "EXACT"),
    ("TRACEFILE_IDENTIFIER", ""),
    ("TIMED_STATISTICS", "FALSE"),
    ("RECYCLEBIN", "OFF"),
    ("PLSQL_WARNINGS", "DISABLE:ALL"),
    ("PLSQL_OPTIMIZE_LEVEL", "2"),
    ("SKIP_UNUSABLE_INDEXES", "FALSE"),
];

/// Whether `name` belongs to the validated display-only registry.
pub fn is_display_parameter(name: &str) -> bool {
    name.starts_with("NLS_")
        && name.len() > 4
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        || DISPLAY_PARAMETER_DEFAULTS
            .iter()
            .any(|(known, _)| *known == name)
}

/// The registered default of a display parameter, when one is documented.
pub fn display_parameter_default(name: &str) -> Option<&'static str> {
    DISPLAY_PARAMETER_DEFAULTS
        .iter()
        .find_map(|(known, default)| (*known == name).then_some(*default))
}
