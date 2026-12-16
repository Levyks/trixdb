//! Consumer proving clean build-script generation into `$OUT_DIR`.

pub const MANIFEST: &str =
    include_str!(concat!(env!("OUT_DIR"), "/trixdb/migrations/manifest.json"));
pub const INIT_SQL: &str = include_str!(concat!(
    env!("OUT_DIR"),
    "/trixdb/migrations/migrations/V001__create_orders.sql"
));
pub const INDEX_SQL: &str = include_str!(concat!(
    env!("OUT_DIR"),
    "/trixdb/migrations/migrations/V002__add_orders_index.sql"
));
pub const SEED_SQL: &str = include_str!(concat!(
    env!("OUT_DIR"),
    "/trixdb/migrations/seeds/orders_seed.sql"
));
pub const EXTRA_SEED_SQL: &str = include_str!(concat!(
    env!("OUT_DIR"),
    "/trixdb/migrations/seeds/extra_seed.sql"
));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_script_staged_canonical_manifest_and_ordered_files() {
        assert!(MANIFEST.starts_with("{\n  \"schema\": \"trixdb-migrations-manifest\""));
        assert!(MANIFEST.ends_with("}\n"));
        assert_eq!(
            MANIFEST.matches("\"path\": \"migrations/").count(),
            2,
            "two migrations staged"
        );
        assert!(MANIFEST.contains("\"path\": \"migrations/V001__create_orders.sql\""));
        assert!(MANIFEST.contains("\"path\": \"migrations/V002__add_orders_index.sql\""));
        assert!(MANIFEST.contains("\"path\": \"seeds/extra_seed.sql\""));
        assert!(MANIFEST.contains("\"path\": \"seeds/orders_seed.sql\""));
        assert!(MANIFEST.contains("\"dialect\": \"oracle\""));
        assert!(MANIFEST.contains("\"key\": \"app.name\""));
        assert!(MANIFEST.contains("\"value\": \"orders-consumer\""));
        assert!(INIT_SQL.contains("CREATE TABLE orders"));
        assert!(INDEX_SQL.contains("CREATE INDEX orders_customer_idx"));
        assert!(SEED_SQL.contains("fixture-alice"));
        assert!(EXTRA_SEED_SQL.contains("fixture-carol"));

        let manifest = trixdb_migrations::parse_manifest_bytes(MANIFEST.as_bytes())
            .expect("published manifest is canonical and self-validates");
        assert_eq!(manifest.migrations.len(), 2);
        assert_eq!(manifest.seeds.len(), 2);
    }
}
