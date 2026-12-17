//! Read-only local SCA (`queue/sca/db/sca.db`) compliance reader.
//!
//! Reads the Wazuh v5 agent SQLite database in read-only mode and maps only the
//! company baseline policies (`adorsys_baseline_*`) into the compliance model
//! shared with the desktop client. See ADR-0010.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Prefix of company baseline SCA policy IDs.
pub const BASELINE_POLICY_PREFIX: &str = "adorsys_baseline_";

#[derive(Error, Debug)]
pub enum ScaError {
    #[error("SCA database not found: {0}")]
    NotFound(String),
    #[error("Cannot read SCA database {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: rusqlite::Error,
    },
    #[error("Cannot query SCA database {path}: {source}")]
    Query {
        path: String,
        #[source]
        source: rusqlite::Error,
    },
    #[error("No company baseline SCA results found in {0}")]
    NoBaseline(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScaCheckResult {
    pub check_id: u32,
    pub title: String,
    pub status: String,
    pub mandatory: bool,
    pub rationale: String,
    pub remediation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScaCategory {
    pub name: String,
    pub status: String,
    pub passed_count: usize,
    pub failed_count: usize,
    pub untested_count: usize,
    pub checks: Vec<ScaCheckResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScaReport {
    pub agent_id: String,
    pub agent_name: String,
    pub os: String,
    pub score: u32,
    pub compliance_status: String,
    pub total_passed_count: usize,
    pub total_failed_count: usize,
    pub total_untested_count: usize,
    pub categories: Vec<ScaCategory>,
}

fn os_name() -> String {
    if cfg!(target_os = "windows") {
        "Windows".to_string()
    } else if cfg!(target_os = "macos") {
        "macOS".to_string()
    } else {
        "Linux".to_string()
    }
}

/// Convert a text check ID into a stable numeric ID for the UI model.
fn numeric_check_id(id: &str) -> u32 {
    if let Ok(n) = id.trim().parse::<u32>() {
        return n;
    }
    // FNV-1a 32-bit hash for non-numeric IDs.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn read_only_connection(db_path: &Path) -> Result<Connection, ScaError> {
    let path_str = db_path.display().to_string();
    if !db_path.exists() {
        return Err(ScaError::NotFound(path_str));
    }

    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|source| ScaError::Open {
        path: path_str.clone(),
        source,
    })?;

    // Enforce read-only access at the SQL level too.
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|source| ScaError::Open {
            path: path_str,
            source,
        })?;

    Ok(conn)
}

/// Read the filtered company baseline compliance report from `db_path`.
pub fn read_compliance_report(
    db_path: &Path,
    agent_id: &str,
    agent_name: &str,
) -> Result<ScaReport, ScaError> {
    let path_str = db_path.display().to_string();
    let conn = read_only_connection(db_path)?;

    let glob_pattern = format!("{BASELINE_POLICY_PREFIX}*");
    let mut stmt = conn
        .prepare(
            "SELECT c.id, c.name, c.result, c.rationale, c.remediation, \
                    c.policy_id, p.name \
             FROM sca_check c \
             JOIN sca_policy p ON p.id = c.policy_id \
             WHERE c.policy_id GLOB ?1 \
             ORDER BY c.policy_id, c.id",
        )
        .map_err(|source| ScaError::Query {
            path: path_str.clone(),
            source,
        })?;

    let rows = stmt
        .query_map(params![glob_pattern], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(|source| ScaError::Query {
            path: path_str.clone(),
            source,
        })?;

    // Group checks by category name; BTreeMap orders categories by name.
    let mut grouped: BTreeMap<String, Vec<ScaCheckResult>> = BTreeMap::new();
    let mut seen_checks = 0usize;

    for row in rows {
        let (id, name, result, rationale, remediation, policy_id, policy_name) =
            row.map_err(|source| ScaError::Query {
                path: path_str.clone(),
                source,
            })?;

        let category_name = policy_name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| policy_id.clone());

        grouped
            .entry(category_name)
            .or_default()
            .push(ScaCheckResult {
                check_id: numeric_check_id(&id),
                title: name.unwrap_or_default(),
                status: result.unwrap_or_default(),
                mandatory: true,
                rationale: rationale.unwrap_or_default(),
                remediation: remediation.unwrap_or_default(),
            });
        seen_checks += 1;
    }

    if seen_checks == 0 {
        return Err(ScaError::NoBaseline(path_str));
    }

    let mut total_passed = 0usize;
    let mut total_failed = 0usize;
    let mut total_untested = 0usize;
    let mut categories = Vec::with_capacity(grouped.len());

    for (name, checks) in grouped {
        let passed_count = checks
            .iter()
            .filter(|c| c.status.eq_ignore_ascii_case("passed"))
            .count();
        let failed_count = checks
            .iter()
            .filter(|c| c.status.eq_ignore_ascii_case("failed"))
            .count();
        let untested_count = checks.len().saturating_sub(passed_count + failed_count);

        total_passed += passed_count;
        total_failed += failed_count;
        total_untested += untested_count;

        let status = if failed_count > 0 { "Failed" } else { "Passed" };
        categories.push(ScaCategory {
            name,
            status: status.to_string(),
            passed_count,
            failed_count,
            untested_count,
            checks,
        });
    }

    let evaluated = total_passed + total_failed;
    let score = if evaluated == 0 {
        0
    } else {
        ((total_passed as f64 / evaluated as f64) * 100.0).round() as u32
    };
    let compliance_status = if total_failed == 0 {
        "compliant"
    } else {
        "non-compliant"
    };

    Ok(ScaReport {
        agent_id: agent_id.to_string(),
        agent_name: agent_name.to_string(),
        os: os_name(),
        score,
        compliance_status: compliance_status.to_string(),
        total_passed_count: total_passed,
        total_failed_count: total_failed,
        total_untested_count: total_untested,
        categories,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::tempdir;

    fn create_sca_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sca_policy (
                id TEXT PRIMARY KEY,
                name TEXT,
                file TEXT,
                description TEXT,
                refs TEXT
            );
            CREATE TABLE sca_check (
                checksum TEXT NOT NULL,
                id TEXT PRIMARY KEY,
                policy_id TEXT REFERENCES sca_policy(id),
                name TEXT,
                description TEXT,
                rationale TEXT,
                remediation TEXT,
                refs TEXT,
                result TEXT DEFAULT 'Not run',
                reason TEXT,
                condition TEXT,
                compliance TEXT,
                mitre TEXT,
                rules TEXT,
                regex_type TEXT DEFAULT 'pcre2',
                version INTEGER NOT NULL DEFAULT 1,
                sync INTEGER NOT NULL DEFAULT 0
            );",
        )
        .unwrap();

        conn.execute_batch(
            "INSERT INTO sca_policy (id, name) VALUES ('adorsys_baseline_linux', 'Company Baseline Linux');
             INSERT INTO sca_policy (id, name) VALUES ('cis_debian10', 'CIS Debian 10');
             INSERT INTO sca_check (checksum, id, policy_id, name, rationale, remediation, result)
                VALUES ('a', '1001', 'adorsys_baseline_linux', 'Ensure firewall is enabled', 'Firewall protects the host', 'Enable ufw', 'Passed');
             INSERT INTO sca_check (checksum, id, policy_id, name, rationale, remediation, result)
                VALUES ('b', '1002', 'adorsys_baseline_linux', 'Ensure SSH root login is disabled', 'Root login is risky', 'Set PermitRootLogin no', 'Failed');
             INSERT INTO sca_check (checksum, id, policy_id, name, rationale, remediation, result)
                VALUES ('c', '1003', 'adorsys_baseline_linux', 'Ensure disk encryption', 'Protects data at rest', 'Enable encryption', 'Not applicable');
             INSERT INTO sca_check (checksum, id, policy_id, name, rationale, remediation, result)
                VALUES ('d', '9001', 'cis_debian10', 'CIS check that must be hidden', 'Rationale', 'Remediation', 'Failed');",
        )
        .unwrap();
    }

    #[test]
    fn test_reads_only_baseline_checks_and_computes_report() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("sca.db");
        create_sca_db(&db);

        let report = read_compliance_report(&db, "001", "laptop").unwrap();
        assert_eq!(report.agent_id, "001");
        assert_eq!(report.agent_name, "laptop");
        assert_eq!(report.total_passed_count, 1);
        assert_eq!(report.total_failed_count, 1);
        assert_eq!(report.total_untested_count, 1);
        assert_eq!(report.score, 50);
        assert_eq!(report.compliance_status, "non-compliant");
        assert_eq!(report.categories.len(), 1);
        assert_eq!(report.categories[0].name, "Company Baseline Linux");
        assert_eq!(report.categories[0].checks.len(), 3);
        assert!(report.categories[0].checks.iter().all(|c| c.mandatory));
        assert_eq!(report.categories[0].checks[0].check_id, 1001);
        assert_eq!(
            report.categories[0].checks[0].rationale,
            "Firewall protects the host"
        );
        assert_eq!(report.categories[0].checks[0].remediation, "Enable ufw");
    }

    #[test]
    fn test_connection_is_read_only() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("sca.db");
        create_sca_db(&db);

        let conn = read_only_connection(&db).unwrap();
        let res = conn.execute("DELETE FROM sca_check", []);
        assert!(res.is_err(), "read-only connection must reject writes");
    }

    #[test]
    fn test_missing_database_returns_clear_error() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("missing.db");
        let err = read_compliance_report(&db, "001", "laptop").unwrap_err();
        assert!(matches!(err, ScaError::NotFound(_)));
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn test_no_baseline_rows_returns_error() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("sca.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sca_policy (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE sca_check (id TEXT PRIMARY KEY, policy_id TEXT, name TEXT, result TEXT, rationale TEXT, remediation TEXT);
             INSERT INTO sca_policy VALUES ('cis_debian10', 'CIS');
             INSERT INTO sca_check VALUES ('1', 'cis_debian10', 'Other check', 'Passed', '', '');",
        )
        .unwrap();
        drop(conn);

        let err = read_compliance_report(&db, "001", "laptop").unwrap_err();
        assert!(matches!(err, ScaError::NoBaseline(_)));
    }

    #[test]
    fn test_numeric_check_id_hash_is_stable() {
        assert_eq!(numeric_check_id("42"), 42);
        assert_eq!(numeric_check_id("abc"), numeric_check_id("abc"));
        assert_ne!(numeric_check_id("abc"), numeric_check_id("abd"));
    }
}
