//! Cron expression helpers (5-field NAS style).

use std::str::FromStr;

use chrono::{DateTime, Local};
use cron::Schedule;

/// Expands a 5-field expression to the 6-field form used by the scheduler.
pub fn normalize(expr: &str) -> String {
    let expr = expr.trim();
    let fields = expr.split_whitespace().count();
    if fields == 5 {
        format!("0 {expr}")
    } else {
        expr.to_string()
    }
}

pub fn validate_cron(expr: &str) -> Result<(), String> {
    if expr.trim().is_empty() {
        return Err("Cron 表达式不能为空".to_string());
    }
    Schedule::from_str(&normalize(expr))
        .map(|_| ())
        .map_err(|error| format!("Cron 表达式无效：{error}"))
}

pub fn get_next_runs(expr: &str, count: usize) -> Result<Vec<DateTime<Local>>, String> {
    let schedule = Schedule::from_str(&normalize(expr))
        .map_err(|error| format!("Cron 表达式无效：{error}"))?;
    Ok(schedule.upcoming(Local).take(count.max(1)).collect())
}

pub fn get_next_run(expr: &str) -> Result<DateTime<Local>, String> {
    get_next_runs(expr, 1)?
        .into_iter()
        .next()
        .ok_or_else(|| "无法计算下一次执行时间".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_standard_expressions() {
        assert!(validate_cron("30 1 * * *").is_ok());
        assert!(validate_cron("0 */6 * * *").is_ok());
        assert!(validate_cron("0 2 * * 1").is_ok());
        assert!(validate_cron("bad").is_err());
        assert!(validate_cron("").is_err());
    }

    #[test]
    fn previews_five_runs_in_order() {
        let runs = get_next_runs("30 1 * * *", 5).unwrap();
        assert_eq!(runs.len(), 5);
        for pair in runs.windows(2) {
            assert!(pair[0] < pair[1]);
        }
        assert_eq!(runs[0].format("%H:%M").to_string(), "01:30");
    }

    #[test]
    fn normalizes_six_fields() {
        assert_eq!(normalize("30 1 * * *"), "0 30 1 * * *");
        assert_eq!(normalize("0 30 1 * * *"), "0 30 1 * * *");
    }
}
