use std::cmp::Ordering;

use trixdb_core::Decimal;
use trixdb_core::{Row, Value};
use trixdb_storage::key_codec::{
    decode_row_struct, encode_composite_key, encode_key_component, encode_row_struct,
};

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn key(value: &Value, desc: bool) -> Vec<u8> {
    encode_key_component(value, desc)
}

#[test]
fn int_ordering_1000_deterministic_pairs() {
    let mut rng = XorShift(0x853c_49e6_748f_ea9b);
    for _ in 0..1_000 {
        let a = rng.next() as i64;
        let b = rng.next() as i64;
        assert_eq!(
            key(&Value::Int64(a), false).cmp(&key(&Value::Int64(b), false)),
            a.cmp(&b),
            "{a} vs {b}"
        );
    }
}

#[test]
fn timestamp_ordering_1000_deterministic_pairs() {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    for _ in 0..1_000 {
        let a = rng.next() as i64;
        let b = rng.next() as i64;
        assert_eq!(
            key(&Value::Timestamp(a), false).cmp(&key(&Value::Timestamp(b), false)),
            a.cmp(&b),
            "{a} vs {b}"
        );
    }
}

#[test]
fn float_ordering_1000_deterministic_pairs() {
    let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
    let mut checked = 0;
    while checked < 1_000 {
        let a = f64::from_bits(rng.next());
        let b = f64::from_bits(rng.next());
        // NaN payloads are only required to have deterministic byte ordering;
        // numeric ordering properties are defined for non-NaN values.
        if a.is_nan() || b.is_nan() {
            continue;
        }
        assert_eq!(
            key(&Value::Float64(a), false).cmp(&key(&Value::Float64(b), false)),
            a.partial_cmp(&b).unwrap(),
            "{a:e} vs {b:e}"
        );
        checked += 1;
    }
    assert_eq!(
        key(&Value::Float64(-0.0), false),
        key(&Value::Float64(0.0), false)
    );
}

#[test]
fn decimal_ordering_1000_deterministic_pairs() {
    let mut rng = XorShift(0xdead_beef_cafe_f00d);
    for _ in 0..1_000 {
        let a = Decimal::new(rng.next() as i64, rng.below(29) as u32);
        let b = Decimal::new(rng.next() as i64, rng.below(29) as u32);
        assert_eq!(
            key(&Value::Decimal(a), false).cmp(&key(&Value::Decimal(b), false)),
            a.cmp(&b),
            "{a} vs {b}"
        );
    }
    assert_eq!(
        key(&Value::Decimal(Decimal::new(10, 1)), false),
        key(&Value::Decimal(Decimal::new(100, 2)), false),
        "1.0 and 1.00 must canonicalize identically"
    );
}

#[test]
fn varchar_ordering_1000_deterministic_pairs() {
    let alphabet = ['\0', 'a', 'b', 'z', '\u{7f}'];
    let mut rng = XorShift(0x1234_5678_9abc_def0);
    let string = |rng: &mut XorShift| {
        let len = rng.below(14) as usize;
        (0..len)
            .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
            .collect::<String>()
    };
    for _ in 0..1_000 {
        let a = string(&mut rng);
        let b = string(&mut rng);
        assert_eq!(
            key(&Value::Varchar(a.clone()), false).cmp(&key(&Value::Varchar(b.clone()), false)),
            a.cmp(&b),
            "{a:?} vs {b:?}"
        );
    }
}

#[test]
fn bytes_ordering_1000_deterministic_pairs() {
    let mut rng = XorShift(0xf00d_babe_cafe_beef);
    let bytes = |rng: &mut XorShift| {
        let len = rng.below(14) as usize;
        (0..len)
            .map(|_| (rng.below(4) * 63) as u8)
            .collect::<Vec<u8>>()
    };
    for _ in 0..1_000 {
        let a = bytes(&mut rng);
        let b = bytes(&mut rng);
        assert_eq!(
            key(&Value::Bytes(a.clone()), false).cmp(&key(&Value::Bytes(b.clone()), false)),
            a.cmp(&b),
            "{a:?} vs {b:?}"
        );
    }
}

fn nullable_int_asc(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Less,
        (_, Value::Null) => Ordering::Greater,
        (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
        _ => unreachable!(),
    }
}

fn nullable_text_desc(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        // Bytewise inversion means DESC NULL sorts after DESC non-NULL values.
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        (Value::Varchar(a), Value::Varchar(b)) => b.cmp(a),
        _ => unreachable!(),
    }
}

fn composite_semantic(a: &[Value], b: &[Value]) -> Ordering {
    nullable_int_asc(&a[0], &b[0]).then_with(|| nullable_text_desc(&a[1], &b[1]))
}

#[test]
fn bool_ordering_and_descending_bool_order() {
    assert_eq!(
        key(&Value::Bool(false), false).cmp(&key(&Value::Bool(true), false)),
        Ordering::Less
    );
    assert_eq!(
        key(&Value::Null, false).cmp(&key(&Value::Bool(false), false)),
        Ordering::Less
    );
    assert_eq!(
        key(&Value::Bool(true), true).cmp(&key(&Value::Bool(false), true)),
        Ordering::Less
    );
}

#[test]
fn descending_int64_composite_ordering_including_extremes() {
    let desc = [false, true];
    for (a, b) in [
        (i64::MAX, i64::MIN),
        (2, 1),
        (1, 2),
        (0, -1),
        (i64::MIN + 1, i64::MIN),
    ] {
        let left = vec![Value::Int64(7), Value::Int64(a)];
        let right = vec![Value::Int64(7), Value::Int64(b)];
        assert_eq!(
            encode_composite_key(&left, &desc).cmp(&encode_composite_key(&right, &desc)),
            b.cmp(&a),
            "DESC second component for {a} vs {b}"
        );
    }

    // Descending inversion is scoped to the second component only: the first
    // ascending component still dominates composite ordering.
    let left = vec![Value::Int64(1), Value::Int64(i64::MAX)];
    let right = vec![Value::Int64(2), Value::Int64(i64::MIN)];
    assert_eq!(
        encode_composite_key(&left, &desc).cmp(&encode_composite_key(&right, &desc)),
        Ordering::Less
    );
}

#[test]
fn composite_null_desc_ordering_1000_deterministic_pairs() {
    let mut rng = XorShift(0x0f0f_f0f0_aaaa_5555);
    let value = |rng: &mut XorShift| {
        let first = if rng.below(5) == 0 {
            Value::Null
        } else {
            Value::Int64((rng.next() % 20_000) as i64 - 10_000)
        };
        let second = if rng.below(5) == 0 {
            Value::Null
        } else {
            Value::Varchar(format!("{:04x}", rng.below(0x3000)))
        };
        vec![first, second]
    };
    let desc = [false, true];
    for _ in 0..1_000 {
        let a = value(&mut rng);
        let b = value(&mut rng);
        assert_eq!(
            encode_composite_key(&a, &desc).cmp(&encode_composite_key(&b, &desc)),
            composite_semantic(&a, &b),
            "{a:?} vs {b:?}"
        );
    }
}

#[test]
fn row_struct_roundtrip_and_trailing_rejection() {
    let row = Row::new(vec![
        Value::Null,
        Value::Bool(true),
        Value::Int64(-7),
        Value::Float64(2.5),
        Value::Decimal(Decimal::new(12345, 2)),
        Value::Varchar("hello\0world".into()),
        Value::Timestamp(-123456789),
        Value::Bytes(vec![0, 1, 0xff]),
        Value::Decimal("-12345678901234567890.123456789012345678".parse().unwrap()),
        Value::TimestampTz {
            utc_micros: -5,
            offset_minutes: -210,
        },
        Value::Time(-3_020_399_000_000),
        Value::IntervalYm(-14),
        Value::IntervalDs(i64::MAX),
    ]);
    let encoded = encode_row_struct(&row).unwrap();
    assert_eq!(decode_row_struct(&encoded).unwrap(), row);

    let mut trailing = encoded;
    trailing.push(0xaa);
    assert!(decode_row_struct(&trailing).is_err());
}

#[test]
fn decimal_extremes_and_scale_boundaries_sort_correctly() {
    // The NUMBER domain edges, 38-digit neighbours and digit-prefix pairs.
    let ordered = [
        "-99999999999999999999999999999999999999E87",
        "-12345678901234567890123456789012345678",
        "-12345678901234567890123456789012345677",
        "-1",
        "-0.1201",
        "-0.12",
        "-1E-130",
        "0",
        "1E-130",
        "0.1",
        "0.11",
        "0.12",
        "0.1201",
        "1",
        "10",
        "12345678901234567890123456789012345677",
        "12345678901234567890123456789012345678",
        "99999999999999999999999999999999999999E87",
    ]
    .map(|text| text.parse::<Decimal>().unwrap());
    for pair in ordered.windows(2) {
        assert_eq!(
            key(&Value::Decimal(pair[0]), false).cmp(&key(&Value::Decimal(pair[1]), false)),
            Ordering::Less,
            "{} < {}",
            pair[0],
            pair[1]
        );
    }
    // Descending order is the exact reverse.
    for pair in ordered.windows(2) {
        assert!(key(&Value::Decimal(pair[0]), true) > key(&Value::Decimal(pair[1]), true));
    }
}

#[test]
fn time_and_interval_keys_sort_by_signed_value() {
    let wrap: [fn(i32) -> Value; 3] = [
        |v| Value::Time(i64::from(v)),
        |v| Value::IntervalDs(i64::from(v)),
        Value::IntervalYm,
    ];
    for make in wrap {
        for pair in [i32::MIN, -13, -1, 0, 1, 12, i32::MAX].windows(2) {
            assert!(key(&make(pair[0]), false) < key(&make(pair[1]), false));
            assert!(key(&make(pair[0]), true) > key(&make(pair[1]), true));
        }
    }
}
