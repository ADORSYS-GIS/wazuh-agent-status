//! Read-only local SCA (`queue/sca/db/sca.db`) compliance reader.
//!
//! Reads the Wazuh v5 agent SQLite database in read-only mode and maps only the
//! company baseline policies (`adorsys_baseline_*`) into the compliance model
//! shared with the desktop client. See ADR-0010.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Prefix of company baseline SCA policy IDs.
pub const BASELINE_POLICY_PREFIX: &str = "adorsys_baseline_";

/// Category for baseline checks that are not in the gateway profiles.
const OTHER_CATEGORY: &str = "Other";

const LINUX_CATEGORY_ORDER: &[&str] = &[
    "User account separation",
    "SSH hardening",
    "Prohibited software",
    "Disk encryption",
    "Operating system and updates",
    "System integrity",
    OTHER_CATEGORY,
];

const MACOS_CATEGORY_ORDER: &[&str] = &[
    "Operating system and updates",
    "User control",
    "Software installations",
    "Endpoint Protection Measures",
    "System integrity",
    "Auditing and logging",
    "Password policy",
    OTHER_CATEGORY,
];

const WINDOWS_CATEGORY_ORDER: &[&str] = &[
    "Operating system and updates",
    "User control",
    "Endpoint Protection Measures",
    "System integrity",
    OTHER_CATEGORY,
];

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

fn category_order(os: &str) -> &'static [&'static str] {
    match os {
        "Linux" => LINUX_CATEGORY_ORDER,
        "macOS" => MACOS_CATEGORY_ORDER,
        "Windows" => WINDOWS_CATEGORY_ORDER,
        _ => &[OTHER_CATEGORY],
    }
}

/// Map a baseline check ID to its category, using the same grouping as the
/// `wazuh-gateway` compliance profiles. Unknown checks go to `Other`.
fn category_for_check(os: &str, check_id: u32) -> &'static str {
    match os {
        "Linux" => match check_id {
            90003..=90007 => "User account separation",
            90008..=90011 => "SSH hardening",
            90012 | 90013 => "Prohibited software",
            90000 => "Disk encryption",
            90001 | 90002 => "Operating system and updates",
            90014 => "System integrity",
            _ => OTHER_CATEGORY,
        },
        "macOS" => match check_id {
            90200..=90205 => "Operating system and updates",
            90206..=90208 | 90226 | 90227 => "User control",
            90209 => "Software installations",
            90210..=90218 | 90221 | 90228..=90231 => "Endpoint Protection Measures",
            90219 | 90220 | 90232 => "System integrity",
            90222 => "Auditing and logging",
            90223 | 90224 => "Password policy",
            _ => OTHER_CATEGORY,
        },
        "Windows" => match check_id {
            90101..=90105 => "Operating system and updates",
            90109..=90117 => "User control",
            90100 | 90118..=90126 => "Endpoint Protection Measures",
            90127 => "System integrity",
            _ => OTHER_CATEGORY,
        },
        _ => OTHER_CATEGORY,
    }
}

/// Normalize result casing for `Passed` and `Failed`; keep other values as-is.
fn normalize_status(result: Option<String>) -> String {
    let raw = result.unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("passed") {
        "Passed".to_string()
    } else if trimmed.eq_ignore_ascii_case("failed") {
        "Failed".to_string()
    } else {
        raw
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
            "SELECT c.id, c.name, c.result, c.rationale, c.remediation \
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
            ))
        })
        .map_err(|source| ScaError::Query {
            path: path_str.clone(),
            source,
        })?;

    let os = os_name();
    let mut grouped: HashMap<&'static str, Vec<ScaCheckResult>> = HashMap::new();
    let mut seen_checks = 0usize;

    for row in rows {
        let (id, name, result, rationale, remediation) = row.map_err(|source| ScaError::Query {
            path: path_str.clone(),
            source,
        })?;

        let check_id = numeric_check_id(&id);
        let category_name = category_for_check(&os, check_id);

        grouped
            .entry(category_name)
            .or_default()
            .push(ScaCheckResult {
                check_id,
                title: name.unwrap_or_default(),
                status: normalize_status(result),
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
    let mut categories = Vec::new();

    // Emit categories in the fixed gateway order, then any unknown keys.
    let order = category_order(&os);
    let mut ordered_names: Vec<&'static str> = order.to_vec();
    for name in grouped.keys() {
        if !ordered_names.contains(name) {
            ordered_names.push(name);
        }
    }

    for name in ordered_names {
        let Some(checks) = grouped.remove(name) else {
            continue;
        };
        let passed_count = checks.iter().filter(|c| c.status == "Passed").count();
        let failed_count = checks.iter().filter(|c| c.status == "Failed").count();
        let untested_count = checks.len().saturating_sub(passed_count + failed_count);

        total_passed += passed_count;
        total_failed += failed_count;
        total_untested += untested_count;

        let status = if failed_count > 0 {
            "Failed"
        } else if passed_count > 0 {
            "Passed"
        } else {
            "Untested"
        };
        categories.push(ScaCategory {
            name: name.to_string(),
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
        os,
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
                VALUES ('a', '90008', 'adorsys_baseline_linux', 'Ensure sshd PermitRootLogin is disabled', 'Root login is risky', 'Set PermitRootLogin no', 'Passed');
             INSERT INTO sca_check (checksum, id, policy_id, name, rationale, remediation, result)
                VALUES ('b', '90004', 'adorsys_baseline_linux', 'Ensure access to the su command is restricted', 'Restrict su access', 'Update /etc/pam.d/su', 'Failed');
             INSERT INTO sca_check (checksum, id, policy_id, name, rationale, remediation, result)
                VALUES ('c', '90000', 'adorsys_baseline_linux', 'Ensure Full Disk Encryption Is Enabled', 'Protects data at rest', 'Enable encryption', 'Not applicable');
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
        assert_eq!(report.categories.len(), 3);
        let names: Vec<_> = report.categories.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "User account separation",
                "SSH hardening",
                "Disk encryption"
            ]
        );
        assert!(report.categories.iter().all(|c| c.checks.len() == 1));
        assert!(
            report
                .categories
                .iter()
                .flat_map(|c| c.checks.iter())
                .all(|c| c.mandatory)
        );
        let su_check = &report.categories[0].checks[0];
        assert_eq!(su_check.check_id, 90004);
        assert_eq!(
            su_check.title,
            "Ensure access to the su command is restricted"
        );
        assert_eq!(su_check.rationale, "Restrict su access");
        assert_eq!(su_check.remediation, "Update /etc/pam.d/su");
    }

    #[test]
    fn test_gateway_category_mapping_and_fixed_order() {
        assert_eq!(
            category_for_check("Linux", 90003),
            "User account separation"
        );
        assert_eq!(category_for_check("Linux", 90008), "SSH hardening");
        assert_eq!(category_for_check("Linux", 90012), "Prohibited software");
        assert_eq!(category_for_check("Linux", 90000), "Disk encryption");
        assert_eq!(
            category_for_check("Linux", 90001),
            "Operating system and updates"
        );
        assert_eq!(category_for_check("Linux", 90014), "System integrity");
        assert_eq!(category_for_check("Linux", 12345), OTHER_CATEGORY);

        assert_eq!(
            category_for_check("macOS", 90202),
            "Operating system and updates"
        );
        assert_eq!(category_for_check("macOS", 90206), "User control");
        assert_eq!(category_for_check("macOS", 90209), "Software installations");
        assert_eq!(
            category_for_check("macOS", 90210),
            "Endpoint Protection Measures"
        );
        assert_eq!(category_for_check("macOS", 90219), "System integrity");
        assert_eq!(category_for_check("macOS", 90222), "Auditing and logging");
        assert_eq!(category_for_check("macOS", 90223), "Password policy");
        assert_eq!(category_for_check("macOS", 90232), "System integrity");

        assert_eq!(
            category_for_check("Windows", 90103),
            "Operating system and updates"
        );
        assert_eq!(category_for_check("Windows", 90115), "User control");
        assert_eq!(
            category_for_check("Windows", 90118),
            "Endpoint Protection Measures"
        );
        assert_eq!(
            category_for_check("Windows", 90100),
            "Endpoint Protection Measures"
        );
        assert_eq!(category_for_check("Windows", 90127), "System integrity");

        assert_eq!(
            LINUX_CATEGORY_ORDER.first(),
            Some(&"User account separation")
        );
        assert_eq!(WINDOWS_CATEGORY_ORDER.last(), Some(&OTHER_CATEGORY));
    }

    #[test]
    fn test_unknown_check_uses_other_category_last() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("sca.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sca_policy (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE sca_check (id TEXT PRIMARY KEY, policy_id TEXT, name TEXT, result TEXT, rationale TEXT, remediation TEXT);
             INSERT INTO sca_policy VALUES ('adorsys_baseline_linux', 'Company Baseline Linux');
             INSERT INTO sca_check VALUES ('99999', 'adorsys_baseline_linux', 'Custom check', 'Passed', '', '');
             INSERT INTO sca_check VALUES ('90008', 'adorsys_baseline_linux', 'SSH check', 'Failed', '', '');",
        )
        .unwrap();
        drop(conn);

        let report = read_compliance_report(&db, "001", "laptop").unwrap();
        let names: Vec<_> = report.categories.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["SSH hardening", OTHER_CATEGORY]);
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
    fn test_all_untested_category_has_untested_status() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("sca.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sca_policy (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE sca_check (id TEXT PRIMARY KEY, policy_id TEXT, name TEXT, result TEXT, rationale TEXT, remediation TEXT);
             INSERT INTO sca_policy VALUES ('adorsys_baseline_linux', 'Company Baseline Linux');
             INSERT INTO sca_check VALUES ('90001', 'adorsys_baseline_linux', 'Updates pending', 'Not applicable', '', '');
             INSERT INTO sca_check VALUES ('90002', 'adorsys_baseline_linux', 'Restart recent', 'Not run', '', '');",
        )
        .unwrap();
        drop(conn);

        let report = read_compliance_report(&db, "001", "laptop").unwrap();
        assert_eq!(report.categories.len(), 1);
        let category = &report.categories[0];
        assert_eq!(category.name, "Operating system and updates");
        assert_eq!(category.status, "Untested");
        assert_eq!(category.passed_count, 0);
        assert_eq!(category.failed_count, 0);
        assert_eq!(category.untested_count, 2);
        assert_eq!(category.checks[0].status, "Not applicable");
        assert_eq!(category.checks[1].status, "Not run");
    }

    #[test]
    fn test_result_casing_is_normalized() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("sca.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sca_policy (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE sca_check (id TEXT PRIMARY KEY, policy_id TEXT, name TEXT, result TEXT, rationale TEXT, remediation TEXT);
             INSERT INTO sca_policy VALUES ('adorsys_baseline_linux', 'Company Baseline Linux');
             INSERT INTO sca_check VALUES ('90008', 'adorsys_baseline_linux', 'SSH root login', 'passed', '', '');
             INSERT INTO sca_check VALUES ('90009', 'adorsys_baseline_linux', 'SSH empty passwords', ' FAILED ', '', '');",
        )
        .unwrap();
        drop(conn);

        let report = read_compliance_report(&db, "001", "laptop").unwrap();
        let category = &report.categories[0];
        assert_eq!(category.name, "SSH hardening");
        assert_eq!(category.status, "Failed");
        assert_eq!(category.passed_count, 1);
        assert_eq!(category.failed_count, 1);
        assert_eq!(category.untested_count, 0);
        assert_eq!(category.checks[0].status, "Passed");
        assert_eq!(category.checks[1].status, "Failed");
    }

    #[test]
    fn test_numeric_check_id_hash_is_stable() {
        assert_eq!(numeric_check_id("42"), 42);
        assert_eq!(numeric_check_id("abc"), numeric_check_id("abc"));
        assert_ne!(numeric_check_id("abc"), numeric_check_id("abd"));
    }
}
