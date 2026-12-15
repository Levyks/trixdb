//! K1.3 catalog codec golden fixtures, roundtrips and corruption matrix.
//! Golden bytes are the on-disk format: if a change alters them deliberately,
//! bump the format version instead of editing the expectations.

use trixdb_core::{DataType, IntervalUnit, PartitionMeta, PartitionSpec};
use trixdb_sql::catalog::{ColumnDef, IndexColumnDef, IndexDef, TableDef};
use trixdb_sql::catalog_codec::{
    decode_partition_meta, decode_sequence, decode_table, decode_view, encode_partition_meta,
    encode_sequence, encode_table, encode_view,
};

fn fixture_table() -> TableDef {
    TableDef {
        id: 7,
        schema: "SCOTT".into(),
        spelling: String::new(),
        name: "EMP".into(),
        columns: vec![
            ColumnDef::visible(
                "ID",
                DataType::Decimal {
                    precision: Some(10),
                    scale: Some(0),
                },
                false,
            ),
            ColumnDef::visible("NAME", DataType::Varchar { max_len: Some(100) }, true),
            ColumnDef::visible("TS", DataType::timestamp(), true),
        ],
        primary_key: vec![0],
        indexes: vec![IndexDef {
            id: 1,
            name: "SYS_C7_PK".into(),
            spelling: String::new(),
            columns: vec![IndexColumnDef {
                column_idx: 0,
                desc: false,
            }],
            unique: true,
            kind: trixdb_sql::catalog::IndexKind::PrimaryAlias,
            nulls: trixdb_sql::catalog::UniqueNulls::ExemptAllNull,
            constraint: Some(trixdb_sql::catalog::ConstraintProvenance::PrimaryKey),
        }],
        partition: None,
        creation: trixdb_sql::config::CreationContext::capture(&trixdb_sql::SessionConfig::oracle()),
        checks: Vec::new(),
        foreign_keys: Vec::new(),
    }
}

#[test]
fn table_roundtrip_is_exact() {
    let table = fixture_table();
    let decoded = decode_table(&encode_table(&table)).unwrap();
    assert_eq!(decoded, table);
}

#[test]
fn table_with_partition_roundtrip() {
    let mut table = fixture_table();
    table.partition = Some(PartitionSpec {
        column_idx: 2,
        interval_unit: IntervalUnit::Day,
        interval_count: 1,
        retention: Some((IntervalUnit::Month, 3)),
        transition_bound: Some(1_700_000_000_000_000),
    });
    let decoded = decode_table(&encode_table(&table)).unwrap();
    assert_eq!(decoded, table);
}

#[test]
fn golden_table_envelope_bytes() {
    let bytes = encode_table(&fixture_table());
    // Envelope: version 1, kind 1 (table).
    assert_eq!(bytes[0], 1, "format version byte");
    assert_eq!(bytes[1], 1, "table kind byte");
    // First field: tag 1 (id), len 4, value 7 big-endian.
    assert_eq!(&bytes[2..11], &[1, 0, 0, 0, 4, 0, 0, 0, 7]);
}

#[test]
fn every_datatype_variant_roundtrips() {
    let types = vec![
        DataType::Decimal {
            precision: None,
            scale: None,
        },
        DataType::Decimal {
            precision: Some(38),
            scale: Some(-2),
        },
        DataType::Int64,
        DataType::Float64,
        DataType::Varchar { max_len: None },
        DataType::Varchar {
            max_len: Some(4000),
        },
        DataType::timestamp(),
        DataType::Bytes,
        DataType::Bool,
    ];
    for ty in types {
        let mut table = fixture_table();
        table.columns[1].data_type = ty.clone();
        let decoded = decode_table(&encode_table(&table)).unwrap();
        assert_eq!(decoded.columns[1].data_type, ty, "type must roundtrip");
    }
}

#[test]
fn negative_scale_roundtrips() {
    let table = {
        let mut t = fixture_table();
        t.columns[0].data_type = DataType::Decimal {
            precision: Some(5),
            scale: Some(-3),
        };
        t
    };
    let decoded = decode_table(&encode_table(&table)).unwrap();
    assert_eq!(
        decoded.columns[0].data_type,
        DataType::Decimal {
            precision: Some(5),
            scale: Some(-3)
        }
    );
}

#[test]
fn sequence_and_view_roundtrips() {
    use trixdb_sql::catalog::{SequenceDef, ViewDef};
    let sequence = SequenceDef {
        id: 3,
        schema: "S".into(),
        name: "SEQ".into(),
        start: -5,
        increment: -1,
        min_value: Some(-100),
        max_value: None,
        cycle: true,
    };
    assert_eq!(
        decode_sequence(&encode_sequence(&sequence)).unwrap(),
        sequence
    );

    let view = ViewDef {
        id: 9,
        schema: "S".into(),
        name: "V".into(),
        spelling: String::new(),
        query_sql: "SELECT 1 FROM DUAL".into(),
        creation: trixdb_sql::config::CreationContext::capture(&trixdb_sql::SessionConfig::oracle()),
        columns: vec![ColumnDef::visible("X", DataType::Bool, true)],
        references: std::sync::Arc::from(Vec::new().into_boxed_slice()),
    };
    assert_eq!(decode_view(&encode_view(&view)).unwrap(), view);
}

#[test]
fn legacy_program_unit_source_decodes_with_oracle_context_and_roundtrips() {
    use trixdb_sql::catalog::ProgramUnitKind;
    use trixdb_sql::catalog_codec::{decode_program_unit, encode_program_unit};
    let legacy = b"CREATE OR REPLACE PROCEDURE P IS BEGIN NULL; END;";
    let unit = decode_program_unit(legacy, "APP", ProgramUnitKind::Procedure, "P").unwrap();
    assert_eq!(unit.source.as_bytes(), legacy);
    assert_eq!(unit.creation.dialect, trixdb_core::Dialect::Oracle);
    assert_eq!(unit.creation.schema, "APP");
    assert_eq!(unit.rights, trixdb_sql::catalog::RightsPolicy::Definer);
    assert_eq!(unit.version, 0);
    let encoded = encode_program_unit(&unit);
    let decoded = decode_program_unit(&encoded, "APP", ProgramUnitKind::Procedure, "P").unwrap();
    assert_eq!(decoded, unit);
}

#[test]
fn partition_meta_roundtrip_and_golden() {
    let meta = PartitionMeta {
        id: 42,
        name: "P2024_01".into(),
        low_bound: -1,
        high_bound: i64::MAX,
    };
    let bytes = encode_partition_meta(&meta);
    assert_eq!(&bytes[..2], &[1, 4], "version + partition kind");
    assert_eq!(decode_partition_meta(&bytes).unwrap(), meta);
}

#[test]
fn truncation_at_every_prefix_errors() {
    let bytes = encode_table(&fixture_table());
    for len in 0..bytes.len() {
        assert!(
            decode_table(&bytes[..len]).is_err(),
            "truncated table encoding of len {len} must error"
        );
    }
    let full = decode_table(&bytes).unwrap();
    assert_eq!(full, fixture_table());
}

#[test]
fn corruption_matrix() {
    let bytes = encode_table(&fixture_table());
    // Bad version.
    let mut bad = bytes.clone();
    bad[0] = 99;
    assert!(
        decode_table(&bad)
            .unwrap_err()
            .to_string()
            .contains("format version")
    );
    // Wrong kind.
    let mut bad = bytes.clone();
    bad[1] = 2;
    assert!(decode_table(&bad).is_err());
    // Trailing garbage.
    let mut bad = bytes.clone();
    bad.extend_from_slice(&[0xff, 0xff]);
    assert!(decode_table(&bad).is_err(), "trailing bytes must error");
    // Empty input.
    assert!(decode_table(&[]).is_err());
    assert!(decode_table(&[1]).is_err());
}

#[test]
fn unknown_field_and_type_tags_are_rejected() {
    let bytes = encode_table(&fixture_table());
    // Append a TLV field with an unknown tag (99) inside the body.
    let mut bad = bytes.clone();
    bad.extend_from_slice(&[99, 0, 0, 0, 1, 0]);
    let error = decode_table(&bad).unwrap_err();
    assert!(
        error.to_string().contains("unknown field tag 99"),
        "unknown fields must be rejected, got: {error}"
    );
}

#[test]
fn invalid_table_id_is_rejected_on_decode() {
    let mut table = fixture_table();
    table.id = 0;
    let bytes = encode_table(&table);
    assert!(
        decode_table(&bytes).is_err(),
        "table id zero must fail reopen validation"
    );
    table.id = trixdb_sql::catalog::MAX_TABLE_ID + 1;
    let bytes = encode_table(&table);
    assert!(
        decode_table(&bytes).is_err(),
        "table id above the constrained space must fail reopen validation"
    );
}

#[test]
fn out_of_range_slots_are_rejected_on_decode() {
    let mut table = fixture_table();
    table.primary_key = vec![99];
    let bytes = encode_table(&table);
    assert!(
        decode_table(&bytes).is_err(),
        "pk slot outside columns must error"
    );

    let mut table = fixture_table();
    table.indexes[0].columns[0].column_idx = 99;
    let bytes = encode_table(&table);
    assert!(
        decode_table(&bytes).is_err(),
        "index slot outside columns must error"
    );
}

/// Every temporal type tag, with its precisions, survives the catalog codec.
#[test]
fn temporal_column_types_round_trip() {
    let types = [
        DataType::Timestamp { precision: 0 },
        DataType::Timestamp { precision: 9 },
        DataType::TimestampTz { precision: 3 },
        DataType::Time { precision: 6 },
        DataType::IntervalYm { precision: 4 },
        DataType::IntervalDs {
            day_precision: 9,
            fraction_precision: 2,
        },
    ];
    let engine = trixdb_sql::Engine::in_memory().unwrap();
    let mut session = engine.session(trixdb_sql::SessionConfig::oracle());
    session
        .execute("CREATE TABLE seed (id INTEGER PRIMARY KEY)", &[])
        .unwrap();
    let mut table = engine.catalog().table("DEFAULT", "SEED").unwrap().as_ref().clone();
    for (ordinal, data_type) in types.iter().enumerate() {
        table
            .columns
            .push(ColumnDef::visible(format!("C{ordinal}"), data_type.clone(), true));
    }
    let decoded = decode_table(&encode_table(&table)).unwrap();
    assert_eq!(decoded.columns, table.columns);
}
