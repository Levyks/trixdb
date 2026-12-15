//! Builds the run manifest: build-time identity from `build.rs`, host facts
//! queried at run time, and the settings a comparison must hold equal.

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Instant;

use crate::report::{DatasetEntry, HostInfo, Manifest, Opt, SourceInfo, WireSourceInfo};

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn powershell(script: &str) -> Option<String> {
    run("powershell", &["-NoProfile", "-NonInteractive", "-Command", script])
}

pub fn host() -> HostInfo {
    let logical = std::thread::available_parallelism().map(|n| n.get() as u64).ok();
    let (cpu, ram) = if cfg!(windows) {
        (
            powershell("(Get-CimInstance Win32_Processor | Select-Object -First 1).Name"),
            powershell("(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory").and_then(|s| s.parse::<u64>().ok()),
        )
    } else {
        let cpu = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|t| {
            t.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|s| s.trim().to_string())
        });
        let ram = std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
            t.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<u64>().ok())
                .map(|kb| kb * 1024)
        });
        (cpu, ram)
    };
    HostInfo {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        family: std::env::consts::FAMILY.into(),
        cpu_model: cpu.map(Opt::some).unwrap_or_else(|| Opt::none("cpu model query failed")),
        logical_cpus: logical.map(Opt::some).unwrap_or_else(|| Opt::none("available_parallelism failed")),
        ram_bytes: ram.map(Opt::some).unwrap_or_else(|| Opt::none("total memory query failed")),
    }
}

/// Cost of one `Instant::now()` pair, subtracted from nothing: reported so a
/// reader can judge per-request latencies of a few hundred nanoseconds.
pub fn timer_overhead_ns() -> u64 {
    let n = 20_000u32;
    let start = Instant::now();
    let mut acc = 0u128;
    for _ in 0..n {
        let a = Instant::now();
        acc = acc.wrapping_add(a.elapsed().as_nanos());
    }
    std::hint::black_box(acc);
    (start.elapsed().as_nanos() / n as u128) as u64
}

fn nonempty(s: &str) -> String {
    s.to_string()
}

pub fn source() -> SourceInfo {
    let overlay = option_env!("G07_OVERLAY").filter(|s| !s.is_empty()).and_then(|s| serde_json::from_str(s).ok());
    SourceInfo {
        revision: nonempty(env!("G07_SRC_REV")),
        dirty: nonempty(env!("G07_SRC_DIRTY")),
        dirty_diff_sha256: nonempty(env!("G07_SRC_DIFF_SHA256")),
        overlay,
    }
}

pub fn tnswire() -> WireSourceInfo {
    WireSourceInfo {
        present: env!("G07_WIRE_PRESENT") == "true",
        revision: nonempty(env!("G07_WIRE_REV")),
        dirty: nonempty(env!("G07_WIRE_DIRTY")),
        patch_sha256: nonempty(env!("G07_WIRE_DIFF_SHA256")),
    }
}

pub fn build_manifest(
    tool: &str,
    seed: u64,
    datasets: Vec<DatasetEntry>,
    quick: bool,
    extra_comparable: BTreeMap<String, String>,
) -> Manifest {
    let host = host();
    let features = env!("G07_FEATURES").to_string();
    let allocator = crate::alloc::inner_name().to_string();
    let mut comparable = extra_comparable;
    comparable.insert("rustc".into(), env!("G07_RUSTC").into());
    comparable.insert("profile".into(), env!("G07_PROFILE").into());
    comparable.insert("opt_level".into(), env!("G07_OPT_LEVEL").into());
    comparable.insert("target".into(), env!("G07_TARGET").into());
    comparable.insert("features".into(), features.clone());
    comparable.insert("allocator".into(), allocator.clone());
    comparable.insert("os".into(), host.os.clone());
    comparable.insert("arch".into(), host.arch.clone());
    comparable.insert("cpu_model".into(), host.cpu_model.value.clone().unwrap_or_default());
    comparable.insert("logical_cpus".into(), host.logical_cpus.value.map(|v| v.to_string()).unwrap_or_default());
    comparable.insert("ram_bytes".into(), host.ram_bytes.value.map(|v| v.to_string()).unwrap_or_default());
    comparable.insert("seed".into(), seed.to_string());
    comparable.insert("quick".into(), quick.to_string());
    comparable.insert("tnswire_revision".into(), env!("G07_WIRE_REV").into());
    comparable.insert("tnswire_patch_sha256".into(), env!("G07_WIRE_DIFF_SHA256").into());
    for d in &datasets {
        comparable.insert(format!("dataset:{}", d.name), d.sha256.clone());
    }
    Manifest {
        tool: tool.into(),
        source: source(),
        tnswire: tnswire(),
        rustc: env!("G07_RUSTC").into(),
        profile: env!("G07_PROFILE").into(),
        opt_level: env!("G07_OPT_LEVEL").into(),
        debug: env!("G07_DEBUG").into(),
        target: env!("G07_TARGET").into(),
        features,
        allocator,
        host,
        seed,
        datasets,
        argv: std::env::args().collect(),
        quick,
        timer_overhead_ns: timer_overhead_ns(),
        comparable,
        pair: None,
        build: [
            ("bench_lock_sha256", env!("G07_LOCK_SHA256")),
            ("redb_version", env!("G07_DEPS_REDB")),
            ("rustflags", env!("G07_RUSTFLAGS")),
            ("profile_settings", env!("G07_PROFILE_SETTINGS")),
            ("lto", env!("G07_LTO")),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect(),
    }
}
