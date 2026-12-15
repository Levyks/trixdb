# Resume on the desktop

The `v2` branch contains the stopped agents' work. The historical pre-G03 checkpoint was `fc76c4bb5f1331d334c679f02fe6ee7efc0e4a17`. It includes the unfinished dialect changes, G01 isolation, G02 fixes, previously untracked modules and tests. No previous host's build cache, Claude history, temporary snapshot or Docker state is required.

## Restore the sibling once

Start at the TrixDB root on `v2`. Cargo resolves `../tnswire` by path even for a focused build. The separate repository is unchanged on its remote. This branch carries the [exact long-heading patch](results/artifacts/tnswire-wire.patch). Use two sibling directories. Inspect an existing checkout before any changes.

```sh
git status --short --branch
git -C ../tnswire status --short --branch
git -C ../tnswire rev-parse HEAD
git -C ../tnswire hash-object src/wire.rs
```

If the directory is absent, clone it and select the recorded base in that **new clone only**.

```sh
git clone https://github.com/Levyks/tnswire.git ../tnswire
git -C ../tnswire switch --detach ff00f84be2293180e7d64221c33e1c6e9cc3b000
```

At that base an already patched `src/wire.rs` has Git blob `245bb4126d33d745f6bf38096849e1e89c582c36`. Skip application if it matches. On a clean matching base with original blob `dfee14b877efc19c9a9f36e32ab412ebed471bf4`, run from TrixDB. The commands assume the folder is called `trixdb`. Adjust the path to the patch relative to `../tnswire` for another folder name.

```sh
git -C ../tnswire apply --check ../trixdb/review/architecture-v2/results/artifacts/tnswire-wire.patch
git -C ../tnswire apply ../trixdb/review/architecture-v2/results/artifacts/tnswire-wire.patch
git -C ../tnswire hash-object src/wire.rs
```

Check the exit code after each command. Require the patched blob above. If the existing sibling has unrelated changes or a different revision, preserve it. Use a fresh pair of sibling checkouts elsewhere and apply the patch there. No reset, overwrite, dependency repinning or sibling push. This local patch is intentional.

## Resume point

G01 and G02 are closed. Read [the recovery assignment](RECOVERY.md) and [its checklist](results/RECOVERY-G04.md). The original sprint report is historical. Keep the current checkout on `v2` and use the forward cleanup there. Once recovery is closed, use the [queue](README.md).

## Copy this prompt after pulling

```text
/goal On trixdb branch v2, execute review/architecture-v2/RECOVERY.md through G04 inclusive. Read AGENTS.md, CONTRACT.md, G03.md, G04.md and results/RECOVERY-G04.md. The speedrun is over. Remove the disconnected prototypes in a forward commit, preserve G03 and repair G04 on the real embedded, MySQL and TNS paths. Replace behavior in place. No parallel implementations or versioned public API. Run the required focused builds and behavioral tests through check.py. Prove the intended paths ran, including denials, rollback and both wire handshakes. For every box record what changed, production symbols, retired behavior and actual test evidence. Keep failures and unverified items open. Fix attributable failures and continue until the requirements are met or a concrete blocker remains. Commit locally in coherent slices. Stop after G04 with a G05 handoff. No push.
```
