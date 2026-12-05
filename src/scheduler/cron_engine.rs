//! Dynamic cron scheduler wiring `schedule_tasks` rows to the executor.

use std::{
    collections::HashMap,
    str::FromStr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use chrono::Local;
use tokio::sync::RwLock;
use tokio_cron_scheduler::{Job, JobScheduler};
use uuid::Uuid;

use crate::{
    core::{ScheduleRun, ScheduleTask},
    error::{AppError, Result},
    scheduler::{
        cron_utils::{get_next_run, normalize, validate_cron},
        executor::{ExecutionReport, TaskExecutor},
    },
    storage::schedule_repo::ScheduleRepo,
};

pub struct CronEngine {
    scheduler: Arc<JobScheduler>,
    jobs: Arc<RwLock<HashMap<String, Uuid>>>,
    tasks: Arc<ScheduleRepo>,
    executor: Arc<TaskExecutor>,
    started: AtomicBool,
}

impl std::fmt::Debug for CronEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CronEngine")
            .field("started", &self.started.load(Ordering::Relaxed))
            .finish()
    }
}

impl CronEngine {
    pub async fn new(tasks: Arc<ScheduleRepo>, executor: Arc<TaskExecutor>) -> Result<Self> {
        let scheduler = JobScheduler::new()
            .await
            .map_err(|error| AppError::internal(format!("初始化 Cron 调度器失败：{error}")))?;
        Ok(Self {
            scheduler: Arc::new(scheduler),
            jobs: Arc::new(RwLock::new(HashMap::new())),
            tasks,
            executor,
            started: AtomicBool::new(false),
        })
    }

    pub fn start(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let scheduler = self.scheduler.clone();
        tokio::spawn(async move {
            if let Err(error) = scheduler.start().await {
                tracing::error!(%error, "Cron 调度器启动失败");
            }
        });
    }

    /// Removes all registered jobs and registers every enabled task again.
    pub async fn reload(&self) -> Result<()> {
        let existing: Vec<Uuid> = {
            let jobs = self.jobs.read().await;
            jobs.values().copied().collect()
        };
        for id in existing {
            let _ = self.scheduler.remove(&id).await;
        }
        self.jobs.write().await.clear();

        let tasks = self.tasks.list_enabled().await?;
        for task in tasks {
            if let Err(error) = self.register(&task).await {
                tracing::warn!(task = %task.name, %error, "注册定时任务失败");
            }
        }
        Ok(())
    }

    pub async fn register(&self, task: &ScheduleTask) -> Result<bool> {
        let expression = normalize(&task.cron);
        if let Err(error) = validate_cron(&expression) {
            tracing::warn!(task = %task.name, %error, "Cron 表达式无法解析");
            return Ok(false);
        }

        let next = get_next_run(&expression).ok();
        let _ = self
            .tasks
            .update_run_times(&task.id.to_string(), task.last_run_at, next)
            .await;

        let repo = self.tasks.clone();
        let executor = self.executor.clone();
        let scheduled = task.clone();
        let expr = expression.clone();
        let job = Job::new_async_tz(expression.as_str(), Local, move |_id, _scheduler| {
            let repo = repo.clone();
            let executor = executor.clone();
            let task = scheduled.clone();
            let expr = expr.clone();
            Box::pin(async move {
                let _ = execute_and_record(repo, executor, task, expr).await;
            })
        })
        .map_err(|error| AppError::bad_request(format!("创建定时任务失败：{error}")))?;

        let job_id = self
            .scheduler
            .add(job)
            .await
            .map_err(|error| AppError::internal(format!("注册定时任务失败：{error}")))?;
        self.jobs.write().await.insert(task.id.to_string(), job_id);
        Ok(true)
    }

    pub async fn unregister(&self, task_id: &str) {
        let job_id = self.jobs.write().await.remove(task_id);
        if let Some(job_id) = job_id {
            let _ = self.scheduler.remove(&job_id).await;
        }
    }

    /// Manual "run now" from the UI.
    pub async fn run_now(&self, task_id: &str) -> Result<ExecutionReport> {
        let task = self
            .tasks
            .get(task_id)
            .await?
            .ok_or_else(|| AppError::NotFound("定时任务不存在".to_string()))?;
        let expression = normalize(&task.cron);
        execute_and_record(self.tasks.clone(), self.executor.clone(), task, expression).await
    }
}

pub async fn execute_and_record(
    repo: Arc<ScheduleRepo>,
    executor: Arc<TaskExecutor>,
    task: ScheduleTask,
    expression: String,
) -> Result<ExecutionReport> {
    let started_at = Local::now();
    let mut run = ScheduleRun::new(&task);
    run.started_at = started_at;
    if let Err(error) = repo.insert_run(&run).await {
        tracing::warn!(%error, "写入定时任务运行记录失败");
    }

    let result = executor.execute(&task).await;
    run.finished_at = Some(Local::now());
    match &result {
        Ok(report) => {
            run.success = true;
            run.message = report.message.clone();
            run.downloaded = report.downloaded;
            run.skipped = report.skipped;
            run.failed = report.failed;
        }
        Err(error) => {
            run.success = false;
            run.message = error.to_string();
        }
    }
    if let Err(error) = repo.update_run(&run).await {
        tracing::warn!(%error, "更新定时任务运行记录失败");
    }
    let next = get_next_run(&expression).ok();
    if let Err(error) = repo
        .update_run_times(&task.id.to_string(), Some(started_at), next)
        .await
    {
        tracing::warn!(%error, "更新定时任务时间失败");
    }

    match result {
        Ok(report) => Ok(report),
        Err(error) => {
            tracing::error!(task = %task.name, %error, "定时任务执行失败");
            Err(error)
        }
    }
}

/// Parses a UUID string or returns a bad request error.
pub fn parse_task_id(id: &str) -> Result<String> {
    Uuid::from_str(id)
        .map(|uuid| uuid.to_string())
        .map_err(|_| AppError::bad_request("无效的任务 ID"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_task_ids() {
        let id = Uuid::new_v4();
        assert_eq!(parse_task_id(&id.to_string()).unwrap(), id.to_string());
        assert!(parse_task_id("nope").is_err());
    }
}
