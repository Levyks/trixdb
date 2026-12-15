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

G01 and G02 stay closed. Use [the continuous assignment](THROUGH-G20.md) and [its work record](results/THROUGH-G20.md). Inspect the checkout before applying any recovery steps. The prompt authorizes everything through G20 in a single run.

## Copy this prompt after pulling

```text
/goal Own TrixDB on branch v2 from recovery through G20 inclusive in one continuous assignment. Read AGENTS.md and review/architecture-v2/THROUGH-G20.md first. It overrides the old speedrun, individual goal stop prompts and campaign verification schedules. Follow RECOVERY.md once, then implement every substantive checkpoint in G03 through G20. Do not stop for approval between goals.

Migrate the real engine in place. Trace actual callers before and after each change, preserve existing algorithms and remove superseded owners. One public API. No parallel v2 layer, disconnected crates, toy replacements or silent fallbacks.

Maintain the linked checklists as you work. Each tick needs a concrete change, production entry point and symbols, disposition of the old path, and a discriminating observation or test with its actual run status. Leave partial implementation unchecked. Commit coherent slices locally and resume from the work record after compaction.

Keep verification light. Use check.py for focused rounds after G05, G17 and G20. Defer broad qualification. Preserve the pre-G08 revision. Review the assembled product from the facade and both sockets, fix gaps and finish G20 including both protocols. Report implemented versus exercised behavior separately. Stop before G21. No push.
```
