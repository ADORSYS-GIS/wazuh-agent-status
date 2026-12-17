# ADR-0010: Read Filtered Company Baseline SCA Results from Local `sca.db`

> We remove all `wazuh-gateway` integration from `wazuh-agent-status` and read `queue/sca/db/sca.db` locally in read-only mode from the Rust server, serving only the company baseline SCA (`adorsys_baseline_*`) over local IPC to the desktop client.

## Metadata

| Field             | Value                                                                                                    |
| :---------------- | :------------------------------------------------------------------------------------------------------- |
| **Document ID**   | ADR-0010                                                                                                 |
| **Status**        | `Accepted`                                                                                               |
| **Date**          | 2026-12-17                                                                                               |
| **Deciders**      | Wazuh maintainers                                                                                        |
| **Governs**       | `wazuh-agent-status-rust-server` (`config.rs`, `sca.rs`, `server.rs`), `wazuh-agent-status-rust-client` |
| **Amends**        | N/A                                                                                                      |
| **Amended by**    | N/A                                                                                                      |
| **Supersedes**    | N/A                                                                                                      |
| **Superseded by** | N/A                                                                                                      |

## Context

`wazuh-agent-status` currently gets Security Configuration Assessment (SCA) compliance results by calling `wazuh-gateway` over HTTPS. The client Tauri backend computes HMAC-SHA256 headers with the agent key and requests `GET {gateway_url}/agents/{agent_id}/compliance`.

This design no longer works:

1. **Wazuh v5.0 removed the Manager REST `/sca` endpoints.** `GET /sca/{agent_id}` and `GET /sca/{agent_id}/checks/{policy_id}` return `HTTP 404`, so the gateway compliance requests fail with `500/502`.
2. **All endpoints get a fresh Wazuh v5 installation.** There is no v4 fleet that needs `wazuh-gateway`. Keeping the gateway client, HMAC signing, and agent key broadcast adds network and VPN dependencies for no benefit.
3. **Only the company baseline must be shown.** `queue/sca/db/sca.db` stores every SCA policy scanned on the endpoint, including full CIS benchmarks. The Compliance view must show only the company baseline policy (`adorsys_baseline_{linux,macos,windows}`).

Wazuh v5 stores SCA results in a local SQLite database at `queue/sca/db/sca.db`:

- Linux: `/var/ossec/queue/sca/db/sca.db`
- macOS: `/Library/Ossec/queue/sca/db/sca.db`
- Windows: `C:\Program Files (x86)\ossec-agent\queue\sca\db\sca.db`

The schema is `sca_policy (id, name, file, description, refs)` and `sca_check (checksum, id, policy_id, name, description, rationale, remediation, refs, result, reason, condition, compliance, mitre, rules, regex_type, version, sync)`. `sca_check.policy_id` references `sca_policy.id`. `result` is one of `Passed`, `Failed`, `Not applicable`, `Not run`.

The deciding forces are: remove the gateway dependency completely, work offline without network or VPN, keep reading of privileged agent files in the server service, and show only the company baseline checks.

## Decision

1. **Remove all `wazuh-gateway` integration** from `wazuh-agent-status`: `gateway_url`, `WAZUH_GATEWAY_URL`, `gateway_http_client`, `compute_hmac_proof`, `generate_nonce`, the `hmac`/`sha2`/`hex` client dependencies, the `agent_key` broadcast, and `grace_remaining_days`. `reqwest` stays because the client AI module uses it.
2. **Read `queue/sca/db/sca.db` locally from `wazuh-agent-status-rust-server`** with `rusqlite` in read-only mode (`SQLITE_OPEN_READ_ONLY` and `PRAGMA query_only = ON`). The server service user has read access to the database on Linux and macOS (`wazuh` user), and runs as `LocalSystem` on Windows. The server resolves the path in `AgentPaths` for Linux, macOS, and Windows.
3. **Serve the filtered report over local IPC.** The server resolves the `get-compliance` TCP command (`127.0.0.1:50505`). It returns `COMPLIANCE_REPORT: {json}` or `ERROR: {message}`. The client `fetch_compliance` command queries this local socket instead of HTTPS. The browser check for a connected agent is removed so the view loads while offline.
4. **Filter to the company baseline only.** The query joins `sca_check` to `sca_policy` and filters with `policy_id GLOB 'adorsys_baseline_*'` (so `_` is a literal underscore, not a wildcard). Non-baseline policies and checks are not returned.

### Mapping to the compliance model

- **Check**: `id` -> `check_id` (non-numeric IDs use a stable numeric hash), `name` -> `title`, `result` -> `status`, `rationale` and `remediation` -> check text. `result` passes through unchanged (`Passed`, `Failed`, `Not applicable`, `Not run`).
- **Mandatory**: `sca.db` has no mandatory column. Every check in the company baseline policy is mandatory.
- **Category**: `sca.db` has no category column. The server maps each baseline check ID to the same category names and fixed order as the `wazuh-gateway` compliance profiles, using a static per-OS table in `sca.rs`. Checks with no gateway rule (the Company Root CA check `90014`, `90232`, `90127`) go to `System integrity`. Unknown check IDs go to `Other` at the end of the list.
- **Counts**: `Passed` checks count as passed, `Failed` checks count as failed, and all other results (`Not applicable`, `Not run`) count as untested.
- **Score**: `round(passed / (passed + failed) * 100)`, or `0` when `passed + failed == 0`. Untested checks are excluded.
- **Compliance status**: `compliant` when there are no failed mandatory checks, otherwise `non-compliant`.
- **Missing or unreadable database**: the server returns a clear `ERROR` message. The UI shows its error state with Retry and does not crash.
- **No baseline rows**: the server returns a clear error so the UI shows an empty-state message, not a false 100% score.

## Options considered

| Option                                                             | Verdict  | Why (one line)                                                              |
| :----------------------------------------------------------------- | :------- | :-------------------------------------------------------------------------- |
| Read local `sca.db` in server, filter `adorsys_baseline_*`, use IPC | Adopted  | Works offline, removes gateway, and shows only company baseline checks.     |
| Keep `wazuh-gateway` for all endpoints                              | Rejected | Broken in Wazuh v5 (404 `/sca`) and adds network/VPN dependency.           |
| Read `sca.db` directly from the Tauri client                        | Rejected | The client runs as the desktop user and cannot reliably read agent files.   |
| Fetch from OpenSearch                                               | Rejected | Needs credentials on endpoints and keeps a network/VPN dependency.          |

## Consequences

**Not part of this decision:** changes to the local Wazuh SCA policy files, removing the upstream gateway repository or Helm chart, and displaying SCA policies other than the company baseline.

### Impact

**Benefits**

- Compliance results load offline, without network or VPN.
- No gateway configuration, HMAC signing, or agent key broadcast remains in the client.
- Only company baseline checks are shown, regardless of other policies in `sca.db`.

**Costs**

- The server adds a `rusqlite` dependency (bundled SQLite).
- The mapping assumes every baseline check is mandatory. Categories come from a static check-ID table in `sca.rs` that must stay in sync with the baseline policy files. A richer mapping needs a policy metadata source.

**Risks**

- A future Wazuh release could change the internal `sca.db` schema. The read is isolated in one module (`sca.rs`) and fails with a clear error.
- The database may be locked briefly during a scan. Read-only connections use SQLite's normal read locking and do not write.

### Done when

- [x] ADR-0010 is registered in `docs/adr/README.md`.
- [x] Server reads `queue/sca/db/sca.db` read-only on Linux, macOS, and Windows and filters to `adorsys_baseline_*`.
- [x] Client fetches compliance over local IPC and shows only baseline checks without gateway calls.
- [x] Compliance view loads while the endpoint is disconnected from network and VPN.
- [x] All `wazuh-gateway` references are removed from the client and server.
- [x] Server `cargo test`, client `cargo test`, `npm test`, and `npm run build` pass.

Note: fresh Wazuh v5 file ownership and permissions for `sca.db` (and `-wal`/`-shm` files created on first scan) are not yet verified on a live endpoint.

### Revisit when

- Wazuh changes the `sca.db` schema.
- Categories or per-check mandatory flags must be configurable instead of derived, or baseline check IDs change.
- The company baseline needs a different policy ID pattern.

## Rollback

Revert the commit that introduces `sca.rs`, the `get-compliance` IPC command, and the client IPC switch. Restore `gateway_url`, the HMAC dependencies, and the agent key broadcast if a gateway is available again.

## Evidence

| Claim                                               | Where                                                                                                   |
| :-------------------------------------------------- | :------------------------------------------------------------------------------------------------------ |
| Wazuh v5 SCA SQLite schema (`sca_policy`, `sca_check`) | [Wazuh database schema](https://github.com/wazuh/wazuh/blob/main/docs/ref/modules/sca/database-schema.md) |
| `/sca` Manager endpoints removed in v5              | ADR on `origin/docs/adr-005-sca-compliance-v5`                                                          |
| Client gateway call to remove                       | `wazuh-agent-status-rust-client/src-tauri/src/commands/mod.rs`                                          |

## References

- [Wazuh SCA database schema](https://github.com/wazuh/wazuh/blob/main/docs/ref/modules/sca/database-schema.md)
- [ADR-0006: Unify SCA Compliance Views](0006-unify-sca-compliance-views.md)
- [ADR template](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/template.md)
- [ADR writing guide](https://github.com/ADORSYS-GIS/wazuh/blob/main/docs/adr/GUIDE.md)

## Solution implementation

| Kind   | Tracking | Status   | What it covers                                                        |
| :----- | :------- | :------- | :-------------------------------------------------------------------- |
| Branch | `refactor/local-sca-sqlite` | In progress | Local read-only `sca.db` reader, IPC command, gateway removal |
