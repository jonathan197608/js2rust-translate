use serde::Serialize;

/// Aggregate scan report for the entire JS codebase.
#[derive(Debug, Serialize)]
pub struct ScanReport {
    pub total_files: usize,
    pub passed_files: usize,
    pub failed_files: usize,
    pub pass_rate: f64,

    /// Per-rule pass/fail counts
    pub rule_stats: Vec<RuleStat>,

    /// Detailed per-file results
    pub files: Vec<crate::gate::FileGateResult>,

    /// Files that passed all gates (sorted)
    pub passed_file_list: Vec<String>,

    /// Files that failed (with which rules)
    pub failed_file_list: Vec<FailedFileEntry>,
}

#[derive(Debug, Serialize)]
pub struct RuleStat {
    pub rule_id: String,
    pub rule_desc: String,
    pub passed: usize,
    pub failed: usize,
}

#[derive(Debug, Serialize)]
pub struct FailedFileEntry {
    pub file_path: String,
    pub failed_rules: Vec<String>,
    pub line_count: usize,
}

impl ScanReport {
    pub fn from_results(results: Vec<crate::gate::FileGateResult>) -> Self {
        let total = results.len();
        let passed = results.iter().filter(|r| r.passed).count();
        let failed = total - passed;
        let pass_rate = if total > 0 {
            (passed as f64 / total as f64) * 100.0
        } else {
            0.0
        };

        let rule_ids = ["G0", "G1", "G2", "G3", "G4", "G5", "G6", "G7"];
        let rule_descs = [
            "JS source must parse successfully with oxc",
            "fields used in load() must be static constants",
            "graphql/gql selection sets must be static strings",
            "property accesses should be covered by schema types",
            "no typeof expressions allowed",
            "no dynamic property keys (obj[variable])",
            "all functions must have JSDoc annotations",
            "no cross-function mutable globals (let/var at module scope)",
        ];

        let mut rule_stats = Vec::new();
        for (i, rule_id) in rule_ids.iter().enumerate() {
            let rule_pass = results
                .iter()
                .filter(|r| r.checks.iter().any(|c| c.rule_id == *rule_id && c.passed))
                .count();
            let rule_fail = total - rule_pass;
            rule_stats.push(RuleStat {
                rule_id: rule_id.to_string(),
                rule_desc: rule_descs[i].to_string(),
                passed: rule_pass,
                failed: rule_fail,
            });
        }

        let passed_file_list: Vec<String> = results
            .iter()
            .filter(|r| r.passed)
            .map(|r| r.file_path.clone())
            .collect();

        let failed_file_list: Vec<FailedFileEntry> = results
            .iter()
            .filter(|r| !r.passed)
            .map(|r| FailedFileEntry {
                file_path: r.file_path.clone(),
                failed_rules: r.failed_rules.clone(),
                line_count: r.line_count,
            })
            .collect();

        ScanReport {
            total_files: total,
            passed_files: passed,
            failed_files: failed,
            pass_rate,
            rule_stats,
            files: results,
            passed_file_list,
            failed_file_list,
        }
    }
}
