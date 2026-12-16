#![cfg(feature = "tns")]
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "support/facade.rs"]
mod facade;

fn probe_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/dotnet_odp")
}

fn spawn_dotnet(args: &[String]) -> Result<Child, String> {
    Command::new("dotnet")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("dotnet could not start: {error}"))
}

fn wait_with_timeout(mut child: Child, timeout: Duration) -> Result<std::process::Output, String> {
    let start = Instant::now();
    loop {
        if let Some(_status) = child
            .try_wait()
            .map_err(|error| format!("could not poll dotnet process: {error}"))?
        {
            return child
                .wait_with_output()
                .map_err(|error| format!("could not collect dotnet output: {error}"));
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("dotnet process timed out after {timeout:?}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn run_dotnet(args: &[String], timeout: Duration) -> Result<std::process::Output, String> {
    let child = spawn_dotnet(args)?;
    wait_with_timeout(child, timeout)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dotnet_odp_managed_connects_and_executes_over_tns() {
    if run_dotnet(&["--version".to_string()], Duration::from_secs(5)).is_err() {
        eprintln!("skipping ODP.NET probe: dotnet SDK/runtime is unavailable");
        return;
    }

    let project = probe_dir().join("odpprobe.csproj");
    let restore = run_dotnet(
        &[
            "restore".to_string(),
            project.to_string_lossy().into_owned(),
        ],
        Duration::from_secs(60),
    );
    match restore {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            eprintln!(
                "skipping ODP.NET probe: dependency restore failed outside the database test path\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        Err(error) => {
            eprintln!("skipping ODP.NET probe: {error}");
            return;
        }
    }

    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();
    let output = run_dotnet(
        &[
            "run".to_string(),
            "--no-restore".to_string(),
            "--project".to_string(),
            project.to_string_lossy().into_owned(),
            "--".to_string(),
            port.to_string(),
            facade::accounts::DEVELOPER.to_string(),
            facade::accounts::DEVELOPER_PASSWORD.to_string(),
        ],
        Duration::from_secs(45),
    )
    .expect("dotnet process could not be supervised");

    if !output.status.success() {
        listener.stop().await;
        panic!(
            "ODP.NET probe failed with {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("CONNECTED"), "unexpected output: {stdout}");
    assert!(
        stdout.contains("SELECT_ONE=1"),
        "unexpected output: {stdout}"
    );
    assert!(stdout.contains("INSERTED=1"), "unexpected output: {stdout}");
    assert!(
        stdout.contains("NAME=dotnet"),
        "unexpected output: {stdout}"
    );
    assert!(stdout.contains("ODP_OK"), "unexpected output: {stdout}");
    listener.stop().await;
}
