//! The benchmark workload grid: every axis and value, with the code that runs it
//! or an explicit reason it does not. `--list-grid` prints this table; the
//! report's `grid` section records what happened to each selected point.

use anyhow::Result;

use crate::points::*;
use crate::report::{GridRecord, Layer};
use crate::runner::Ctx;

pub type PointFn = Box<dyn Fn(&mut Ctx) -> Result<()>>;

pub enum Action {
    Run(PointFn),
    Skip {
        reason: String,
        hook: Option<&'static str>,
    },
}

pub struct Point {
    pub axis: &'static str,
    pub value: String,
    pub action: Action,
    /// Part of the small `--quick` sample.
    pub quick: bool,
    /// Needs a large dataset or a long run: only on explicit selection.
    pub heavy: bool,
}

impl Point {
    pub fn id(&self) -> String {
        format!("{}={}", self.axis, self.value)
    }
}

fn run(
    axis: &'static str,
    value: &str,
    quick: bool,
    f: impl Fn(&mut Ctx) -> Result<()> + 'static,
) -> Point {
    Point {
        axis,
        value: value.into(),
        action: Action::Run(Box::new(f)),
        quick,
        heavy: false,
    }
}

fn heavy(axis: &'static str, value: &str, f: impl Fn(&mut Ctx) -> Result<()> + 'static) -> Point {
    Point {
        axis,
        value: value.into(),
        action: Action::Run(Box::new(f)),
        quick: false,
        heavy: true,
    }
}

fn skip(axis: &'static str, value: &str, reason: &str, hook: Option<&'static str>) -> Point {
    Point {
        axis,
        value: value.into(),
        action: Action::Skip {
            reason: reason.into(),
            hook,
        },
        quick: false,
        heavy: false,
    }
}

#[allow(
    clippy::vec_init_then_push,
    reason = "the grid reads as a commented list of pushes"
)]
pub fn grid() -> Vec<Point> {
    let mut g = Vec::new();

    // ---- size
    g.push(run("size", "10k", false, |c| size_point(c, 10_000)));
    g.push(heavy("size", "1m", |c| size_point(c, 1_000_000)));
    g.push(skip(
        "size",
        "exceeds_cache",
        "redb's page cache size is not configurable through RedbKv, so a dataset 'exceeding the configured cache' has no knob to configure (the default needs well over 1 GiB of data)",
        Some("RedbKv::open_with_cache_size(bytes)"),
    ));
    g.push(skip(
        "size",
        "exceeds_ram",
        "larger-than-RAM is the release-campaign run on a host with known RAM; ROADMAP.md schedules it there. The tool accepts --rows for it but it was not run",
        None,
    ));

    // ---- projection
    for v in [
        "2of12", "3of64", "all12", "all64", "surv0", "surv1", "surv10", "surv50", "surv100",
    ] {
        let name = v.to_string();
        g.push(run("projection", v, v == "surv10", move |c| {
            projection_point(c, &name)
        }));
    }

    // ---- numeric
    for v in [
        "signed",
        "unsigned",
        "dec_int",
        "dec_frac",
        "text",
        "time",
        "mixed_widths",
    ] {
        let name = v.to_string();
        g.push(run("numeric", v, v == "signed", move |c| {
            numeric_point(c, &name)
        }));
    }

    // ---- writes
    for n in [1usize, 10, 100, 1_000, 10_000] {
        let label = match n {
            1_000 => "rows1k".to_string(),
            10_000 => "rows10k".to_string(),
            n => format!("rows{n}"),
        };
        g.push(Point {
            axis: "writes",
            value: label,
            action: Action::Run(Box::new(move |c| writes_rows_point(c, n))),
            quick: n == 1,
            heavy: n >= 1_000,
        });
    }
    for v in [
        "idx0",
        "idx2",
        "idx8",
        "unique",
        "fk",
        "trigger_unrelated",
        "trigger_active",
    ] {
        let name = v.to_string();
        g.push(run("writes", v, false, move |c| {
            write_variant_point(c, &name)
        }));
    }

    // ---- partition
    for parts in [1u64, 10, 100, 1000] {
        for touch in ["touch1", "touch2", "touchmany"] {
            let value = format!("p{parts}_{touch}");
            if touch == "touch2" && parts < 2 {
                g.push(skip(
                    "partition",
                    &value,
                    "touching 2 partitions needs at least 2 partitions",
                    None,
                ));
                continue;
            }
            if touch == "touchmany" && parts == 1 {
                g.push(skip(
                    "partition",
                    &value,
                    "with 1 partition 'many' is identical to touch1",
                    None,
                ));
                continue;
            }
            let t = touch.to_string();
            g.push(Point {
                axis: "partition",
                value,
                action: Action::Run(Box::new(move |c| partition_point(c, parts, &t))),
                quick: parts == 10 && touch == "touch1",
                heavy: parts == 1000,
            });
        }
    }
    g.push(run(
        "partition",
        "retention_concurrent",
        false,
        partition_retention_point,
    ));

    // ---- concurrency: worker counts (disjoint writers) and access patterns (4 workers)
    for n in [1usize, 2, 4, 8, 16] {
        g.push(run(
            "concurrency",
            &format!("workers{n}"),
            n == 2,
            move |c| concurrency_point(c, "disjoint", n),
        ));
    }
    for pat in ["hot_key", "skew", "long_cursor", "commit_bursts"] {
        let p = pat.to_string();
        g.push(run("concurrency", pat, false, move |c| {
            let n = c.workers;
            concurrency_point(c, &p, n)
        }));
    }

    // ---- environment
    g.push(run("environment", "warm", true, |c| {
        environment_point(c, "warm")
    }));
    g.push(run("environment", "cold_start", false, |c| {
        environment_point(c, "cold_start")
    }));
    for os in ["windows", "linux"] {
        let why = match skip_reason_for_os(os) {
            Some(host) => format!(
                "{host} The warm point is the measurement for this host; environment={os} is not a second workload."
            ),
            None => format!(
                "this host is {os}. The warm point already records that host. A second pk matrix would alias environment=warm."
            ),
        };
        g.push(skip("environment", os, &why, None));
    }
    g.push(skip(
        "environment",
        "allocator_default",
        &format!(
            "the warm point already runs on allocator '{}'. allocator_default would repeat that run. jemalloc and mimalloc stay separate rebuilds.",
            crate::alloc::inner_name()
        ),
        None,
    ));
    for (feature, name) in [
        ("jemalloc", "allocator_jemalloc"),
        ("mimalloc", "allocator_mimalloc"),
    ] {
        let built = crate::alloc::inner_name() == feature;
        if built {
            g.push(run("environment", name, false, |c| {
                environment_point(c, "warm")
            }));
        } else {
            g.push(skip(
                "environment",
                name,
                &format!("this binary was built with allocator '{}'; rebuild with --features {feature} (bench only) and run the same point, then compare the two reports", crate::alloc::inner_name()),
                None,
            ));
        }
    }

    // ---- client
    g.push(run("client", "embedded_owned", true, |c| {
        client_point(c, "embedded_owned")
    }));
    g.push(run("client", "embedded_borrowed", false, |c| {
        client_point(c, "embedded_borrowed")
    }));
    g.push(run("client", "tns", false, |c| client_point(c, "tns")));
    g.push(skip(
        "client",
        "mysql",
        "the bench workspace has no MySQL client (mysql_async is only a dev-dependency of trixdb-server-mysql); adding one requires resolving a new dependency set for the bench lock",
        Some("bench dependency on mysql_async plus a MySQL wire fixture over Database::serve_mysql"),
    ));
    g.push(run("client", "slow_reader", false, |c| {
        client_point(c, "slow_reader")
    }));
    g.push(run("client", "disconnected_reader", false, |c| {
        client_point(c, "disconnected_reader")
    }));
    g
}

/// Which points to run. `--axis a[,b]` selects whole axes, `--point axis=value`
/// single values, `--quick` the small sample, `--grid-all` everything non-heavy.
#[derive(Default)]
pub struct Selection {
    pub axes: Vec<String>,
    pub points: Vec<String>,
    pub quick: bool,
    pub all: bool,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.axes.is_empty() && self.points.is_empty() && !self.quick && !self.all
    }
    pub fn picks(&self, p: &Point) -> bool {
        self.points.iter().any(|s| *s == p.id())
            || self.axes.iter().any(|a| a == p.axis)
            || (self.quick && p.quick)
            || (self.all && !p.heavy)
    }
}

pub fn list(points: &[Point]) -> String {
    let mut out = String::from("axis\tvalue\tstatus\tquick\tnote\n");
    for p in points {
        let (status, note) = match &p.action {
            Action::Run(_) if p.heavy => ("runnable(heavy: select explicitly)", String::new()),
            Action::Run(_) => ("runnable", String::new()),
            Action::Skip { reason, hook } => (
                "skipped",
                format!(
                    "{reason}{}",
                    hook.map(|h| format!(" [hook: {h}]")).unwrap_or_default()
                ),
            ),
        };
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            p.axis,
            p.value,
            status,
            if p.quick { "yes" } else { "" },
            note
        ));
    }
    out
}

/// Run the selected points, recording every point (selected or not) in the report.
pub fn execute(ctx: &mut Ctx, points: &[Point], selection: &Selection) {
    for p in points {
        let picked = selection.picks(p);
        let before = ctx.samples.len();
        let (status, reason) = match (&p.action, picked) {
            (Action::Skip { reason, hook }, true) => {
                ctx.skip(None, &p.id(), reason, *hook);
                ("skipped".to_string(), Some(reason.clone()))
            }
            (Action::Skip { reason, .. }, false) => ("skipped".to_string(), Some(reason.clone())),
            (Action::Run(_), false) => ("not_selected".to_string(), None),
            (Action::Run(f), true) => {
                eprintln!("grid point {}", p.id());
                match f(ctx) {
                    Ok(()) => ("ran".to_string(), None),
                    Err(e) => {
                        ctx.fail(&p.id(), &e);
                        ("failed".to_string(), Some(format!("{e:#}")))
                    }
                }
            }
        };
        let workloads: Vec<String> = ctx.samples[before..]
            .iter()
            .map(|s| format!("{:?}/{}/{:?}", s.layer, s.workload, s.variant))
            .collect();
        ctx.grid.push(GridRecord {
            axis: p.axis.into(),
            value: p.value.clone(),
            status,
            reason,
            workloads,
        });
    }
    let _ = Layer::ALL;
}
