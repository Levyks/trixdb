//! A listener opened with `strict_vendor` serves the vendor's language alone,
//! next to one over the same database that has TrixDB's extensions.
#![cfg(all(feature = "tns", feature = "mysql"))]

use mysql_async::prelude::*;
use trixdb::{Database, ListenerAuth, MysqlOptions, TnsOptions};

const PASSWORD: &str = "dev-pw";

fn auth() -> ListenerAuth {
    ListenerAuth::development_loopback(PASSWORD).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listeners_choose_the_vendor_language_independently() {
    let db = Database::in_memory().unwrap();
    for strict_vendor in [false, true, false] {
        let mysql = db
            .serve_mysql_with_options(
                "127.0.0.1:0",
                MysqlOptions {
                    auth: auth(),
                    strict_vendor,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let options = mysql_async::OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(mysql.local_addr().port())
            .user(Some("dev"))
            .pass(Some(PASSWORD));
        let mut client = mysql_async::Conn::new(options).await.unwrap();
        // Text and prepared protocol; MySQL's own generator always works.
        let text: Result<Option<Vec<u8>>, _> = client.query_first("SELECT UUID_V7()").await;
        assert_eq!(text.is_err(), strict_vendor, "mysql text: {text:?}");
        let prepared: Result<Option<Vec<u8>>, _> = client
            .exec_first("SELECT UUID_V4() FROM dual WHERE 1 = ?", (1,))
            .await;
        assert_eq!(
            prepared.is_err(),
            strict_vendor,
            "mysql prepared: {prepared:?}"
        );
        let own: Option<String> = client.query_first("SELECT UUID()").await.unwrap();
        assert_eq!(own.unwrap().len(), 36);
        client.disconnect().await.unwrap();
        mysql.stop().await;

        let tns = db
            .serve_tns_with_options(
                "127.0.0.1:0",
                TnsOptions {
                    auth: auth(),
                    strict_vendor,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let client = oracle_rs::Connection::connect_with_config(oracle_rs::Config::new(
            "127.0.0.1",
            tns.local_addr().port(),
            "TRIXDB",
            "dev",
            PASSWORD,
        ))
        .await
        .unwrap();
        let extension = client
            .query("SELECT RAWTOHEX(SYS_GUID()), UUID_V4() FROM dual", &[])
            .await;
        assert_eq!(extension.is_err(), strict_vendor, "oracle");
        client
            .query("SELECT SYS_GUID() FROM dual", &[])
            .await
            .unwrap();
        client.close().await.unwrap();
        tns.stop().await;
    }
}
