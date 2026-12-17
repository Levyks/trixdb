//! Builds the run manifest: build-time identity from `build.rs`, host facts
//! queried at run time, and the settings a comparison must hold equal.

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Instant;

use crate::report::{
    DatasetEntry, HarnessSourceInfo, HostInfo, Manifest, Opt, SourceInfo, WireSourceInfo,
};

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn powershell(script: &str) -> Option<String> {
    run(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    )
}

fn opt_text(value: Option<String>, reason: &str) -> Opt<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(Opt::some)
        .unwrap_or_else(|| Opt::none(reason))
}

fn meminfo_kib(key: &str) -> Option<u64> {
    std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
        t.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<u64>().ok())
            .map(|kb| kb * 1024)
    })
}

fn linux_os_release() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    text.lines()
        .find(|l| l.starts_with("PRETTY_NAME="))
        .map(|l| {
            l.trim_start_matches("PRETTY_NAME=")
                .trim_matches('"')
                .to_string()
        })
}

fn background_info() -> BTreeMap<String, String> {
    let mut info = BTreeMap::new();
    if cfg!(windows) {
        if let Some(out) = powershell(
            "$c=(Get-Process).Count; $l=(Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average; Write-Output \"$c|$l\"",
        ) {
            let mut parts = out.split('|');
            if let Some(count) = parts.next().filter(|s| !s.is_empty()) {
                info.insert("process_count".into(), count.to_string());
            }
            if let Some(load) = parts.next().and_then(|s| s.trim().parse::<f64>().ok()) {
                info.insert("cpu_load_percent".into(), format!("{load:.1}"));
            }
        }
    } else {
        if let Ok(entries) = std::fs::read_dir("/proc") {
            let count = entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .chars()
                        .all(|c| c.is_ascii_digit())
                })
                .count();
            info.insert("process_count".into(), count.to_string());
        }
        if let Ok(load) = std::fs::read_to_string("/proc/loadavg") {
            if let Some(first) = load.split_whitespace().next() {
                info.insert("loadavg_1m".into(), first.to_string());
            }
        }
    }
    match std::env::var("TRIXDB_TIMING_WINDOW") {
        Ok(v) if !v.trim().is_empty() => {
            info.insert(
                "timing_window".into(),
                v.lines().collect::<Vec<_>>().join("; "),
            );
        }
        _ => {
            info.insert(
                "timing_window".into(),
                "unavailable: TRIXDB_TIMING_WINDOW was not set for this run".into(),
            );
        }
    }
    info
}

pub fn host() -> HostInfo {
    let logical = std::thread::available_parallelism()
        .map(|n| n.get() as u64)
        .ok();
    let (
        cpu,
        ram,
        os_version,
        os_build,
        machine_model,
        filesystem,
        device,
        power_policy,
        available_ram,
    ) = if cfg!(windows) {
        let free_ram = powershell("(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory")
            .and_then(|s| s.parse::<u64>().ok())
            .map(|kb| kb * 1024);
        (
            powershell("(Get-CimInstance Win32_Processor | Select-Object -First 1).Name"),
            powershell("(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory")
                .and_then(|s| s.parse::<u64>().ok()),
            powershell("(Get-CimInstance Win32_OperatingSystem).Caption"),
            powershell(
                "$o=Get-CimInstance Win32_OperatingSystem; Write-Output \"$($o.Version) build $($o.BuildNumber)\"",
            ),
            powershell(
                "$s=Get-CimInstance Win32_ComputerSystem; Write-Output \"$($s.Manufacturer) $($s.Model)\"",
            ),
            powershell(
                "$d=(Get-Item .).PSDrive.Name; $v=Get-Volume -DriveLetter $d; Write-Output \"$($v.FileSystemType) $($v.DriveType)\"",
            ),
            powershell(
                "try { (Get-PhysicalDisk | Sort-Object DeviceId | Select-Object -First 1 -ExpandProperty FriendlyName) } catch { Write-Output '' }",
            ),
            run("powercfg", &["/getactivescheme"]),
            free_ram,
        )
    } else {
        let cpu = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|t| {
            t.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|s| s.trim().to_string())
        });
        let os_version = linux_os_release();
        let os_build = run("uname", &["-r"]);
        let machine_model = std::fs::read_to_string("/sys/devices/virtual/dmi/id/product_name")
            .ok()
            .map(|s| s.trim().to_string());
        let filesystem = run("df", &["-T", "-P", "."]).and_then(|out| {
            let line = out.lines().nth(1)?;
            let mut fields = line.split_whitespace();
            let _device = fields.next()?;
            fields.next().map(|s| s.to_string())
        });
        let device = run("df", &["-P", "."]).and_then(|out| {
            let line = out.lines().nth(1)?;
            line.split_whitespace().next().map(|s| s.to_string())
        });
        let power_policy = std::fs::read_to_string("/sys/firmware/acpi/platform_profile")
            .ok()
            .map(|s| s.trim().to_string());
        (
            cpu,
            meminfo_kib("MemTotal:"),
            os_version,
            os_build,
            machine_model,
            filesystem,
            device,
            power_policy,
            meminfo_kib("MemAvailable:"),
        )
    };
    HostInfo {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        family: std::env::consts::FAMILY.into(),
        cpu_model: opt_text(cpu, "cpu model query failed"),
        logical_cpus: logical
            .map(Opt::some)
            .unwrap_or_else(|| Opt::none("available_parallelism failed")),
        ram_bytes: ram
            .map(Opt::some)
            .unwrap_or_else(|| Opt::none("total memory query failed")),
        os_version: opt_text(os_version, "os version query failed"),
        os_build: opt_text(os_build, "os build query failed"),
        machine_model: opt_text(machine_model, "machine model query failed"),
        filesystem: opt_text(filesystem, "filesystem query failed"),
        device: opt_text(device, "device query failed"),
        power_policy: opt_text(power_policy, "active power policy query failed"),
        available_ram_bytes: available_ram
            .map(Opt::some)
            .unwrap_or_else(|| Opt::none("available memory query failed")),
        background: background_info(),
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

fn nonempty_static(s: &'static str) -> String {
    s.to_string()
}

pub fn source() -> SourceInfo {
    let overlay = option_env!("G07_OVERLAY")
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str(s).ok());
    SourceInfo {
        revision: nonempty(env!("G07_SRC_REV")),
        dirty: nonempty(env!("G07_SRC_DIRTY")),
        dirty_diff_sha256: nonempty(env!("G07_SRC_DIFF_SHA256")),
        overlay,
    }
}

pub fn harness() -> HarnessSourceInfo {
    HarnessSourceInfo {
        revision: nonempty_static(env!("G07_BENCH_REV")),
        dirty: nonempty_static(env!("G07_BENCH_DIRTY")),
        diff_sha256: nonempty_static(env!("G07_BENCH_DIFF_SHA256")),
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
    comparable.insert(
        "os_version".into(),
        host.os_version.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "os_build".into(),
        host.os_build.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "machine_model".into(),
        host.machine_model.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "filesystem".into(),
        host.filesystem.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "device".into(),
        host.device.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "power_policy".into(),
        host.power_policy.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "cpu_model".into(),
        host.cpu_model.value.clone().unwrap_or_default(),
    );
    comparable.insert(
        "logical_cpus".into(),
        host.logical_cpus
            .value
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    comparable.insert(
        "ram_bytes".into(),
        host.ram_bytes
            .value
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    comparable.insert("seed".into(), seed.to_string());
    comparable.insert("quick".into(), quick.to_string());
    comparable.insert("tnswire_revision".into(), env!("G07_WIRE_REV").into());
    comparable.insert("tnswire_dirty".into(), env!("G07_WIRE_DIRTY").into());
    comparable.insert(
        "tnswire_patch_sha256".into(),
        env!("G07_WIRE_DIFF_SHA256").into(),
    );
    comparable.insert("harness_dirty".into(), env!("G07_BENCH_DIRTY").into());
    for d in &datasets {
        comparable.insert(format!("dataset:{}", d.name), d.sha256.clone());
    }
    Manifest {
        tool: tool.into(),
        source: source(),
        tnswire: tnswire(),
        harness: harness(),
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
            ("workspace_lock_sha256", env!("G07_ROOT_LOCK_SHA256")),
            ("tnswire_lock_sha256", env!("G07_WIRE_LOCK_SHA256")),
            ("harness_revision", env!("G07_BENCH_REV")),
            ("harness_dirty", env!("G07_BENCH_DIRTY")),
            ("harness_diff_sha256", env!("G07_BENCH_DIFF_SHA256")),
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
