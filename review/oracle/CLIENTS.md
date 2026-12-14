# Real-client evidence ledger

Per-client, per-driver-version results. No compatibility claim without an
entry here. Format per probe: driver+version, server under test, operation,
result, artifact.

## Driver inventory

| driver | version | location | state |
|---|---|---|---|
| ojdbc11 thin | unconfirmed (jar present) | sybil/clients/java/lib/ojdbc11.jar | available |
| ojdbc8 thin 21.1.0.0 | 21.1.0.0 | NOT yet obtained — mandatory (app pins it) | missing |
| python oracledb thin | — | pip lineage in sybil | unverified |
| ODP.NET managed | — | sybil clients/dotnet | unverified |
| oracle-rs | in-tree | trixdb integration tests | green in CI lanes |

## Results

(none yet — reproduction harness is P0.2/P1.1)

## IDE gates

| IDE | state | notes |
|---|---|---|
| DataGrip | unverified | JetBrains tooling present on host (toolbox scripts on PATH); license unknown — if unavailable, mark GUI gate infrastructure-blocked and continue capability work |
| DBeaver | unverified | not yet located on host |
