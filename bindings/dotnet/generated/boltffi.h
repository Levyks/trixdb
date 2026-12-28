#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#if defined(_MSC_VER)
#include <intrin.h>
#elif !defined(__cplusplus)
#include <stdatomic.h>
#endif

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    int32_t code;
} FfiStatus;

#ifdef __cplusplus
static inline FfiStatus boltffi_status_from_code(int32_t code) {
    FfiStatus status = { code };
    return status;
}
#define FFI_STATUS_OK boltffi_status_from_code(0)
#define FFI_STATUS_NULL_POINTER boltffi_status_from_code(1)
#define FFI_STATUS_BUFFER_TOO_SMALL boltffi_status_from_code(2)
#define FFI_STATUS_INVALID_ARG boltffi_status_from_code(3)
#define FFI_STATUS_CANCELLED boltffi_status_from_code(4)
#define FFI_STATUS_INTERNAL_ERROR boltffi_status_from_code(100)
#else
#define FFI_STATUS_OK ((FfiStatus){0})
#define FFI_STATUS_NULL_POINTER ((FfiStatus){1})
#define FFI_STATUS_BUFFER_TOO_SMALL ((FfiStatus){2})
#define FFI_STATUS_INVALID_ARG ((FfiStatus){3})
#define FFI_STATUS_CANCELLED ((FfiStatus){4})
#define FFI_STATUS_INTERNAL_ERROR ((FfiStatus){100})
#endif

typedef struct {
    uint8_t *ptr;
    uintptr_t len;
    uintptr_t cap;
    uintptr_t align;
} FfiBuf_u8;

typedef struct {
    uint8_t *ptr;
    uintptr_t len;
    uintptr_t cap;
} FfiString;

typedef struct {
    FfiString message;
} FfiError;

typedef struct {
    const uint8_t *ptr;
    uintptr_t len;
} FfiSpan;

static inline FfiSpan boltffi_span(const uint8_t *ptr, uintptr_t len) {
    FfiSpan span;
    span.ptr = ptr;
    span.len = len;
    return span;
}

typedef struct {
    uint8_t *ptr;
    uintptr_t len;
} FfiSpanMut;

static inline FfiSpanMut boltffi_span_mut(uint8_t *ptr, uintptr_t len) {
    FfiSpanMut span;
    span.ptr = ptr;
    span.len = len;
    return span;
}

typedef struct {
    FfiSpan input;
    FfiBuf_u8 output;
} FfiWriteback;

static inline FfiWriteback boltffi_writeback(const uint8_t *ptr, uintptr_t len) {
    FfiWriteback writeback;
    writeback.input = boltffi_span(ptr, len);
    writeback.output.ptr = NULL;
    writeback.output.len = 0;
    writeback.output.cap = 0;
    writeback.output.align = 0;
    return writeback;
}

typedef const void *RustFutureHandle;
typedef int8_t StreamPollResult;
typedef int32_t WaitResult;
typedef void (*RustFutureContinuationCallback)(uint64_t callback_data, int8_t poll_result);
typedef void (*StreamContinuationCallback)(uint64_t callback_data, StreamPollResult result);

#if defined(_MSC_VER)
static inline bool boltffi_atomic_u8_cas(uint8_t *state, uint8_t expected, uint8_t desired) {
    return _InterlockedCompareExchange8((volatile char *)state, (char)desired, (char)expected) == (char)expected;
}

static inline uint64_t boltffi_atomic_u64_exchange(uint64_t *slot, uint64_t value) {
    return (uint64_t)_InterlockedExchange64((volatile __int64 *)slot, (__int64)value);
}

static inline bool boltffi_atomic_u64_cas(uint64_t *slot, uint64_t expected, uint64_t desired) {
    return (uint64_t)_InterlockedCompareExchange64((volatile __int64 *)slot, (__int64)desired, (__int64)expected) == expected;
}

static inline uint64_t boltffi_atomic_u64_load(uint64_t *slot) {
    return (uint64_t)_InterlockedCompareExchange64((volatile __int64 *)slot, 0, 0);
}
#elif defined(__cplusplus) && (defined(__clang__) || defined(__GNUC__))
static inline bool boltffi_atomic_u8_cas(uint8_t *state, uint8_t expected, uint8_t desired) {
    return __atomic_compare_exchange_n(state, &expected, desired, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
}

static inline uint64_t boltffi_atomic_u64_exchange(uint64_t *slot, uint64_t value) {
    return __atomic_exchange_n(slot, value, __ATOMIC_ACQ_REL);
}

static inline bool boltffi_atomic_u64_cas(uint64_t *slot, uint64_t expected, uint64_t desired) {
    return __atomic_compare_exchange_n(slot, &expected, desired, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
}

static inline uint64_t boltffi_atomic_u64_load(uint64_t *slot) {
    return __atomic_load_n(slot, __ATOMIC_ACQUIRE);
}
#elif defined(__cplusplus)
#error "BoltFFI C++ atomics require GCC, Clang, or MSVC"
#else
static inline bool boltffi_atomic_u8_cas(uint8_t *state, uint8_t expected, uint8_t desired) {
    return atomic_compare_exchange_strong_explicit((_Atomic uint8_t *)state, &expected, desired, memory_order_acq_rel, memory_order_acquire);
}

static inline uint64_t boltffi_atomic_u64_exchange(uint64_t *slot, uint64_t value) {
    return atomic_exchange_explicit((_Atomic uint64_t *)slot, value, memory_order_acq_rel);
}

static inline bool boltffi_atomic_u64_cas(uint64_t *slot, uint64_t expected, uint64_t desired) {
    return atomic_compare_exchange_strong_explicit((_Atomic uint64_t *)slot, &expected, desired, memory_order_acq_rel, memory_order_acquire);
}

static inline uint64_t boltffi_atomic_u64_load(uint64_t *slot) {
    return atomic_load_explicit((_Atomic uint64_t *)slot, memory_order_acquire);
}
#endif

typedef struct {
    uint64_t handle;
    const void *vtable;
} BoltFFICallbackHandle;

void boltffi_free_string(FfiString string);
void boltffi_free_buf(FfiBuf_u8 buf);
FfiString boltffi_buf_into_string(FfiBuf_u8 buf);
FfiBuf_u8 boltffi_buf_from_bytes(const uint8_t *ptr, uintptr_t len);
FfiBuf_u8 boltffi_buf_with_len(uintptr_t len);
FfiBuf_u8 boltffi_callback_error(const uint8_t *message, uintptr_t length);
FfiStatus boltffi_last_error_message(FfiString *out);
void boltffi_clear_last_error(void);
typedef struct { bool is_some; uint32_t value; } FfiOption_uint32_t;
typedef int32_t ___BindKindTag;
#define BIND_KIND_TAG_POSITIONAL ((___BindKindTag)0)
#define BIND_KIND_TAG_NUMBERED ((___BindKindTag)1)
#define BIND_KIND_TAG_NAMED ((___BindKindTag)2)
typedef int32_t ___ErrorCode;
#define ERROR_CODE_SYNTAX ((___ErrorCode)0)
#define ERROR_CODE_TABLE_NOT_FOUND ((___ErrorCode)1)
#define ERROR_CODE_INVALID_OBJECT ((___ErrorCode)2)
#define ERROR_CODE_TABLE_ALREADY_EXISTS ((___ErrorCode)3)
#define ERROR_CODE_COLUMN_NOT_FOUND ((___ErrorCode)4)
#define ERROR_CODE_UNIQUE_VIOLATION ((___ErrorCode)5)
#define ERROR_CODE_NOT_NULL_VIOLATION ((___ErrorCode)6)
#define ERROR_CODE_FOREIGN_KEY_VIOLATION ((___ErrorCode)7)
#define ERROR_CODE_CHECK_VIOLATION ((___ErrorCode)8)
#define ERROR_CODE_TYPE_MISMATCH ((___ErrorCode)9)
#define ERROR_CODE_OUT_OF_RANGE ((___ErrorCode)10)
#define ERROR_CODE_NUMERIC_OVERFLOW ((___ErrorCode)11)
#define ERROR_CODE_VALUE_TOO_LONG ((___ErrorCode)12)
#define ERROR_CODE_DIVISION_BY_ZERO ((___ErrorCode)13)
#define ERROR_CODE_INVALID_NUMBER ((___ErrorCode)14)
#define ERROR_CODE_INVALID_TEMPORAL ((___ErrorCode)15)
#define ERROR_CODE_SERIALIZATION_CONFLICT ((___ErrorCode)16)
#define ERROR_CODE_DEADLOCK_DETECTED ((___ErrorCode)17)
#define ERROR_CODE_LOCK_WAIT_TIMEOUT ((___ErrorCode)18)
#define ERROR_CODE_RESOURCE_BUSY ((___ErrorCode)19)
#define ERROR_CODE_AUTHENTICATION_FAILED ((___ErrorCode)20)
#define ERROR_CODE_INSUFFICIENT_PRIVILEGES ((___ErrorCode)21)
#define ERROR_CODE_READ_ONLY_TRANSACTION ((___ErrorCode)22)
#define ERROR_CODE_CANCELLED ((___ErrorCode)23)
#define ERROR_CODE_SAVEPOINT_MISSING ((___ErrorCode)24)
#define ERROR_CODE_COMMIT_OUTCOME_UNKNOWN ((___ErrorCode)25)
#define ERROR_CODE_RECOVERY_REQUIRED ((___ErrorCode)26)
#define ERROR_CODE_SESSION_INVALIDATED ((___ErrorCode)27)
#define ERROR_CODE_SESSION_POISONED ((___ErrorCode)28)
#define ERROR_CODE_STALE_STATEMENT ((___ErrorCode)29)
#define ERROR_CODE_WRONG_ENGINE ((___ErrorCode)30)
#define ERROR_CODE_UNSUPPORTED ((___ErrorCode)31)
#define ERROR_CODE_HANDLE_CLOSED ((___ErrorCode)32)
#define ERROR_CODE_INVALID_ARGUMENT ((___ErrorCode)33)
#define ERROR_CODE_STORAGE ((___ErrorCode)34)
#define ERROR_CODE_RESOURCE_EXCEEDED ((___ErrorCode)35)
#define ERROR_CODE_BATCH_FAILED ((___ErrorCode)36)
#define ERROR_CODE_VENDOR_ERROR ((___ErrorCode)37)
#define ERROR_CODE_INTERNAL ((___ErrorCode)38)
typedef int32_t ___ErrorPhase;
#define ERROR_PHASE_CONNECT ((___ErrorPhase)0)
#define ERROR_PHASE_PREPARE ((___ErrorPhase)1)
#define ERROR_PHASE_EXECUTE ((___ErrorPhase)2)
#define ERROR_PHASE_FETCH ((___ErrorPhase)3)
#define ERROR_PHASE_COMMIT ((___ErrorPhase)4)
#define ERROR_PHASE_ROLLBACK ((___ErrorPhase)5)
typedef uint32_t ___FfiValue;
#define FFI_VALUE_UUID ((___FfiValue)0)
#define FFI_VALUE_LOB ((___FfiValue)1)
#define FFI_VALUE_NULL ((___FfiValue)2)
#define FFI_VALUE_BOOL ((___FfiValue)3)
#define FFI_VALUE_INT64 ((___FfiValue)4)
#define FFI_VALUE_FLOAT64 ((___FfiValue)5)
#define FFI_VALUE_DECIMAL ((___FfiValue)6)
#define FFI_VALUE_VARCHAR ((___FfiValue)7)
#define FFI_VALUE_TIMESTAMP ((___FfiValue)8)
#define FFI_VALUE_BYTES ((___FfiValue)9)
#define FFI_VALUE_TIMESTAMP_TZ ((___FfiValue)10)
#define FFI_VALUE_TIME ((___FfiValue)11)
#define FFI_VALUE_INTERVAL_YM ((___FfiValue)12)
#define FFI_VALUE_INTERVAL_DS ((___FfiValue)13)
typedef uint32_t ___KeyRequest;
#define KEY_REQUEST_NONE ((___KeyRequest)0)
#define KEY_REQUEST_IDENTITY ((___KeyRequest)1)
#define KEY_REQUEST_NAMED ((___KeyRequest)2)
#define KEY_REQUEST_POSITIONS ((___KeyRequest)3)
typedef int32_t ___OutcomeKind;
#define OUTCOME_KIND_ROWS ((___OutcomeKind)0)
#define OUTCOME_KIND_MUTATION ((___OutcomeKind)1)
#define OUTCOME_KIND_COMMAND ((___OutcomeKind)2)
typedef int32_t ___RetryKind;
#define RETRY_KIND_NEVER ((___RetryKind)0)
#define RETRY_KIND_TRANSACTION ((___RetryKind)1)
#define RETRY_KIND_REPREPARE ((___RetryKind)2)
#define RETRY_KIND_OUTCOME_UNKNOWN ((___RetryKind)3)
#define RETRY_KIND_REOPEN_SESSION ((___RetryKind)4)
typedef int32_t ___SqlDialect;
#define SQL_DIALECT_ORACLE ((___SqlDialect)0)
#define SQL_DIALECT_MY_SQL ((___SqlDialect)1)
typedef int32_t ___SqlTypeTag;
#define SQL_TYPE_TAG_DECIMAL ((___SqlTypeTag)0)
#define SQL_TYPE_TAG_INT64 ((___SqlTypeTag)1)
#define SQL_TYPE_TAG_FLOAT64 ((___SqlTypeTag)2)
#define SQL_TYPE_TAG_VARCHAR ((___SqlTypeTag)3)
#define SQL_TYPE_TAG_TIMESTAMP ((___SqlTypeTag)4)
#define SQL_TYPE_TAG_BYTES ((___SqlTypeTag)5)
#define SQL_TYPE_TAG_BOOL ((___SqlTypeTag)6)
#define SQL_TYPE_TAG_DATE ((___SqlTypeTag)7)
#define SQL_TYPE_TAG_DATE_ONLY ((___SqlTypeTag)8)
#define SQL_TYPE_TAG_TIMESTAMP_TZ ((___SqlTypeTag)9)
#define SQL_TYPE_TAG_TIME ((___SqlTypeTag)10)
#define SQL_TYPE_TAG_INTERVAL_YM ((___SqlTypeTag)11)
#define SQL_TYPE_TAG_INTERVAL_DS ((___SqlTypeTag)12)
#define SQL_TYPE_TAG_JSON ((___SqlTypeTag)13)
#define SQL_TYPE_TAG_UUID ((___SqlTypeTag)14)
#define SQL_TYPE_TAG_UNSIGNED ((___SqlTypeTag)15)
#define SQL_TYPE_TAG_ENUM ((___SqlTypeTag)16)
#define SQL_TYPE_TAG_TIMESTAMP_LTZ ((___SqlTypeTag)17)
#define SQL_TYPE_TAG_BLOB ((___SqlTypeTag)18)
typedef int32_t ___StatementKindTag;
#define STATEMENT_KIND_TAG_QUERY ((___StatementKindTag)0)
#define STATEMENT_KIND_TAG_MUTATION ((___StatementKindTag)1)
#define STATEMENT_KIND_TAG_MUTATION_RETURNING ((___StatementKindTag)2)
#define STATEMENT_KIND_TAG_COMMAND ((___StatementKindTag)3)
typedef int32_t ___TxnStateKind;
#define TXN_STATE_KIND_IDLE ((___TxnStateKind)0)
#define TXN_STATE_KIND_ACTIVE ((___TxnStateKind)1)
#define TXN_STATE_KIND_COMMITTING ((___TxnStateKind)2)
#define TXN_STATE_KIND_IN_DOUBT ((___TxnStateKind)3)
#define TXN_STATE_KIND_INVALIDATED ((___TxnStateKind)4)
typedef struct {
    uint8_t outcome;
    FfiBuf_u8 error;
} FfiFallible_void;
typedef struct {
    uint8_t outcome;
    bool success;
    FfiBuf_u8 error;
} FfiFallible_bool;
typedef struct {
    uint8_t outcome;
    uint64_t success;
    FfiBuf_u8 error;
} FfiFallible_uint64_t;
typedef struct {
    uint8_t outcome;
    FfiBuf_u8 success;
    FfiBuf_u8 error;
} FfiFallible_FfiBuf_u8;
void boltffi_release_class_10trixdb_ffi16TrixCancelHandle(uint64_t handle);
FfiStatus boltffi_method_class_10trixdb_ffi16TrixCancelHandle6cancel(uint64_t receiver);
uint64_t boltffi_method_class_10trixdb_ffi16TrixCancelHandle10generation(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi15TrixCancelToken(uint64_t handle);
FfiStatus boltffi_method_class_10trixdb_ffi15TrixCancelToken6cancel(uint64_t receiver);
bool boltffi_method_class_10trixdb_ffi15TrixCancelToken12is_cancelled(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi10TrixCursor(uint64_t handle);
FfiBuf_u8 boltffi_method_class_10trixdb_ffi10TrixCursor7columns(uint64_t receiver);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi10TrixCursor12fetch_packed(uint64_t receiver, uint32_t max_rows, uint64_t max_bytes, FfiOption_uint32_t inline_bytes);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi10TrixCursor8read_lob(uint64_t receiver, uint64_t id, uint64_t offset, uint32_t max_bytes);
FfiFallible_void boltffi_method_class_10trixdb_ffi10TrixCursor11release_lob(uint64_t receiver, uint64_t id);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi10TrixCursor5fetch(uint64_t receiver, uint32_t max_rows, uint64_t max_bytes);
FfiFallible_void boltffi_method_class_10trixdb_ffi10TrixCursor13close_checked(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi12TrixDatabase(uint64_t handle);
FfiFallible_uint64_t boltffi_init_class_10trixdb_ffi12TrixDatabase9in_memory(void);
FfiFallible_uint64_t boltffi_init_class_10trixdb_ffi12TrixDatabase4open(FfiSpan path);
FfiFallible_uint64_t boltffi_init_class_10trixdb_ffi12TrixDatabase17open_with_options(FfiSpan path, FfiSpan options);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase11serve_mysql(uint64_t receiver, FfiSpan address);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase9serve_tns(uint64_t receiver, FfiSpan address, FfiSpan service_name);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase33serve_tns_with_timestamps_as_date(uint64_t receiver, FfiSpan address, FfiSpan service_name, bool timestamps_as_date);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase7connect(uint64_t receiver, FfiSpan options);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase5login(uint64_t receiver, FfiSpan options);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase24authenticate_and_connect(uint64_t receiver, FfiSpan user, FfiSpan password, FfiSpan options);
FfiFallible_void boltffi_method_class_10trixdb_ffi12TrixDatabase22ensure_bootstrap_admin(uint64_t receiver, FfiSpan user, FfiSpan password);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase15memory_template(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi12TrixDatabase4sync(uint64_t receiver);
uint64_t boltffi_method_class_10trixdb_ffi12TrixDatabase15active_sessions(uint64_t receiver);
bool boltffi_method_class_10trixdb_ffi12TrixDatabase11is_shutdown(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi12TrixDatabase13close_checked(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi12TrixDatabase8shutdown(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi13TrixExecution(uint64_t handle);
FfiBuf_u8 boltffi_method_class_10trixdb_ffi13TrixExecution7summary(uint64_t receiver);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi13TrixExecution11take_cursor(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi13TrixExecution13close_checked(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi12TrixListener(uint64_t handle);
FfiBuf_u8 boltffi_method_class_10trixdb_ffi12TrixListener13local_address(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi12TrixListener13close_checked(uint64_t receiver, uint64_t grace_millis);
void boltffi_release_class_10trixdb_ffi12TrixPrepared(uint64_t handle);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi12TrixPrepared8describe(uint64_t receiver);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixPrepared14retained_bytes(uint64_t receiver);
FfiStatus boltffi_method_class_10trixdb_ffi12TrixPrepared7release(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi11TrixSession(uint64_t handle);
FfiStatus boltffi_method_class_10trixdb_ffi11TrixSession6cancel(uint64_t receiver);
uint64_t boltffi_method_class_10trixdb_ffi11TrixSession13cancel_handle(uint64_t receiver);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession7prepare(uint64_t receiver, FfiSpan sql);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession7execute(uint64_t receiver, FfiSpan sql, FfiSpan params);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession19execute_with_cancel(uint64_t receiver, uint64_t token, FfiSpan sql, FfiSpan params, FfiSpan keys);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession5query(uint64_t receiver, FfiSpan sql, FfiSpan params);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession17query_with_cancel(uint64_t receiver, uint64_t token, FfiSpan sql, FfiSpan params);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession16execute_prepared(uint64_t receiver, uint64_t stmt, FfiSpan params);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession28execute_prepared_with_cancel(uint64_t receiver, uint64_t token, uint64_t stmt, FfiSpan params, FfiSpan keys);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession14query_prepared(uint64_t receiver, uint64_t stmt, FfiSpan params);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi11TrixSession26query_prepared_with_cancel(uint64_t receiver, uint64_t token, uint64_t stmt, FfiSpan params);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi11TrixSession22execute_batch_prepared(uint64_t receiver, uint64_t stmt, FfiSpan rows, bool atomic, uint32_t chunk_size);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi11TrixSession34execute_batch_prepared_with_cancel(uint64_t receiver, uint64_t token, uint64_t stmt, FfiSpan rows, bool atomic, uint32_t chunk_size, FfiSpan keys);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession6commit(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession8rollback(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession9savepoint(uint64_t receiver, FfiSpan name);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession21rollback_to_savepoint(uint64_t receiver, FfiSpan name);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession17release_savepoint(uint64_t receiver, FfiSpan name);
FfiFallible_bool boltffi_method_class_10trixdb_ffi11TrixSession10autocommit(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession14set_autocommit(uint64_t receiver, bool enabled);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession13set_read_only(uint64_t receiver, bool read_only);
FfiFallible_bool boltffi_method_class_10trixdb_ffi11TrixSession14in_transaction(uint64_t receiver);
FfiFallible_FfiBuf_u8 boltffi_method_class_10trixdb_ffi11TrixSession5state(uint64_t receiver);
FfiFallible_void boltffi_method_class_10trixdb_ffi11TrixSession5reset(uint64_t receiver);
FfiStatus boltffi_method_class_10trixdb_ffi11TrixSession7release(uint64_t receiver);
void boltffi_release_class_10trixdb_ffi12TrixTemplate(uint64_t handle);
FfiFallible_uint64_t boltffi_method_class_10trixdb_ffi12TrixTemplate4fork(uint64_t receiver);
FfiStatus boltffi_method_class_10trixdb_ffi12TrixTemplate7release(uint64_t receiver);
uint64_t boltffi_function_10trixdb_ffi16new_cancel_token(void);
FfiFallible_uint64_t boltffi_function_10trixdb_ffi9open_file(FfiSpan path);
FfiFallible_uint64_t boltffi_function_10trixdb_ffi22open_file_with_options(FfiSpan path, FfiSpan options);
FfiFallible_uint64_t boltffi_function_10trixdb_ffi14open_in_memory(void);
uint32_t boltffi_function_10trixdb_ffi18trixdb_abi_version(void);
FfiBuf_u8 boltffi_function_10trixdb_ffi21trixdb_engine_version(void);

#ifdef __cplusplus
}
#endif