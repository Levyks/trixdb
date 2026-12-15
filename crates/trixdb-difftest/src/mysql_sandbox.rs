//! Owned, disposable MySQL/MariaDB reference instances.
//!
//! The differential runner may reset databases only on a server that *this
//! process* created, labelled and inspected. Nothing here accepts an address,
//! a container name or a credential from the caller; every administrative
//! statement is a constant selected from [`AdminOp`], never built from a name
//! the server returned.
//!
//! All container and server access goes through [`Backend`] so the ownership
//! rules are tested offline with a recording fake (see the tests below).

use std::fmt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, OptsBuilder};

/// Images the harness knows how to launch. No pulls: the image must already
/// exist locally, and the list is explicit (no tags such as `latest`).
pub const SUPPORTED_IMAGES: &[&str] = &["mariadb:11.8", "mariadb:11.8.9", "mariadb:12.3", "mysql:8.4"];

const LABEL_KEY: &str = "trixdb.difftest.run";
const SYSTEM_DATABASES: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];
pub const RUNNER_USER: &str = "difftest";
const CONTAINER_PORT: u16 = 3306;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Product {
    MariaDb,
    MySql,
}

/// A supported local image, validated against [`SUPPORTED_IMAGES`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Image {
    reference: &'static str,
    product: Product,
}

impl Image {
    pub fn parse(text: &str) -> Result<Self, String> {
        SUPPORTED_IMAGES
            .iter()
            .find(|known| **known == text)
            .map(|known| Self {
                reference: known,
                product: if known.starts_with("mariadb:") { Product::MariaDb } else { Product::MySql },
            })
            .ok_or_else(|| {
                format!(
                    "unsupported reference image `{text}`; supported (must already exist locally, \
                     nothing is pulled): {}",
                    SUPPORTED_IMAGES.join(", ")
                )
            })
    }
    pub fn reference(&self) -> &'static str {
        self.reference
    }
    /// The comparison target name this reference reports as.
    pub fn target_name(&self) -> &'static str {
        match self.product {
            Product::MariaDb => "mariadb",
            Product::MySql => "mysql-reference",
        }
    }
}

/// A generated hex secret. Never printed; `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Secret {
    pub fn generate() -> Result<Self, String> {
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).map_err(|e| format!("no entropy source: {e}"))?;
        Ok(Self(hex_of(&bytes)))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An unpredictable per-invocation token carried by the container label.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RunNonce(String);

impl RunNonce {
    pub fn generate() -> Result<Self, String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| format!("no entropy source: {e}"))?;
        Ok(Self(hex_of(&bytes)))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The full 64-hex-digit identifier returned by a successful create.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ContainerId(String);

impl ContainerId {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(text.to_string()))
        } else {
            Err("container runtime did not return a full container ID".into())
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FixtureDb {
    Corpus,
    Extra,
}

impl FixtureDb {
    fn name(self) -> &'static str {
        match self {
            Self::Corpus => "corpus",
            Self::Extra => "extra",
        }
    }
}

/// The complete administrative vocabulary. Every statement is constant (or
/// holds a generated hex secret); no variant carries a server-returned name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AdminOp {
    Version,
    ListDatabases,
    CreateRunner(Secret),
    CreateFixture(FixtureDb),
    DropFixture(FixtureDb),
}

impl AdminOp {
    pub fn statements(&self) -> Vec<String> {
        match self {
            Self::Version => vec!["SELECT VERSION()".into()],
            Self::ListDatabases => vec!["SHOW DATABASES".into()],
            Self::CreateRunner(secret) => {
                assert!(secret.0.bytes().all(|b| b.is_ascii_hexdigit()), "secret is hex by construction");
                let mut sql = vec![format!(
                    "CREATE USER '{RUNNER_USER}'@'%' IDENTIFIED BY '{}'",
                    secret.expose()
                )];
                // Global rights, not fixture-only ones: with schema-limited
                // grants the server answers `USE no_such_db` with 1044 instead
                // of 1049 and hides other schemas, which changes the reference
                // semantics (observed in the first smoke). Safe because the
                // instance is owned, fresh and ephemeral; the case connection
                // still never holds the administrator credential.
                sql.push(format!("GRANT ALL PRIVILEGES ON *.* TO '{RUNNER_USER}'@'%'"));
                sql
            }
            Self::CreateFixture(db) => vec![format!("CREATE DATABASE `{}`", db.name())],
            Self::DropFixture(db) => vec![format!("DROP DATABASE IF EXISTS `{}`", db.name())],
        }
    }
}

pub struct CreateSpec<'a> {
    pub image: &'a Image,
    pub nonce: &'a RunNonce,
    pub root: &'a Secret,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Inspect {
    pub id: String,
    pub label: Option<String>,
    pub image: String,
    pub running: bool,
    /// Host bindings of the server port as `(host ip, port)`.
    pub bindings: Vec<(String, u16)>,
}

/// Everything the sandbox needs from the outside world.
#[async_trait]
pub trait Backend: Send {
    /// Refuse a runtime that is not the local daemon.
    fn require_local_runtime(&mut self) -> Result<(), String>;
    /// The image must exist locally; returns its image ID. No pull.
    fn local_image(&mut self, image: &Image) -> Result<String, String>;
    /// Create (not start) a fresh container; returns the new ID.
    fn create(&mut self, spec: &CreateSpec<'_>) -> Result<String, String>;
    fn start(&mut self, id: &ContainerId) -> Result<(), String>;
    fn inspect(&mut self, id: &ContainerId) -> Result<Inspect, String>;
    /// Force-remove exactly this container and its anonymous volumes.
    fn remove(&mut self, id: &ContainerId) -> Result<(), String>;
    /// Run the operations on one fresh root connection to `127.0.0.1:port`.
    /// Returns, per operation, the first column of every row.
    async fn admin(&mut self, port: u16, root: &Secret, ops: &[AdminOp]) -> Result<Vec<Vec<String>>, String>;
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub ready_within: Duration,
    pub poll: Duration,
}

impl Timing {
    pub const REAL: Self = Self { ready_within: Duration::from_secs(120), poll: Duration::from_millis(500) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lease {
    Held,
    Lost,
    Released,
}

/// A container this process created, labelled and inspected.
pub struct OwnedServer {
    backend: Box<dyn Backend>,
    image: Image,
    id: ContainerId,
    nonce: RunNonce,
    root: Secret,
    runner: Secret,
    port: u16,
    lease: Lease,
    corpus_created: bool,
    pub version: String,
    pub image_id: String,
}

impl fmt::Debug for OwnedServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedServer")
            .field("id", &self.id)
            .field("image", &self.image.reference)
            .field("port", &self.port)
            .field("lease", &self.lease)
            .finish_non_exhaustive()
    }
}

impl OwnedServer {
    /// Create, start, inspect and prepare a fresh instance. On any failure
    /// after the create the exact owned container is removed again, and both
    /// the failure and the cleanup outcome are reported.
    pub async fn launch(mut backend: Box<dyn Backend>, image: Image, timing: Timing) -> Result<Self, String> {
        backend.require_local_runtime()?;
        let image_id = backend.local_image(&image)?;
        let (root, runner, nonce) = (Secret::generate()?, Secret::generate()?, RunNonce::generate()?);
        let raw = backend.create(&CreateSpec { image: &image, nonce: &nonce, root: &root })?;
        let id = ContainerId::parse(&raw).map_err(|e| format!("{e}; a container may have been created"))?;
        // Immediately visible in run evidence: a kill can bypass destructors.
        eprintln!("difftest: owned reference container {}", id.as_str());
        let mut server = Self {
            backend,
            image,
            id,
            nonce,
            root,
            runner,
            port: 0,
            lease: Lease::Held,
            corpus_created: false,
            version: String::new(),
            image_id,
        };
        match server.prepare(timing).await {
            Ok(()) => Ok(server),
            Err(failure) => {
                let failure = server.redact(&failure);
                match server.cleanup() {
                    Ok(()) => Err(format!("{failure} (the owned container was removed)")),
                    Err(cleanup) => Err(format!("{failure}; cleanup failed: {cleanup}")),
                }
            }
        }
    }

    async fn prepare(&mut self, timing: Timing) -> Result<(), String> {
        self.backend.start(&self.id)?;
        self.port = self.verify_owned()?;
        self.await_ready(timing).await?;
        let ops = [AdminOp::ListDatabases];
        let listed = self.admin(&ops).await?;
        let extra: Vec<&String> = listed[0].iter().filter(|n| !SYSTEM_DATABASES.contains(&n.as_str())).collect();
        if !extra.is_empty() {
            return Err(format!(
                "a fresh instance already holds {} user database(s); refusing to continue",
                extra.len()
            ));
        }
        let ops = [AdminOp::CreateRunner(self.runner.clone())];
        self.admin(&ops).await?;
        Ok(())
    }

    async fn await_ready(&mut self, timing: Timing) -> Result<(), String> {
        let started = Instant::now();
        let mut last: String;
        loop {
            match self.backend.admin(self.port, &self.root, &[AdminOp::Version]).await {
                Ok(rows) => {
                    let version = rows.first().and_then(|r| r.first()).cloned().unwrap_or_default();
                    let maria = version.to_ascii_lowercase().contains("mariadb");
                    return match (self.image.product, maria) {
                        (Product::MariaDb, true) | (Product::MySql, false) if !version.is_empty() => {
                            self.version = version;
                            Ok(())
                        }
                        _ => Err(format!(
                            "server reports `{version}`, not the product of image {}",
                            self.image.reference
                        )),
                    };
                }
                Err(e) => last = e,
            }
            if started.elapsed() >= timing.ready_within {
                return Err(format!("not ready within {:?}: {}", timing.ready_within, self.redact(&last)));
            }
            tokio::time::sleep(timing.poll).await;
        }
    }

    /// Re-inspect the exact container and confirm it is still ours, running
    /// and bound only to the loopback port first observed. Any doubt marks the
    /// lease lost: no administrative action is possible afterwards.
    fn verify_owned(&mut self) -> Result<u16, String> {
        let outcome = self.check_ownership();
        if outcome.is_err() && self.lease == Lease::Held {
            self.lease = Lease::Lost;
        }
        outcome
    }

    fn check_ownership(&mut self) -> Result<u16, String> {
        if self.lease != Lease::Held {
            return Err(format!("ownership of container {} is lost or released", self.id.as_str()));
        }
        let info = self.backend.inspect(&self.id).map_err(|e| format!("cannot confirm ownership: {e}"))?;
        if info.id != self.id.0 {
            return Err("inspected container ID differs from the created ID".into());
        }
        if info.label.as_deref() != Some(self.nonce.as_str()) {
            return Err("container run label does not match this invocation".into());
        }
        if info.image != self.image.reference {
            return Err("container image differs from the requested image".into());
        }
        if !info.running {
            return Err("container is not running".into());
        }
        let [(ip, port)] = info.bindings.as_slice() else {
            return Err("container must expose exactly one host port binding".into());
        };
        if ip != "127.0.0.1" {
            return Err(format!("container port is bound to `{ip}`, not loopback"));
        }
        if self.port != 0 && *port != self.port {
            return Err("container port changed since first inspection".into());
        }
        Ok(*port)
    }

    async fn admin(&mut self, ops: &[AdminOp]) -> Result<Vec<Vec<String>>, String> {
        match self.backend.admin(self.port, &self.root, ops).await {
            Ok(rows) => Ok(rows),
            Err(e) => {
                // Uncertain result: no further administrative actions.
                self.lease = Lease::Lost;
                Err(self.redact(&e))
            }
        }
    }

    /// Prepare a clean `corpus` (and clear `extra`) for one case. Revalidates
    /// ownership first and returns the freshly inspected loopback port.
    pub async fn reset_case_state(&mut self) -> Result<u16, String> {
        let port = self.verify_owned()?;
        let mut ops = Vec::new();
        if self.corpus_created {
            ops.push(AdminOp::DropFixture(FixtureDb::Corpus));
        }
        ops.push(AdminOp::CreateFixture(FixtureDb::Corpus));
        ops.push(AdminOp::DropFixture(FixtureDb::Extra));
        self.admin(&ops).await?;
        self.corpus_created = true;
        Ok(port)
    }

    pub fn runner_password(&self) -> &Secret {
        &self.runner
    }

    pub fn id(&self) -> &ContainerId {
        &self.id
    }

    pub fn redact(&self, text: &str) -> String {
        text.replace(self.root.expose(), "<redacted>").replace(self.runner.expose(), "<redacted>")
    }

    /// Remove exactly the container this process created, only after
    /// re-reading its ID and run label. Uncertainty stops and reports the ID.
    pub fn cleanup(&mut self) -> Result<(), String> {
        if self.lease == Lease::Released {
            return Ok(());
        }
        let info = self.backend.inspect(&self.id).map_err(|e| {
            format!("ownership of container {} not confirmed, left in place: {}", self.id.as_str(), self.redact(&e))
        })?;
        if info.id != self.id.0 || info.label.as_deref() != Some(self.nonce.as_str()) {
            return Err(format!(
                "container {} no longer matches this run's label, left in place",
                self.id.as_str()
            ));
        }
        self.backend
            .remove(&self.id)
            .map_err(|e| format!("removing container {} failed: {}", self.id.as_str(), self.redact(&e)))?;
        self.lease = Lease::Released;
        Ok(())
    }
}

impl Drop for OwnedServer {
    fn drop(&mut self) {
        if self.lease != Lease::Released
            && let Err(e) = self.cleanup()
        {
            eprintln!("difftest: cleanup on drop failed: {e}");
        }
    }
}

/// Shared handle: the comparison target uses the server, `main` cleans up
/// through this handle whether the run passed, mismatched or failed early.
#[derive(Clone)]
pub struct Lessee {
    pub server: Arc<tokio::sync::Mutex<OwnedServer>>,
    pub connections: Arc<AtomicUsize>,
}

impl Lessee {
    pub async fn cleanup(&self) -> Result<(), String> {
        let mut server = self.server.lock().await;
        let result = server.cleanup();
        eprintln!(
            "difftest: reference {} image {} ({}) container {} connections {} cleanup {}",
            server.version,
            server.image.reference,
            server.image_id,
            server.id().as_str(),
            self.connections.load(Ordering::Relaxed),
            if result.is_ok() { "removed" } else { "FAILED" },
        );
        result
    }
}

/// Fold a cleanup failure into the run result without hiding either.
pub fn combine(run: Result<bool, String>, cleanup: Result<(), String>) -> Result<bool, String> {
    match (run, cleanup) {
        (run, Ok(())) => run,
        (Ok(ok), Err(c)) => Err(format!(
            "cleanup failed after {}: {c}",
            if ok { "a clean comparison" } else { "reported mismatches (see above)" }
        )),
        (Err(r), Err(c)) => Err(format!("{r}; additionally cleanup failed: {c}")),
    }
}

// ---------------------------------------------------------------------------
// Real backend: the local container runtime, argument vectors only.
// ---------------------------------------------------------------------------

pub struct DockerBackend;

const DOCKER_TIMEOUT: Duration = Duration::from_secs(60);

fn docker(args: &[&str], env: &[(&str, &str)], timeout: Duration) -> Result<String, String> {
    let mut command = Command::new("docker");
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|e| format!("cannot run docker: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(_) => break,
            None if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("docker {} timed out", args.first().unwrap_or(&"")));
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!(
            "docker {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[async_trait]
impl Backend for DockerBackend {
    fn require_local_runtime(&mut self) -> Result<(), String> {
        let host = match std::env::var("DOCKER_HOST") {
            Ok(host) if !host.is_empty() => host,
            _ => docker(
                &["context", "inspect", "--format", "{{(index .Endpoints \"docker\").Host}}"],
                &[],
                DOCKER_TIMEOUT,
            )?,
        };
        if host.starts_with("npipe://") || host.starts_with("unix://") {
            Ok(())
        } else {
            Err(format!("container runtime endpoint `{host}` is not a local socket or pipe"))
        }
    }

    fn local_image(&mut self, image: &Image) -> Result<String, String> {
        docker(&["image", "inspect", "--format", "{{.Id}}", image.reference], &[], DOCKER_TIMEOUT)
            .map_err(|e| format!("image {} is not available locally (no pull is attempted): {e}", image.reference))
    }

    fn create(&mut self, spec: &CreateSpec<'_>) -> Result<String, String> {
        let label = format!("{LABEL_KEY}={}", spec.nonce.as_str());
        let port = format!("127.0.0.1::{CONTAINER_PORT}");
        // The secret travels in the child's environment, never on a command line.
        docker(
            &[
                "create",
                "--pull",
                "never",
                "--label",
                "trixdb.difftest=1",
                "--label",
                &label,
                "-p",
                &port,
                "--tmpfs",
                "/var/lib/mysql",
                "-e",
                "MARIADB_ROOT_PASSWORD",
                "-e",
                "MYSQL_ROOT_PASSWORD",
                "-e",
                "MARIADB_ROOT_HOST=%",
                "-e",
                "MYSQL_ROOT_HOST=%",
                spec.image.reference,
            ],
            &[("MARIADB_ROOT_PASSWORD", spec.root.expose()), ("MYSQL_ROOT_PASSWORD", spec.root.expose())],
            DOCKER_TIMEOUT,
        )
    }

    fn start(&mut self, id: &ContainerId) -> Result<(), String> {
        docker(&["start", id.as_str()], &[], DOCKER_TIMEOUT).map(|_| ())
    }

    fn inspect(&mut self, id: &ContainerId) -> Result<Inspect, String> {
        let format = format!(
            "{{{{.Id}}}}|{{{{index .Config.Labels \"{LABEL_KEY}\"}}}}|{{{{.State.Running}}}}|{{{{.Config.Image}}}}|\
             {{{{range index .NetworkSettings.Ports \"{CONTAINER_PORT}/tcp\"}}}}{{{{.HostIp}}}}:{{{{.HostPort}}}};{{{{end}}}}"
        );
        let text = docker(&["inspect", "--type", "container", "--format", &format, id.as_str()], &[], DOCKER_TIMEOUT)?;
        let fields: Vec<&str> = text.split('|').collect();
        let [found, label, running, image, bindings] = fields.as_slice() else {
            return Err("unexpected inspect output".into());
        };
        let bindings = bindings
            .split(';')
            .filter(|b| !b.is_empty())
            .map(|b| {
                let (ip, port) = b.rsplit_once(':').ok_or("bad port binding")?;
                Ok((ip.to_string(), port.parse::<u16>().map_err(|_| "bad port number")?))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Inspect {
            id: (*found).to_string(),
            label: (!label.is_empty() && *label != "<no value>").then(|| (*label).to_string()),
            image: (*image).to_string(),
            running: *running == "true",
            bindings,
        })
    }

    fn remove(&mut self, id: &ContainerId) -> Result<(), String> {
        docker(&["rm", "--force", "--volumes", id.as_str()], &[], DOCKER_TIMEOUT).map(|_| ())
    }

    async fn admin(&mut self, port: u16, root: &Secret, ops: &[AdminOp]) -> Result<Vec<Vec<String>>, String> {
        let options = OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(port)
            .user(Some("root"))
            .pass(Some(root.expose().to_string()));
        let step = Duration::from_secs(30);
        let mut conn = tokio::time::timeout(step, Conn::new(Opts::from(options)))
            .await
            .map_err(|_| "admin connect timeout".to_string())?
            .map_err(|e| format!("admin connect: {e}"))?;
        let mut results = Vec::new();
        for op in ops {
            let mut first_column = Vec::new();
            for sql in op.statements() {
                let rows: Vec<String> = tokio::time::timeout(step, conn.query(sql.as_str()))
                    .await
                    .map_err(|_| "admin statement timeout".to_string())?
                    .map_err(|e| format!("admin statement failed: {e}"))?;
                first_column.extend(rows);
            }
            results.push(first_column);
        }
        let _ = conn.disconnect().await;
        Ok(results)
    }
}

// ---------------------------------------------------------------------------
// Offline ownership tests with a recording fake.
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::sync::Mutex;

    pub const ID_A: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
    pub const ID_B: &str = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

    #[derive(Default)]
    pub struct Script {
        pub transcript: Vec<String>,
        pub admin_ops: Vec<AdminOp>,
        pub nonce: Option<String>,
        pub root: Option<Secret>,
        pub id: String,
        pub port: u16,
        pub databases: Vec<String>,
        pub version: String,
        pub removed: Vec<String>,
        pub fail: Vec<&'static str>,
        pub inspect_label: Option<Option<String>>,
        pub inspect_id: Option<String>,
        pub inspect_port: Option<u16>,
        pub inspect_ip: Option<String>,
        pub inspect_running: bool,
        pub inspect_fails_after: Option<usize>,
        pub inspects: usize,
        pub secret_in_error: bool,
    }

    #[derive(Clone)]
    pub struct Fake(pub Arc<Mutex<Script>>);

    impl Fake {
        pub fn new(id: &str, port: u16) -> Self {
            Self(Arc::new(Mutex::new(Script {
                id: id.into(),
                port,
                version: "11.8.9-MariaDB-ubu2404".into(),
                inspect_running: true,
                ..Script::default()
            })))
        }
        pub fn with<R>(&self, f: impl FnOnce(&mut Script) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }
        pub fn ops(&self) -> Vec<AdminOp> {
            self.with(|s| s.admin_ops.clone())
        }
    }

    fn maybe(script: &mut Script, point: &'static str) -> Result<(), String> {
        script.transcript.push(point.into());
        if script.fail.contains(&point) { Err(format!("injected {point} failure")) } else { Ok(()) }
    }

    #[async_trait]
    impl Backend for Fake {
        fn require_local_runtime(&mut self) -> Result<(), String> {
            self.with(|s| maybe(s, "runtime"))
        }
        fn local_image(&mut self, _: &Image) -> Result<String, String> {
            self.with(|s| maybe(s, "image").map(|()| "sha256:fake".into()))
        }
        fn create(&mut self, spec: &CreateSpec<'_>) -> Result<String, String> {
            self.with(|s| {
                maybe(s, "create")?;
                s.nonce = Some(spec.nonce.as_str().into());
                s.root = Some(spec.root.clone());
                Ok(s.id.clone())
            })
        }
        fn start(&mut self, _: &ContainerId) -> Result<(), String> {
            self.with(|s| maybe(s, "start"))
        }
        fn inspect(&mut self, id: &ContainerId) -> Result<Inspect, String> {
            self.with(|s| {
                s.inspects += 1;
                if s.inspect_fails_after.is_some_and(|n| s.inspects > n) {
                    s.transcript.push("inspect-lost".into());
                    return Err("connection lost".into());
                }
                maybe(s, "inspect")?;
                Ok(Inspect {
                    id: s.inspect_id.clone().unwrap_or_else(|| id.as_str().into()),
                    label: s.inspect_label.clone().unwrap_or_else(|| s.nonce.clone()),
                    image: "mariadb:11.8".into(),
                    running: s.inspect_running,
                    bindings: vec![(
                        s.inspect_ip.clone().unwrap_or_else(|| "127.0.0.1".into()),
                        s.inspect_port.unwrap_or(s.port),
                    )],
                })
            })
        }
        fn remove(&mut self, id: &ContainerId) -> Result<(), String> {
            self.with(|s| {
                maybe(s, "remove")?;
                s.removed.push(id.as_str().into());
                Ok(())
            })
        }
        async fn admin(&mut self, _: u16, root: &Secret, ops: &[AdminOp]) -> Result<Vec<Vec<String>>, String> {
            self.with(|s| {
                assert_eq!(Some(root), s.root.as_ref(), "admin must use the generated root secret");
                let mut out = Vec::new();
                for op in ops {
                    s.admin_ops.push(op.clone());
                    let point = match op {
                        AdminOp::Version => "admin:version",
                        AdminOp::ListDatabases => "admin:list",
                        AdminOp::CreateRunner(_) => "admin:runner",
                        AdminOp::CreateFixture(_) => "admin:create",
                        AdminOp::DropFixture(_) => "admin:drop",
                    };
                    if s.fail.contains(&point) {
                        let secret = s.root.as_ref().map(|r| r.expose().to_string()).unwrap_or_default();
                        return Err(if s.secret_in_error {
                            format!("injected {point} failure for password {secret}")
                        } else {
                            format!("injected {point} failure")
                        });
                    }
                    out.push(match op {
                        AdminOp::Version => vec![s.version.clone()],
                        AdminOp::ListDatabases => {
                            let mut all: Vec<String> = SYSTEM_DATABASES.iter().map(|d| d.to_string()).collect();
                            all.extend(s.databases.clone());
                            all
                        }
                        _ => Vec::new(),
                    });
                }
                Ok(out)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;

    const TIMING: Timing = Timing { ready_within: Duration::from_millis(30), poll: Duration::from_millis(5) };

    fn image() -> Image {
        Image::parse("mariadb:11.8").unwrap()
    }

    async fn launched(fake: &Fake) -> OwnedServer {
        OwnedServer::launch(Box::new(fake.clone()), image(), TIMING).await.expect("launch")
    }

    /// The finite allowlist of administrative transcripts.
    fn allowed(op: &AdminOp) -> bool {
        matches!(
            op,
            AdminOp::Version
                | AdminOp::ListDatabases
                | AdminOp::CreateRunner(_)
                | AdminOp::CreateFixture(_)
                | AdminOp::DropFixture(_)
        )
    }

    #[test]
    fn statements_are_constant_and_never_name_server_objects() {
        let secret = Secret::generate().unwrap();
        let all = [
            AdminOp::Version,
            AdminOp::ListDatabases,
            AdminOp::CreateRunner(secret),
            AdminOp::CreateFixture(FixtureDb::Corpus),
            AdminOp::CreateFixture(FixtureDb::Extra),
            AdminOp::DropFixture(FixtureDb::Corpus),
            AdminOp::DropFixture(FixtureDb::Extra),
        ];
        for sql in all.iter().flat_map(AdminOp::statements) {
            let upper = sql.to_ascii_uppercase();
            assert!(!upper.contains("CUSTOMER") && !upper.contains("BACKUP"), "{sql}");
            if upper.starts_with("DROP") {
                assert!(sql == "DROP DATABASE IF EXISTS `corpus`" || sql == "DROP DATABASE IF EXISTS `extra`", "{sql}");
            }
        }
    }

    #[tokio::test]
    async fn catalog_strings_never_reach_sql() {
        let fake = Fake::new(ID_A, 40001);
        fake.with(|s| s.databases = vec!["customer".into(), "corpus_backup".into()]);
        let err = OwnedServer::launch(Box::new(fake.clone()), image(), TIMING).await.unwrap_err();
        assert!(err.contains("user database"), "{err}");
        // No drop and no create ran; the hostile names were only read.
        assert!(fake.ops().iter().all(|op| matches!(op, AdminOp::Version | AdminOp::ListDatabases)), "{:?}", fake.ops());
        // The pre-existing databases were never targeted and the owned box is gone.
        assert_eq!(fake.with(|s| s.removed.clone()), vec![ID_A.to_string()]);
    }

    #[tokio::test]
    async fn mixed_case_and_strange_catalog_names_abort_without_drop() {
        for name in ["Customer", "we`ird", "corpus", "extra", "a b;DROP DATABASE mysql"] {
            let fake = Fake::new(ID_A, 40001);
            fake.with(|s| s.databases = vec![name.into()]);
            assert!(OwnedServer::launch(Box::new(fake.clone()), image(), TIMING).await.is_err());
            assert!(fake.ops().iter().all(|op| !matches!(op, AdminOp::DropFixture(_) | AdminOp::CreateFixture(_))));
        }
    }

    #[tokio::test]
    async fn two_cases_use_identical_fixture_names_without_enumeration() {
        let fake = Fake::new(ID_A, 40001);
        let mut server = launched(&fake).await;
        let before = fake.ops().len();
        server.reset_case_state().await.unwrap();
        server.reset_case_state().await.unwrap();
        server.reset_case_state().await.unwrap(); // second group's first case
        let ops = fake.ops()[before..].to_vec();
        use AdminOp::*;
        use FixtureDb::*;
        assert_eq!(
            ops,
            vec![
                CreateFixture(Corpus), DropFixture(Extra),
                DropFixture(Corpus), CreateFixture(Corpus), DropFixture(Extra),
                DropFixture(Corpus), CreateFixture(Corpus), DropFixture(Extra),
            ]
        );
        assert!(!ops.iter().any(|op| matches!(op, ListDatabases)), "no enumeration after launch");
        assert!(fake.ops().iter().all(allowed));
        // Complete launch transcript: version probe, one listing, runner.
        assert!(matches!(&fake.ops()[..3], [Version, ListDatabases, CreateRunner(_)]));
    }

    #[tokio::test]
    async fn launch_requires_clean_instance_before_any_drop() {
        let fake = Fake::new(ID_A, 40001);
        fake.with(|s| s.databases = vec!["corpus".into()]);
        assert!(OwnedServer::launch(Box::new(fake.clone()), image(), TIMING).await.is_err());
        assert!(!fake.ops().iter().any(|op| matches!(op, AdminOp::DropFixture(_))));
    }

    #[tokio::test]
    async fn lost_ownership_blocks_every_destructive_action() {
        type Mutate = fn(&mut Script);
        let cases: [(&str, Mutate); 6] = [
            ("wrong label", |s| s.inspect_label = Some(Some("someone-else".into()))),
            ("no label", |s| s.inspect_label = Some(None)),
            ("changed id", |s| s.inspect_id = Some(ID_B.into())),
            ("port mismatch", |s| s.inspect_port = Some(40999)),
            ("not loopback", |s| s.inspect_ip = Some("0.0.0.0".into())),
            ("stopped", |s| s.inspect_running = false),
        ];
        for (label, mutate) in cases {
            let fake = Fake::new(ID_A, 40001);
            let mut server = launched(&fake).await;
            let ops_before = fake.ops().len();
            fake.with(mutate);
            let err = server.reset_case_state().await.unwrap_err();
            assert!(!err.is_empty(), "{label}");
            assert_eq!(fake.ops().len(), ops_before, "{label}: admin action after ownership loss");
            // A later reset stays refused even if the container looks right again.
            fake.with(|s| {
                s.inspect_label = None;
                s.inspect_id = None;
                s.inspect_port = None;
                s.inspect_ip = None;
                s.inspect_running = true;
            });
            assert!(server.reset_case_state().await.is_err(), "{label}: lease must stay lost");
            assert_eq!(fake.ops().len(), ops_before, "{label}");
            // Cleanup removes only on an exact ID and label match; the state
            // was restored above, so the owned container is confirmable again.
            server.cleanup().unwrap();
            assert_eq!(fake.with(|s| s.removed.clone()), vec![ID_A.to_string()], "{label}");
        }
        // And with a wrong label at cleanup time nothing is removed.
        for bad in [Some(None), Some(Some("someone-else".to_string()))] {
            let fake = Fake::new(ID_A, 40001);
            let mut server = launched(&fake).await;
            fake.with(|s| s.inspect_label = bad.clone());
            assert!(server.cleanup().is_err());
            assert!(fake.with(|s| s.removed.is_empty()));
            drop(server); // drop guard re-checks and must not remove either
            assert!(fake.with(|s| s.removed.is_empty()));
        }
    }

    #[tokio::test]
    async fn lost_connection_prevents_reset_and_removal() {
        let fake = Fake::new(ID_A, 40001);
        let mut server = launched(&fake).await;
        let ops_before = fake.ops().len();
        fake.with(|s| s.inspect_fails_after = Some(s.inspects));
        assert!(server.reset_case_state().await.is_err());
        let err = server.cleanup().unwrap_err();
        assert!(err.contains(ID_A) && err.contains("left in place"), "{err}");
        assert_eq!(fake.ops().len(), ops_before);
        assert!(fake.with(|s| s.removed.is_empty()));
        // Stop the drop guard from retrying for the assertion on `removed`.
        let removed_during_drop = {
            drop(server);
            fake.with(|s| s.removed.clone())
        };
        assert!(removed_during_drop.is_empty());
    }

    #[tokio::test]
    async fn failures_at_each_stage_are_classified_and_only_owned_resources_are_removed() {
        for point in ["runtime", "image", "create", "start", "admin:version", "admin:list", "admin:runner"] {
            let fake = Fake::new(ID_A, 40001);
            fake.with(|s| s.fail = vec![point]);
            let err = OwnedServer::launch(Box::new(fake.clone()), image(), TIMING).await.unwrap_err();
            assert!(err.contains(point.trim_start_matches("admin:")) || err.contains("not ready"), "{point}: {err}");
            let removed = fake.with(|s| s.removed.clone());
            let created = fake.with(|s| s.transcript.iter().any(|t| t == "create")) && point != "create";
            // Only after a successful create, and only the exact returned ID.
            assert_eq!(removed, if created { vec![ID_A.to_string()] } else { vec![] }, "{point}");
            assert!(!fake.ops().iter().any(|op| matches!(op, AdminOp::DropFixture(_) | AdminOp::CreateFixture(_))), "{point}");
        }
    }

    #[tokio::test]
    async fn admin_failure_during_reset_poisons_the_lease() {
        for point in ["admin:create", "admin:drop"] {
            let fake = Fake::new(ID_A, 40001);
            let mut server = launched(&fake).await;
            fake.with(|s| s.fail = vec![point]);
            assert!(server.reset_case_state().await.is_err());
            fake.with(|s| s.fail.clear());
            let before = fake.ops().len();
            assert!(server.reset_case_state().await.is_err(), "{point}: uncertain result must stop admin");
            assert_eq!(fake.ops().len(), before);
            // The exact owned container is still removable.
            server.cleanup().unwrap();
            assert_eq!(fake.with(|s| s.removed.clone()), vec![ID_A.to_string()]);
        }
    }

    #[tokio::test]
    async fn wrong_product_is_refused() {
        let fake = Fake::new(ID_A, 40001);
        fake.with(|s| s.version = "8.4.0".into());
        let err = OwnedServer::launch(Box::new(fake), image(), TIMING).await.unwrap_err();
        assert!(err.contains("not the product"), "{err}");
    }

    #[tokio::test]
    async fn two_managed_runs_are_disjoint() {
        let (a, b) = (Fake::new(ID_A, 40001), Fake::new(ID_B, 40002));
        let (sa, sb) = (launched(&a).await, launched(&b).await);
        assert_ne!(sa.id(), sb.id());
        assert_ne!(a.with(|s| s.nonce.clone()), b.with(|s| s.nonce.clone()));
        assert_ne!(a.with(|s| s.root.clone()), b.with(|s| s.root.clone()));
        assert_ne!(sa.runner_password(), sb.runner_password());
        assert_ne!(a.with(|s| s.port), b.with(|s| s.port));
    }

    #[tokio::test]
    async fn cleanup_removes_exact_id_once_and_drop_is_idempotent() {
        let fake = Fake::new(ID_A, 40001);
        let mut server = launched(&fake).await;
        server.cleanup().unwrap();
        server.cleanup().unwrap();
        drop(server);
        assert_eq!(fake.with(|s| s.removed.clone()), vec![ID_A.to_string()]);
    }

    #[tokio::test]
    async fn drop_guard_removes_an_unreleased_owned_container() {
        let fake = Fake::new(ID_A, 40001);
        drop(launched(&fake).await);
        assert_eq!(fake.with(|s| s.removed.clone()), vec![ID_A.to_string()]);
    }

    #[tokio::test]
    async fn secrets_are_redacted_in_every_diagnostic() {
        let fake = Fake::new(ID_A, 40001);
        let mut server = launched(&fake).await;
        let root = fake.with(|s| s.root.clone().unwrap());
        fake.with(|s| {
            s.fail = vec!["admin:create"];
            s.secret_in_error = true;
        });
        let err = server.reset_case_state().await.unwrap_err();
        assert!(!err.contains(root.expose()) && err.contains("<redacted>"), "{err}");
        assert!(!format!("{root:?}").contains(root.expose()));
        assert!(!format!("{server:?}").contains(root.expose()));
        let leaked = fake.with(|s| s.removed.clone());
        assert!(leaked.is_empty());
        // Launch-time failure with a secret in the message is redacted too.
        let fake = Fake::new(ID_A, 40001);
        fake.with(|s| {
            s.fail = vec!["admin:runner"];
            s.secret_in_error = true;
        });
        let err = OwnedServer::launch(Box::new(fake.clone()), image(), TIMING).await.unwrap_err();
        let root = fake.with(|s| s.root.clone().unwrap());
        assert!(!err.contains(root.expose()), "{err}");
    }

    #[test]
    fn combined_failures_keep_both_messages() {
        let both = combine(Err("case blew up".into()), Err("cleanup refused".into())).unwrap_err();
        assert!(both.contains("case blew up") && both.contains("cleanup refused"));
        let mism = combine(Ok(false), Err("cleanup refused".into())).unwrap_err();
        assert!(mism.contains("mismatches") && mism.contains("cleanup refused"));
        assert_eq!(combine(Ok(false), Ok(())), Ok(false));
        assert_eq!(combine(Err("x".into()), Ok(())), Err("x".into()));
    }

    #[test]
    fn image_list_is_explicit() {
        for bad in ["mariadb:latest", "mariadb", "mysql:8.4; rm -rf /", "evil/mariadb:11.8", "mariadb:11.8@sha256:00", ""] {
            assert!(Image::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Image::parse("mysql:8.4").unwrap().target_name(), "mysql-reference");
        assert_eq!(Image::parse("mariadb:12.3").unwrap().target_name(), "mariadb");
    }

    #[test]
    fn container_id_must_be_full_hex() {
        assert!(ContainerId::parse(ID_A).is_ok());
        for bad in ["", "abc", "my-container", &ID_A[..63], &ID_A.to_uppercase(), "mysql"] {
            assert!(ContainerId::parse(bad).is_err(), "{bad}");
        }
    }
}
