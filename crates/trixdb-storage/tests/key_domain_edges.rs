//! Generated edge cases tying a domain's order and equality to its key bytes
//! (G10.C): 2^53, 2^63, 2^64, 38 significant digits, signed zero, negative
//! epochs, embedded NUL and prefix ordering, both directions, partial NULLs.
//! Source-pass cases, not executed during that campaign.

use std::cmp::Ordering;

use trixdb_core::domain::{FloatWidth, Pad, SpecialPolicy, ZonePolicy};
use trixdb_core::{CollationId, Decimal, Domain, LengthUnit, Value};
use trixdb_storage::key_codec::{encode_composite_key_into, encode_key_component};

fn decimal(text: &str) -> Value {
    Value::Decimal(text.parse::<Decimal>().unwrap())
}

/// Every ordered pair of the domain agrees with its key bytes, ascending and
/// descending: equal values share bytes, unequal values order the same way.
fn assert_keys_follow_domain(domain: &Domain, values: &[Value]) {
    for left in values {
        for right in values {
            let order = domain.cmp_sort(left, right, true);
            let a = domain.canonical_key(left).unwrap();
            let b = domain.canonical_key(right).unwrap();
            assert_eq!(
                encode_key_component(&a, false).cmp(&encode_key_component(&b, false)),
                order,
                "ascending {left:?} vs {right:?} in {domain:?}"
            );
            assert_eq!(
                encode_key_component(&a, true).cmp(&encode_key_component(&b, true)),
                order.reverse(),
                "descending {left:?} vs {right:?} in {domain:?}"
            );
            assert_eq!(
                domain.compare_sql(left, right).unwrap(),
                Some(order),
                "comparison {left:?} vs {right:?} in {domain:?}"
            );
        }
    }
}

#[test]
fn signed_and_unsigned_extremes() {
    let around = |pivot: i64| [pivot - 1, pivot, pivot + 1];
    let mut signed: Vec<Value> = [i64::MIN, -1, 0, 1, i64::MAX]
        .into_iter()
        .chain(around(1 << 53))
        .chain(around(-(1 << 53)))
        .map(Value::Int64)
        .collect();
    assert_keys_follow_domain(&Domain::signed(64).unwrap(), &signed);

    // The unsigned domain spans 2^63 and 2^64 - 1 in its exact form.
    signed.retain(|value| matches!(value, Value::Int64(n) if *n >= 0));
    signed.extend([
        decimal("9223372036854775807"),
        decimal("9223372036854775808"),
        decimal("18446744073709551615"),
    ]);
    let unsigned = Domain::unsigned(64).unwrap();
    assert_keys_follow_domain(&unsigned, &signed);
    assert!(
        unsigned
            .canonical_key(&decimal("18446744073709551616"))
            .is_err()
    );
    assert!(unsigned.canonical_key(&Value::Int64(-1)).is_err());
}

#[test]
fn decimal_precision_scale_and_carry() {
    let values: Vec<Value> = [
        "-99999999999999999999999999999999999999",
        "-18446744073709551616",
        "-1",
        "-0.0000000000000000000000000000000000001",
        "0",
        "0.0000000000000000000000000000000000001",
        "0.9999999999999999999999999999999999999",
        "1",
        "1.00",
        "9007199254740992",
        "9007199254740993",
        "18446744073709551616",
        "99999999999999999999999999999999999998",
        "99999999999999999999999999999999999999",
    ]
    .into_iter()
    .map(decimal)
    .collect();
    assert_keys_follow_domain(&Domain::decimal(None, None).unwrap(), &values);
}

#[test]
fn signed_zero_and_neighbouring_floats() {
    let domain = Domain::binary_float(FloatWidth::F64, SpecialPolicy::Reject);
    let negative = domain.canonical_key(&Value::Float64(-0.0)).unwrap();
    let positive = domain.canonical_key(&Value::Float64(0.0)).unwrap();
    assert_eq!(
        encode_key_component(&negative, false),
        encode_key_component(&positive, false)
    );
    let values: Vec<Value> = [
        f64::MIN,
        -9_007_199_254_740_992.0,
        -1.0,
        -f64::MIN_POSITIVE,
        0.0,
        f64::MIN_POSITIVE,
        1.0,
        9_007_199_254_740_992.0,
        f64::MAX,
    ]
    .into_iter()
    .map(Value::Float64)
    .collect();
    assert_keys_follow_domain(&domain, &values);
}

#[test]
fn negative_epochs_unicode_embedded_nul_and_prefixes() {
    let instants: Vec<Value> = [i64::MIN, -62_135_596_800_000_000, -1, 0, 1, i64::MAX]
        .into_iter()
        .map(Value::Timestamp)
        .collect();
    assert_keys_follow_domain(&Domain::date_time(6, ZonePolicy::Local).unwrap(), &instants);

    let text = Domain::text(None, LengthUnit::Characters, Pad::None, CollationId::Binary).unwrap();
    let strings: Vec<Value> = [
        "",
        "\0",
        "\0\0",
        "a",
        "a\0",
        "a\0b",
        "a\u{1}",
        "ab",
        "b",
        "\u{e9}",
        "\u{1d11e}",
    ]
    .into_iter()
    .map(|s| Value::Varchar(s.to_string()))
    .collect();
    assert_keys_follow_domain(&text, &strings);
}

#[test]
fn partial_nulls_stay_distinct_and_ordered() {
    let key = |parts: &[Value], desc: &[bool]| {
        let mut out = Vec::new();
        encode_composite_key_into(parts, desc, &mut out);
        out
    };
    let one = Value::Int64(1);
    let tuples = [
        vec![Value::Null, Value::Null],
        vec![Value::Null, one.clone()],
        vec![one.clone(), Value::Null],
        vec![one.clone(), one.clone()],
    ];
    for (index, tuple) in tuples.iter().enumerate() {
        for other in &tuples[index + 1..] {
            assert_eq!(
                key(tuple, &[false, false]).cmp(&key(other, &[false, false])),
                Ordering::Less
            );
            assert_eq!(
                key(tuple, &[true, true]).cmp(&key(other, &[true, true])),
                Ordering::Greater
            );
        }
    }
}
