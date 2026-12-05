//! LX source metadata, versions and health testing models.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::core::quality::Quality;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Built-in official provider (Netease / QQ).
    Official,
    /// Imported from the pdone repository.
    Repo,
    /// Imported manually from a file / URL / pasted code.
    Custom,
}

impl SourceKind {
    pub fn key(self) -> &'static str {
        match self {
            SourceKind::Official => "official",
            SourceKind::Repo => "repo",
            SourceKind::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Official => "官方源",
            SourceKind::Repo => "仓库源",
            SourceKind::Custom => "自定义源",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Unknown,
    Available,
    Degraded,
    Unavailable,
    Disabled,
}

impl SourceStatus {
    pub fn key(self) -> &'static str {
        match self {
            SourceStatus::Unknown => "unknown",
            SourceStatus::Available => "available",
            SourceStatus::Degraded => "degraded",
            SourceStatus::Unavailable => "unavailable",
            SourceStatus::Disabled => "disabled",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SourceStatus::Unknown => "未测试",
            SourceStatus::Available => "可用",
            SourceStatus::Degraded => "降级可用",
            SourceStatus::Unavailable => "不可用",
            SourceStatus::Disabled => "已禁用",
        }
    }

    pub fn is_usable(self) -> bool {
        matches!(self, SourceStatus::Available | SourceStatus::Degraded)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LxSource {
    /// Repository directory name or custom slug.
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub homepage: Option<String>,
    pub kind: SourceKind,
    pub status: SourceStatus,
    pub supported_qualities: Vec<Quality>,
    pub script_path: String,
    pub script_hash: String,
    pub is_enabled: bool,
    pub last_tested_at: Option<DateTime<Local>>,
    pub last_score: Option<f64>,
    pub consecutive_failures: u32,
    pub priority: i32,
    pub created_at: DateTime<Local>,
    pub updated_at: DateTime<Local>,
}

impl LxSource {
    pub fn is_usable(&self) -> bool {
        self.is_enabled && self.status.is_usable()
    }

    pub fn qualities_label(&self) -> String {
        if self.supported_qualities.is_empty() {
            "未知".to_string()
        } else {
            self.supported_qualities
                .iter()
                .map(|quality| quality.short_label())
                .collect::<Vec<_>>()
                .join(" / ")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LxSourceVersion {
    pub id: i64,
    pub source_id: String,
    pub version: String,
    pub script_path: String,
    pub script_hash: String,
    pub score: Option<f64>,
    pub passed: bool,
    pub is_current: bool,
    pub note: String,
    pub created_at: DateTime<Local>,
    pub tested_at: Option<DateTime<Local>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthDimension {
    pub name: String,
    pub weight: f64,
    pub score: f64,
    pub passed: bool,
    pub detail: String,
}

/// Result of the LX source availability test.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthReport {
    pub source_id: String,
    pub init_ok: bool,
    pub search_ok: bool,
    pub search_success_rate: f64,
    pub url_320_rate: f64,
    pub url_lossless_rate: f64,
    pub avg_latency_ms: u64,
    pub score: f64,
    pub passed: bool,
    pub dimensions: Vec<HealthDimension>,
    pub error: Option<String>,
    pub tested_at: DateTime<Local>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ManualTestReport {
    pub source_id: String,
    pub source_name: String,
    pub mode: String,
    pub passed: bool,
    pub score: f64,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    pub tested_at: DateTime<Local>,
    pub dimensions: Vec<HealthDimension>,
}

/// One target song selected for an all-source matrix test.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceTestTarget {
    pub platform: String,
    pub keyword: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceMatrixCell {
    pub target: String,
    pub status: String,
    pub quality: Option<Quality>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceMatrixRow {
    pub source_id: String,
    pub source_name: String,
    pub enabled: bool,
    pub usable: bool,
    pub best_quality: Option<Quality>,
    pub score: f64,
    pub elapsed_ms: u64,
    pub error: Option<String>,
    pub cells: Vec<SourceMatrixCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceTestMatrix {
    pub targets: Vec<String>,
    pub rows: Vec<SourceMatrixRow>,
    pub created_at: DateTime<Local>,
    pub usable: usize,
    pub total: usize,
}

impl HealthReport {
    pub fn failed(source_id: impl Into<String>, error: impl Into<String>, elapsed_ms: u64) -> Self {
        let source_id = source_id.into();
        let error = error.into();
        Self {
            source_id,
            init_ok: false,
            search_ok: false,
            search_success_rate: 0.0,
            url_320_rate: 0.0,
            url_lossless_rate: 0.0,
            avg_latency_ms: elapsed_ms,
            score: 0.0,
            passed: false,
            dimensions: vec![HealthDimension {
                name: "脚本初始化".to_string(),
                weight: 0.0,
                score: 0.0,
                passed: false,
                detail: error.clone(),
            }],
            error: Some(error),
            tested_at: Local::now(),
        }
    }

    /// Computes the weighted score following the documented rubric:
    /// search 30%, 320k 25%, lossless 25%, latency 20%. Script init is a veto.
    pub fn evaluate(
        source_id: impl Into<String>,
        init_ok: bool,
        search_success_rate: f64,
        url_320_rate: f64,
        url_lossless_rate: f64,
        avg_latency_ms: u64,
        min_search_rate: f64,
    ) -> Self {
        let latency_score = if avg_latency_ms < 3_000 {
            100.0
        } else if avg_latency_ms < 8_000 {
            70.0
        } else if avg_latency_ms < 15_000 {
            30.0
        } else {
            0.0
        };

        let search_passed = search_success_rate >= min_search_rate;
        let url_320_passed = url_320_rate >= 0.8;
        let lossless_passed = url_lossless_rate >= 0.6;

        let dimensions = vec![
            HealthDimension {
                name: "脚本初始化".to_string(),
                weight: 0.0,
                score: if init_ok { 100.0 } else { 0.0 },
                passed: init_ok,
                detail: if init_ok {
                    "脚本成功触发 inited".to_string()
                } else {
                    "脚本初始化失败".to_string()
                },
            },
            HealthDimension {
                name: "搜索功能".to_string(),
                weight: 0.30,
                score: search_success_rate * 100.0,
                passed: search_passed,
                detail: format!("搜索成功率 {:.0}%", search_success_rate * 100.0),
            },
            HealthDimension {
                name: "320k 链接".to_string(),
                weight: 0.25,
                score: url_320_rate * 100.0,
                passed: url_320_passed,
                detail: format!("成功率 {:.0}%", url_320_rate * 100.0),
            },
            HealthDimension {
                name: "无损链接".to_string(),
                weight: 0.25,
                score: url_lossless_rate * 100.0,
                passed: lossless_passed,
                detail: format!("成功率 {:.0}%", url_lossless_rate * 100.0),
            },
            HealthDimension {
                name: "响应耗时".to_string(),
                weight: 0.20,
                score: latency_score,
                passed: avg_latency_ms < 8_000,
                detail: format!("平均 {avg_latency_ms} ms"),
            },
        ];

        let score = dimensions
            .iter()
            .map(|dimension| dimension.weight * dimension.score)
            .sum::<f64>();
        // Requirement: a source is usable when at least one advertised
        // quality resolves. Failing a higher tier must not veto a working
        // 320k stream, nor should a missing search endpoint.
        let quality_passed = url_320_passed || lossless_passed;
        let passed = init_ok && quality_passed;

        Self {
            source_id: source_id.into(),
            init_ok,
            search_ok: search_passed,
            search_success_rate,
            url_320_rate,
            url_lossless_rate,
            avg_latency_ms,
            score,
            passed,
            dimensions,
            error: None,
            tested_at: Local::now(),
        }
    }

    pub fn status(&self) -> SourceStatus {
        if !self.init_ok {
            return SourceStatus::Unavailable;
        }
        if self.passed && self.score >= 75.0 {
            SourceStatus::Available
        } else if self.passed {
            SourceStatus::Degraded
        } else {
            SourceStatus::Unavailable
        }
    }

    pub fn summary(&self) -> String {
        match &self.error {
            Some(error) => format!("测试失败：{error}"),
            None => format!(
                "评分 {:.1}，搜索 {:.0}%，320k {:.0}%，无损 {:.0}%，平均 {} ms",
                self.score,
                self.search_success_rate * 100.0,
                self.url_320_rate * 100.0,
                self.url_lossless_rate * 100.0,
                self.avg_latency_ms
            ),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SourceSyncReport {
    pub total: u32,
    pub imported: u32,
    pub updated: u32,
    pub unchanged: u32,
    pub failed: u32,
    pub messages: Vec<String>,
}

impl SourceSyncReport {
    pub fn summary(&self) -> String {
        format!(
            "共 {} 个音源：新增 {}，更新 {}，无变化 {}，失败 {}",
            self.total, self.imported, self.updated, self.unchanged, self.failed
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_scoring_follows_weights() {
        let report = HealthReport::evaluate("demo", true, 1.0, 1.0, 0.9, 2_000, 0.8);
        assert!(report.passed);
        assert!(report.score > 90.0);
        assert_eq!(report.status(), SourceStatus::Available);
    }

    #[test]
    fn init_failure_vetoes_everything() {
        let report = HealthReport::evaluate("demo", false, 1.0, 1.0, 1.0, 100, 0.8);
        assert!(!report.passed);
        assert_eq!(report.status(), SourceStatus::Unavailable);
    }

    #[test]
    fn low_search_rate_does_not_veto_working_quality() {
        let report = HealthReport::evaluate("demo", true, 0.3, 1.0, 0.0, 100, 0.8);
        assert!(report.passed);
        assert!(report.status().is_usable());
    }

    #[test]
    fn one_working_quality_is_enough() {
        let report = HealthReport::evaluate("demo", true, 0.0, 0.0, 1.0, 2_000, 0.8);
        assert!(report.passed);
        assert!(report.status().is_usable());
    }
}
