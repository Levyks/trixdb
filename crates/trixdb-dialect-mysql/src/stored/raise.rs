//! The conditions the stored language raises itself.

use trixdb_core::{DbError, RaisedCondition};

fn my(code: u16, message: impl Into<String>) -> DbError {
    DbError::Mysql {
        code,
        message: message.into(),
    }
}

macro_rules! conditions {
    ($($(#[$doc:meta])* $name:ident($($arg:ident),*) = $code:literal, $text:literal;)*) => {
        $($(#[$doc])* pub fn $name($($arg: &str),*) -> DbError { my($code, format!($text)) })*
    };
}

conditions! {
    no_recursive_create(kind) = 1303, "Can't create a {kind} from within another stored routine";
    already_exists(kind, name) = 1304, "{kind} {name} already exists";
    does_not_exist(kind, name) = 1305, "{kind} {name} does not exist";
    label_mismatch(verb, label) = 1308, "{verb} with no matching label: {label}";
    label_redefined(label) = 1309, "Redefining label {label}";
    end_label_mismatch(label) = 1310, "End-label {label} without match";
    return_outside_function() = 1313, "RETURN is only allowed in a FUNCTION";
    not_allowed(what) = 1314, "{what} is not allowed in stored procedures";
    argument_count(kind, name, expected, found) = 1318, "Incorrect number of arguments for {kind} {name}; expected {expected}, got {found}";
    undefined_condition(name) = 1319, "Undefined CONDITION: {name}";
    no_return(name) = 1320, "No RETURN found in FUNCTION {name}";
    ended_without_return(name) = 1321, "FUNCTION {name} ended without RETURN";
    cursor_not_select() = 1323, "Cursor statement must be a SELECT";
    undefined_cursor(name) = 1324, "Undefined CURSOR: {name}";
    cursor_already_open() = 1325, "Cursor is already open";
    cursor_not_open() = 1326, "Cursor is not open";
    undeclared_variable(name) = 1327, "Undeclared variable: {name}";
    fetch_arity() = 1328, "Incorrect number of FETCH variables";
    no_data() = 1329, "No data - zero rows fetched, selected, or processed";
    duplicate_parameter(name) = 1330, "Duplicate parameter: {name}";
    duplicate_variable(name) = 1331, "Duplicate variable: {name}";
    duplicate_condition(name) = 1332, "Duplicate condition: {name}";
    duplicate_cursor(name) = 1333, "Duplicate cursor: {name}";
    dynamic_sql_not_allowed() = 1336, "Dynamic SQL is not allowed in stored function or trigger";
    late_variable() = 1337, "Variable or condition declaration after cursor or handler declaration";
    late_cursor() = 1338, "Cursor declaration after handler declaration";
    case_not_found() = 1339, "Case not found for CASE statement";
    no_old_new(which, event) = 1363, "There is no {which} row in on {event} trigger";
    assign_old_or_after(which, when) = 1362, "Updating of {which} row is not allowed in {when}trigger";
    bad_sqlstate(state) = 1407, "Bad SQLSTATE: '{state}'";
    duplicate_handler() = 1413, "Duplicate handler declared in the same block";
    not_assignable(position, name) = 1414, "OUT or INOUT argument {position} for routine {name} is not a variable or NEW pseudo-variable in BEFORE trigger";
    no_result_set(what) = 1415, "Not allowed to return a result set from a {what}";
    unsafe_function() = 1418, "This function has none of DETERMINISTIC, NO SQL, or READS SQL DATA in its declaration and binary logging is enabled (you *might* want to use the less safe log_bin_trust_function_creators variable)";
    commit_not_allowed() = 1422, "Explicit or implicit commit is not allowed in stored function or trigger.";
    recursive_function() = 1424, "Recursive stored functions and triggers are not allowed.";
    recursion_limit(limit, name) = 1456, "Recursive limit {limit} (as set by the max_sp_recursion_depth variable) was exceeded for routine {name}";
    wrong_value(what, value) = 1525, "Incorrect {what} value: '{value}'";
    duplicate_signal_item(name) = 1641, "Duplicate condition information item '{name}'";
    bad_signal_value(name, value) = 1231, "Variable '{name}' can't be set to the value of '{value}'";
    signal_bad_condition() = 1646, "SIGNAL/RESIGNAL can only use a CONDITION defined with SQLSTATE";
    no_column(name, which) = 1054, "Unknown column '{name}' in '{which}'";
    too_many_rows() = 1172, "Result consisted of more than one row";
    select_arity() = 1222, "The used SELECT statements have a different number of columns";
    unknown_prepared(name, verb) = 1243, "Unknown prepared statement handler ({name}) given to {verb}";
    invalid_condition_number() = 1758, "Invalid condition number";
    wrong_arguments(what) = 1210, "Incorrect arguments to {what}";
    not_preparable() = 1295, "This command is not supported in the prepared statement protocol yet";
    trigger_in_wrong_schema() = 1435, "Trigger in wrong schema";
    not_base_table(schema, name) = 1347, "'{schema}.{name}' is not BASE TABLE";
    trigger_exists() = 1359, "Trigger already exists";
    referenced_trigger(name) = 3011, "Referenced trigger '{name}' for the given action time and event type does not exist.";
    event_exists(name) = 1537, "Event '{name}' already exists";
    unknown_event(name) = 1539, "Unknown event '{name}'";
    bad_event_interval() = 1542, "INTERVAL is either not positive or too big";
    event_ends_early() = 1543, "ENDS is either invalid or before STARTS";
    event_in_past() = 1588, "Event execution time is in the past and ON COMPLETION NOT PRESERVE is set. The event was dropped immediately after creation.";
    event_past_disabled() = 1544, "Event execution time is in the past. Event has been disabled";
    stacked_outside_handler() = 3004, "GET STACKED DIAGNOSTICS when handler not active";
    unknown_charset(charset) = 1115, "Unknown character set: '{charset}'";
    unknown_collation(collation) = 1273, "Unknown collation: '{collation}'";
    unknown_engine(engine) = 1286, "Unknown storage engine '{engine}'";
    collation_mismatch(collation, charset) = 1253, "COLLATION '{collation}' is not valid for CHARACTER SET '{charset}'";
}

/// `RESIGNAL` outside a handler; its SQLSTATE is not derived from the number.
pub fn resignal_without_handler() -> DbError {
    DbError::Raised(Box::new(RaisedCondition {
        code: 1645,
        state: "0K000".into(),
        message: "RESIGNAL when handler not active".into(),
        items: Vec::new(),
    }))
}
