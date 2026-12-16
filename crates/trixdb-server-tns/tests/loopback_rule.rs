//! One loopback rule: `trixdb-sql` cannot depend on `tnswire`, so the two
//! implementations (`trixdb_sql::is_literal_loopback`, used by the
//! listener policy, and `tnswire::credentials::is_literal_loopback`, used by
//! the wire server's own development-credential guard) are run over the same
//! address table here and must agree with each other and the expectation.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::net::{IpAddr, SocketAddr};

use trixdb_sql::{ListenerAuth, validate_listener_bind};

#[test]
fn both_loopback_functions_agree_on_one_address_table() {
    let development = ListenerAuth::development_loopback("dev-pw").unwrap();
    for (ip, loopback) in [
        ("127.0.0.1", true),
        ("127.0.0.2", true),
        ("127.255.255.254", true),
        ("::1", true),
        ("0.0.0.0", false),
        ("::", false),
        ("::ffff:127.0.0.1", false),
        ("::ffff:0.0.0.0", false),
        ("::ffff:10.0.0.5", false),
        ("10.0.0.5", false),
        ("192.168.100.26", false),
        ("2001:db8::1", false),
        ("::2", false),
    ] {
        let ip: IpAddr = ip.parse().unwrap();
        assert_eq!(trixdb_sql::is_literal_loopback(ip), loopback, "sql {ip}");
        assert_eq!(
            tnswire::credentials::is_literal_loopback(ip),
            loopback,
            "wire {ip}"
        );
        let addr = SocketAddr::new(ip, 1521);
        assert_eq!(
            validate_listener_bind(addr, &development).is_ok(),
            loopback,
            "policy {ip}"
        );
    }
}
