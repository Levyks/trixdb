#!/usr/bin/env bash
set -euo pipefail

# B8 external-consumer qualification for Linux/macOS hosts.
# Assumes `bindings/java` was packaged (mvn package -DskipTests) and the native
# JNI library was generated for the host with `boltffi pack java --deny-skipped`.
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
java_root="$(cd "$script_dir/.." && pwd)"
java_bin="${JAVA_HOME:+${JAVA_HOME}/bin/}java"
javac_bin="${JAVA_HOME:+${JAVA_HOME}/bin/}javac"
native_jar="$java_root/trixdb-native/target/trixdb-native-0.1.0-SNAPSHOT.jar"
jdbc_jar="$java_root/trixdb-jdbc/target/trixdb-jdbc-0.1.0-SNAPSHOT.jar"
app_jar="$java_root/trixdb-qualification-app/target/trixdb-qualification-app-0.1.0-SNAPSHOT.jar"

for jar in "$native_jar" "$jdbc_jar" "$app_jar"; do
    if [[ ! -f "$jar" ]]; then
        echo "missing packaged jar: $jar (run mvn package -DskipTests)" >&2
        exit 2
    fi
done

work="$(mktemp -d "${TMPDIR:-/tmp}/trixdb-b8-XXXXXX")"
trap 'rm -rf "$work"' EXIT
url="jdbc:trixdb:file:${work}/store?dialect=mysql"

for run in 1 2; do
    set +e
    output="$("$java_bin" -jar "$app_jar" "--spring.datasource.url=$url" 2>&1)"
    code=$?
    set -e
    echo "packaged-spring-boot run=$run exit=$code"
    if [[ $code -ne 0 ]] || ! grep -q "qualification-app=ok rows=3" <<<"$output"; then
        echo "$output"
        echo "packaged Spring Boot application run $run failed" >&2
        exit 1
    fi
    if grep -q "marked as broken" <<<"$output"; then
        echo "packaged Spring Boot application evicted a pooled connection" >&2
        exit 1
    fi
done
echo "packaged-spring-boot-file-reopen=ok (2 independent JVM launches, migrated+persisted rows=3)"

cat > "$work/JdbcConsumer.java" <<'EOF'
import java.sql.*;
public final class JdbcConsumer {
    public static void main(String[] args) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:trixdb:mem:external?dialect=mysql&keepAlive=true")) {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE external_probe(id BIGINT PRIMARY KEY, label VARCHAR(32))");
                s.executeUpdate("INSERT INTO external_probe VALUES (1, 'ok')");
            }
            try (PreparedStatement ps = c.prepareStatement("SELECT label FROM external_probe WHERE id = ?")) {
                ps.setLong(1, 1);
                try (ResultSet rs = ps.executeQuery()) {
                    if (!rs.next() || !"ok".equals(rs.getString(1))) throw new IllegalStateException("bad result");
                }
            }
        }
        System.out.println("external-jdbc=ok");
    }
}
EOF
"$javac_bin" -cp "$native_jar:$jdbc_jar" -d "$work" "$work/JdbcConsumer.java"
output="$("$java_bin" -cp "$work:$native_jar:$jdbc_jar" JdbcConsumer 2>&1)"
echo "$output"
if ! grep -q "external-jdbc=ok" <<<"$output"; then
    echo "external JDBC jar consumer failed" >&2
    exit 1
fi
echo "external-jdbc-jar=ok"
