use super::state::{TaskError, TaskState};
use std::path::PathBuf;
use tokio_rusqlite::Connection;

#[derive(Clone)]
pub struct TaskDatabase {
    conn: Connection,
}

impl TaskDatabase {
    pub async fn new(db_path: PathBuf) -> Result<Self, TaskError> {
        let conn = Connection::open(db_path)
            .await
            .map_err(|e| TaskError::Database(e.to_string()))?;

        // Initialize tables
        conn.call(|conn| -> ::rusqlite::Result<()> {
            conn.execute(
                "CREATE TABLE IF NOT EXISTS tasks (
                    id TEXT PRIMARY KEY,
                    task_type TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress_current INTEGER NOT NULL,
                    progress_total INTEGER NOT NULL,
                    progress_step INTEGER NOT NULL DEFAULT 1,
                    progress_total_steps INTEGER NOT NULL DEFAULT 1,
                    progress_detail TEXT NOT NULL,
                    error TEXT,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                )",
                [],
            )?;
            Ok(())
        })
        .await
        .map_err(|e| TaskError::Database(e.to_string()))?;
        // Migration: add columns if they don't exist
        let _ = conn
            .call(|conn| -> ::rusqlite::Result<()> {
                let _ = conn.execute("ALTER TABLE tasks ADD COLUMN context_data TEXT", []);
                let _ = conn.execute(
                    "ALTER TABLE tasks ADD COLUMN progress_step INTEGER NOT NULL DEFAULT 1",
                    [],
                );
                let _ = conn.execute(
                    "ALTER TABLE tasks ADD COLUMN progress_total_steps INTEGER NOT NULL DEFAULT 1",
                    [],
                );
                Ok(())
            })
            .await;
        // Cleanup interrupted tasks (tasks that were running or cancelling when the app was closed)
        conn.call(|conn| -> ::rusqlite::Result<()> {
            conn.execute(
                "UPDATE tasks SET status = ?1, error = ?2 WHERE status IN (?3, ?4, ?5)",
                (
                    "\"Failed\"",
                    "Task interrupted by application exit",
                    "\"Pending\"",
                    "\"Running\"",
                    "\"Paused\"",
                ),
            )?;
            conn.execute(
                "UPDATE tasks SET status = ?1, error = ?2 WHERE status = ?3",
                (
                    "\"Cancelled\"",
                    "Task cancellation interrupted by application exit",
                    "\"Cancelling\"",
                ),
            )?;
            Ok(())
        })
        .await
        .map_err(|e| TaskError::Database(e.to_string()))?;

        Ok(Self { conn })
    }

    pub async fn save_task(&self, state: &TaskState) -> Result<(), TaskError> {
        let state_clone = state.clone();
        self.conn.call(move |conn| -> ::rusqlite::Result<()> {
            conn.execute(
                "INSERT OR REPLACE INTO tasks 
                (id, task_type, status, progress_current, progress_total, progress_step, progress_total_steps, progress_detail, error, created_at, updated_at, context_data) 
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                (
                    &state_clone.id,
                    serde_json::to_string(&state_clone.task_type).unwrap_or_default(),
                    serde_json::to_string(&state_clone.status).unwrap_or_default(),
                    state_clone.progress.current as i64,
                    state_clone.progress.total as i64,
                    state_clone.progress.step as i64,
                    state_clone.progress.total_steps as i64,
                    &state_clone.progress.detail,
                    &state_clone.error,
                    state_clone.created_at,
                    state_clone.updated_at,
                    state_clone.context_data.as_ref().map(|d| serde_json::to_string(d).unwrap_or_default()),
                ),
            )?;
            Ok(())
        }).await.map_err(|e| TaskError::Database(e.to_string()))?;
        Ok(())
    }

    pub async fn load_all_tasks(&self) -> Result<Vec<TaskState>, TaskError> {
        self.conn.call(|conn| -> ::rusqlite::Result<Vec<TaskState>> {
            let mut stmt = conn.prepare(
                "SELECT id, task_type, status, progress_current, progress_total, progress_step, progress_total_steps, progress_detail, error, created_at, updated_at, context_data FROM tasks ORDER BY created_at DESC"
            )?;
            let task_iter = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let task_type_str: String = row.get(1)?;
                let status_str: String = row.get(2)?;
                let current: i64 = row.get(3)?;
                let total: i64 = row.get(4)?;
                let step: i64 = row.get(5)?;
                let total_steps: i64 = row.get(6)?;
                let detail: String = row.get(7)?;
                let error: Option<String> = row.get(8)?;
                let created_at: i64 = row.get(9)?;
                let updated_at: i64 = row.get(10)?;
                
                // Read context_data, it might be missing if older schema
                let context_data_str: Option<String> = row.get(11).unwrap_or(None);
                let context_data = context_data_str.and_then(|s| serde_json::from_str(&s).ok());

                let task_type = serde_json::from_str(&task_type_str).unwrap_or(super::state::TaskType::Generic { name: "Unknown".into() });
                let status = serde_json::from_str(&status_str).unwrap_or(super::state::TaskStatus::Failed);
                let auto_clear = matches!(task_type, super::state::TaskType::InstallMod { .. } | super::state::TaskType::InstallResourcepack { .. });

                Ok(TaskState {
                    id,
                    task_type,
                    status,
                    progress: super::state::TaskProgress {
                        current: current as u64,
                        total: total as u64,
                        step: step as u32,
                        total_steps: total_steps as u32,
                        detail,
                        speed: 0,
                        remaining_files: 0,
                        sub_tasks: Vec::new(),
                    },
                    error,
                    created_at,
                    updated_at,
                    context_data,
                    auto_clear,
                })
            })?;
            
            let mut tasks = Vec::new();
            for task in task_iter {
                tasks.push(task?);
            }
            Ok(tasks)
        }).await.map_err(|e| TaskError::Database(e.to_string()))
    }
    pub async fn get_task(&self, id: &str) -> Result<Option<TaskState>, TaskError> {
        let tasks = self.load_all_tasks().await?;
        Ok(tasks.into_iter().find(|t| t.id == id))
    }

    pub async fn clear_history(&self) -> Result<(), TaskError> {
        self.conn.call(|conn| -> ::rusqlite::Result<()> {
            conn.execute(
                "DELETE FROM tasks WHERE status IN ('\"Completed\"', '\"Failed\"', '\"Cancelled\"')",
                [],
            )?;
            Ok(())
        })
        .await
        .map_err(|e| TaskError::Database(e.to_string()))
    }

    pub async fn delete_task(&self, id: String) -> Result<(), TaskError> {
        self.conn
            .call(move |conn| -> ::rusqlite::Result<()> {
                conn.execute("DELETE FROM tasks WHERE id = ?1", (id,))?;
                Ok(())
            })
            .await
            .map_err(|e| TaskError::Database(e.to_string()))
    }

    pub async fn vacuum(&self) -> Result<(), TaskError> {
        self.conn
            .call(|conn| -> ::rusqlite::Result<()> {
                conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
                Ok(())
            })
            .await
            .map_err(|e| TaskError::Database(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::task::state::{TaskStatus, TaskType};
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_startup_cleanup_marks_cancelling_as_cancelled_and_running_as_failed() {
        let temp = tempdir().expect("tempdir");
        let db_path = temp.path().join("tasks.db");

        {
            let db = TaskDatabase::new(db_path.clone()).await.expect("open db");
            let mut running = TaskState::new(
                "running_task".to_string(),
                TaskType::Generic {
                    name: "Running".to_string(),
                },
            );
            running.status = TaskStatus::Running;
            db.save_task(&running).await.expect("save running");

            let mut pending = TaskState::new(
                "pending_task".to_string(),
                TaskType::Generic {
                    name: "Pending".to_string(),
                },
            );
            pending.status = TaskStatus::Pending;
            db.save_task(&pending).await.expect("save pending");

            let mut cancelling = TaskState::new(
                "cancelling_task".to_string(),
                TaskType::Generic {
                    name: "Cancelling".to_string(),
                },
            );
            cancelling.status = TaskStatus::Cancelling;
            db.save_task(&cancelling).await.expect("save cancelling");
        }

        // Re-open DB to trigger startup interrupted-task cleanup
        let reopened = TaskDatabase::new(db_path).await.expect("reopen db");
        assert_eq!(
            reopened.get_task("running_task").await.unwrap().unwrap().status,
            TaskStatus::Failed
        );
        assert_eq!(
            reopened.get_task("pending_task").await.unwrap().unwrap().status,
            TaskStatus::Failed
        );
        assert_eq!(
            reopened.get_task("cancelling_task").await.unwrap().unwrap().status,
            TaskStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn test_clear_history_delete_task_and_vacuum() {
        let temp = tempdir().expect("tempdir");
        let db = TaskDatabase::new(temp.path().join("tasks.db"))
            .await
            .expect("open db");

        let mk = |id: &str, status: TaskStatus| {
            let mut t = TaskState::new(
                id.to_string(),
                TaskType::Generic {
                    name: id.to_string(),
                },
            );
            t.status = status;
            t
        };

        db.save_task(&mk("done", TaskStatus::Completed)).await.unwrap();
        db.save_task(&mk("fail", TaskStatus::Failed)).await.unwrap();
        db.save_task(&mk("active", TaskStatus::Running)).await.unwrap();
        db.save_task(&mk("single", TaskStatus::Cancelled)).await.unwrap();

        db.delete_task("single".to_string()).await.unwrap();
        assert!(db.get_task("single").await.unwrap().is_none());

        db.clear_history().await.unwrap();
        assert!(db.get_task("done").await.unwrap().is_none());
        assert!(db.get_task("fail").await.unwrap().is_none());
        assert!(db.get_task("active").await.unwrap().is_some());

        db.vacuum().await.unwrap();
        assert!(db.get_task("active").await.unwrap().is_some());
    }
}
