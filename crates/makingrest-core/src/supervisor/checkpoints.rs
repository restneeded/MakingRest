//! Checkpoints: tidying memory, and recording the run's state when a check passes.

use super::*;

impl<'a> Supervisor<'a> {
    pub(super) fn consolidate(&mut self) -> Result<(), SupervisorError> {
        let report = self.memory.consolidate()?;
        if !report.is_empty() {
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "consolidated", "report": format!("{report:?}")}),
            )?;
        }
        Ok(())
    }

    pub(super) fn criterion_verified(
        &mut self,
        task_id: u32,
        seq: u64,
    ) -> Result<(), SupervisorError> {
        self.state.ladder.reset();
        self.state.forbidden.clear();
        self.state.stuck.criterion_verified();
        self.consolidate()?;
        self.curate_now("a check passed")?;
        self.checkpoint(Some(task_id), seq)
    }

    /// With git checkpoints on, a folder that is not a git repository becomes one, so the
    /// checkpoints and side by side copies have one to use. A drive's top folder is left
    /// alone.
    pub(super) fn make_repo_for_checkpoints(&mut self) -> Result<(), SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        if !self.settings.git_checkpoints || is_git_repo(&workdir) {
            return Ok(());
        }
        let at_top = std::path::absolute(&workdir)
            .unwrap_or_else(|_| workdir.clone())
            .parent()
            .is_none();
        let result = if at_top {
            Err("it is the top folder of a drive".to_string())
        } else {
            init_repo(&workdir).map_err(|e| e.to_string())
        };
        let data = match &result {
            Ok(()) => json!({"action": "git_init", "path": workdir}),
            Err(e) => json!({"action": "git_init", "path": workdir, "error": e}),
        };
        self.event(EventKind::Memory, data)?;
        Ok(())
    }

    /// Records the state of the run, plus a git commit when that is turned on.
    pub(super) fn checkpoint(
        &mut self,
        task: Option<u32>,
        seq: u64,
    ) -> Result<(), SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        let tree = tree_hash(&workdir);
        let mut commit = None;
        let mut git_error = None;
        if self.settings.git_checkpoints {
            if is_git_repo(&workdir) {
                let message = match task {
                    Some(id) => format!("makingrest {}: check #{id} passed", self.run_id),
                    None => format!("makingrest {}: start", self.run_id),
                };
                match commit_checkpoint(&workdir, &message) {
                    Ok(hash) => commit = Some(hash),
                    Err(e) => git_error = Some(e.to_string()),
                }
            } else {
                git_error = Some("the working directory is not a git repository".into());
            }
        }
        let tasks: Vec<Value> = self
            .tasks
            .tasks(&self.run_id)?
            .iter()
            .map(|t| json!({"id": t.id, "status": t.status.as_str()}))
            .collect();
        let snapshot = json!({
            "step": self.steps,
            "tree_hash": tree,
            "tasks": tasks,
            "state": serde_json::to_value(&self.state).unwrap_or(Value::Null),
        });
        let id =
            self.tasks
                .add_checkpoint(&self.run_id, task, seq, &snapshot, commit.as_deref())?;
        self.event(
            EventKind::Checkpoint,
            json!({
                "step": self.steps,
                "checkpoint": id,
                "task": task,
                "tree_hash": tree,
                "git_commit": commit,
                "git_error": git_error,
            }),
        )?;
        Ok(())
    }
}
