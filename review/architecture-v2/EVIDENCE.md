# Handoff and evidence format

After a goal, add `review/architecture-v2/results/GNN.md` and link it from the queue. Append partial checkpoints to that file. Do not create empty result files. Track status as planned, in progress, blocked, verified or measured rejection. Check a goal only when all required checkpoints have evidence, including any retained negative results. Keep large raw artifacts in a named private evidence directory and record relative paths, checksums and generation commands. Share only sanitized data.

## Routine handoff

Use this short format for ordinary goals. Reuse a single result file for related checkpoints. Link earlier evidence instead of copying it. Include only measurements applicable to the work. Avoid per-edit repository snapshots, checksums of unchanged files and inventories of unrelated hunks.

```text
Status and source revision
Behavior changed and regression covered
Focused commands, selected test counts and outcomes
Known gaps and checks deferred to a named campaign boundary
Next action
```

## Campaign and release record

Use applicable fields below once per campaign. Retain detailed evidence for compatibility claims, performance decisions, format changes and recovery even if the rest of the record is short.

```markdown
# GNN — title
- Status and completed checkpoints
- TrixDB HEAD and dirty diff digest before and after
- tnswire HEAD and relevant file digests
- Target platform, toolchain, feature flags and lockfile hashes
- Input handoff, evidence directory and snapshot location
- Before behavior with minimized reproduction
- Changes by module and invariants preserved
- Tests that failed before the patch and passed after
- Command, exit, duration, passed, failed, ignored, skipped and reason
- Compatibility deltas by reference build, target and case
- Benchmark deltas with raw file paths, hashes and confidence
- Alternative considered and evidence for adopting or rejecting it
- Remaining risks, unresolved failures, next checkpoint and safe rollback
```

## Evidence requirements

- Save the exact effective command with credentials redacted. Include random seed, fixture size, reference image digest, server-reported build, client version, session mode, charset and timezone.
- Preserve raw typed expected and observed results for failures. A row is a sequence of cells. A NULL, the string NULL, a byte string containing a delimiter and an empty string must remain distinct.
- Capture exit code before invoking another process. Separate test harness failure, engine error, expected rejection, timeout, abort, mismatch, unverified dependency and manual cancellation.
- Report the number of tests actually run and the path counters. Empty selected suites, silently skipped clients and skipped reference comparisons cannot pass a gate.
- For perf changes include baseline and candidate revisions, exact workload and repetitions, per-operation and per-row units, allocations and bytes, p50/p95/p99, throughput, memory high water, storage growth and at least one deliberately unfavorable workload. Include weak or negative outcomes.
- For changed on-disk bytes record old/new feature bits, format versions, the exact compatibility matrix, backup and rollback procedure, crash points and fixture digests.
- For an intentional deviation write a minimized test, reference behavior, product behavior, impact, owner and reconsideration condition. Do not turn an old broad ledger entry into a permanent exemption.
- If the architecture changes, update the remaining affected goals and include a short decision record with the evidence. Leave the original outcome discoverable.

## Closure checklist

A reviewer can replay a regression with one bounded command, identify the changed source roots, distinguish previous failures from new ones, recover the previous state without deleting unrelated work, and start the next checkpoint without reading chat history. The original plan is an engineering specification, never evidence that work ran.
