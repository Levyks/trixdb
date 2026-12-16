#![cfg(feature = "tns")]
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "support/facade.rs"]
mod facade;

const OJDBC_VERSION: &str = "23.5.0.24.07";
const OJDBC_URL: &str = "https://repo1.maven.org/maven2/com/oracle/database/jdbc/ojdbc11/23.5.0.24.07/ojdbc11-23.5.0.24.07.jar";

fn target_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
}

fn wait_with_timeout(mut child: Child, timeout: Duration) -> Result<std::process::Output, String> {
    let start = Instant::now();
    loop {
        if child
            .try_wait()
            .map_err(|error| format!("could not poll child process: {error}"))?
            .is_some()
        {
            return child
                .wait_with_output()
                .map_err(|error| format!("could not collect child output: {error}"));
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("child process timed out after {timeout:?}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn run_command(
    program: &std::path::Path,
    args: &[String],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{} could not start: {error}", program.display()))?;
    wait_with_timeout(child, timeout)
}

fn java_tool(tool: &str) -> Option<PathBuf> {
    let executable = if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_string()
    };
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let candidate = PathBuf::from(home).join("bin").join(&executable);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let path_tool = PathBuf::from(tool);
    let probe = run_command(
        &path_tool,
        &["-version".to_string()],
        Duration::from_secs(5),
    );
    (probe.is_ok_and(|output| output.status.success())).then_some(path_tool)
}

fn ensure_ojdbc_jar() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("TRIXDB_OJDBC_JAR") {
        let jar = PathBuf::from(path);
        return if jar.is_file() {
            Ok(jar)
        } else {
            Err("TRIXDB_OJDBC_JAR does not name a file".into())
        };
    }
    let dir = target_dir();
    std::fs::create_dir_all(&dir).map_err(|error| format!("cannot create target dir: {error}"))?;
    let jar = dir.join(format!("ojdbc11-{OJDBC_VERSION}.jar"));
    if jar.is_file() {
        return Ok(jar);
    }
    let temporary = dir.join(format!("ojdbc11-{OJDBC_VERSION}.jar.download"));
    let output = run_command(
        &PathBuf::from("curl"),
        &[
            "--fail".to_string(),
            "--silent".to_string(),
            "--show-error".to_string(),
            "--location".to_string(),
            "--max-time".to_string(),
            "60".to_string(),
            "--output".to_string(),
            temporary.to_string_lossy().into_owned(),
            OJDBC_URL.to_string(),
        ],
        Duration::from_secs(75),
    )?;
    if !output.status.success() {
        return Err(format!(
            "pinned ojdbc11 download failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let length = std::fs::metadata(&temporary)
        .map_err(|error| format!("cannot stat downloaded JDBC driver: {error}"))?
        .len();
    if length < 1_000_000 {
        return Err("downloaded JDBC driver is implausibly small".into());
    }
    std::fs::rename(&temporary, &jar)
        .map_err(|error| format!("cannot install downloaded JDBC driver: {error}"))?;
    Ok(jar)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jdbc_thin_connects_and_executes_over_tns() {
    let Some(javac) = java_tool("javac") else {
        eprintln!("skipping JDBC probe: javac is unavailable");
        return;
    };
    let Some(java) = java_tool("java") else {
        eprintln!("skipping JDBC probe: java is unavailable");
        return;
    };
    let jar = match ensure_ojdbc_jar() {
        Ok(jar) => jar,
        Err(error) => {
            eprintln!("skipping JDBC probe: {error}");
            return;
        }
    };

    let classes = target_dir().join("jdbc-probe-classes");
    if classes.exists() {
        std::fs::remove_dir_all(&classes).unwrap();
    }
    std::fs::create_dir_all(&classes).unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/java_jdbc/JdbcProbe.java")
        .to_string_lossy()
        .into_owned();
    let compile = run_command(
        &javac,
        &[
            "-cp".to_string(),
            jar.to_string_lossy().into_owned(),
            "-d".to_string(),
            classes.to_string_lossy().into_owned(),
            source,
        ],
        Duration::from_secs(30),
    )
    .expect("javac could not be supervised");
    assert!(
        compile.status.success(),
        "javac failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let separator = if cfg!(windows) { ";" } else { ":" };
    let classpath = format!(
        "{}{}{}",
        jar.to_string_lossy(),
        separator,
        classes.to_string_lossy()
    );
    let output = run_command(
        &java,
        &[
            "-cp".to_string(),
            classpath,
            "JdbcProbe".to_string(),
            port.to_string(),
            facade::accounts::DEVELOPER.to_string(),
            facade::accounts::DEVELOPER_PASSWORD.to_string(),
        ],
        Duration::from_secs(35),
    )
    .expect("java probe could not be supervised");

    if !output.status.success() {
        listener.stop().await;
        panic!(
            "JDBC probe failed with {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("JDBC_OK"), "unexpected output: {stdout}");
    listener.stop().await;
}
