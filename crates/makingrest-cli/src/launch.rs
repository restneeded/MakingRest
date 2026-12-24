//! Starts a planner's executors as `makingrest run` processes of their own, so several
//! can work at once with `delegate_parallel`.

use makingrest_core::parallel::{ExecutorLaunch, ExecutorProcess, Launcher, STOP_GRACE};
use makingrest_core::paths;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

pub struct ProcessLauncher {
    pub state_dir: PathBuf,
    /// The config file the planner read, so its executors read the same one.
    pub config: Option<PathBuf>,
    /// The config itself, for an executor model the person changes to during the run.
    pub models: makingrest_models::config::Config,
}

impl Launcher for ProcessLauncher {
    fn launch(&self, launch: &ExecutorLaunch) -> Result<Box<dyn ExecutorProcess>, String> {
        // The executor starts inside its worktree, so it needs the state folder in full.
        let state_dir = std::path::absolute(&self.state_dir).unwrap_or(self.state_dir.clone());
        let exe = std::env::current_exe()
            .map_err(|e| format!("could not find the makingrest program: {e}"))?;
        let run_dir = paths::run_dir(&self.state_dir, &launch.run_id);
        fs::create_dir_all(&run_dir)
            .map_err(|e| format!("could not create {}: {e}", run_dir.display()))?;
        fs::write(run_dir.join(paths::EXECUTOR_MARK), &launch.parent_run)
            .map_err(|e| format!("could not write to {}: {e}", run_dir.display()))?;
        let output = fs::File::create(run_dir.join("process.log"))
            .map_err(|e| format!("could not create the executor's output file: {e}"))?;
        let errors = output
            .try_clone()
            .map_err(|e| format!("could not create the executor's output file: {e}"))?;
        let mut command = Command::new(exe);
        let config = self
            .config
            .as_ref()
            .map(|c| std::path::absolute(c).unwrap_or(c.clone()));
        command.args(
            arguments(launch, &state_dir, config.as_ref())
                .map_err(|e| format!("could not build the executor command line: {e}"))?,
        );
        command
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(errors)
            .current_dir(&launch.workdir);
        no_window(&mut command);
        let child = command
            .spawn()
            .map_err(|e| format!("could not start the executor: {e}"))?;
        Ok(Box::new(ExecutorChild {
            child,
            events: paths::events_path(&self.state_dir, &launch.run_id),
            stop_file: run_dir.join(crate::desktop_cmd::STOP_FILE),
            asked_to_stop: None,
            ended: false,
        }))
    }

    fn stop_run(&self, run_id: &str) {
        let run_dir = paths::run_dir(&self.state_dir, run_id);
        if run_dir.is_dir() {
            let _ = fs::write(run_dir.join(crate::desktop_cmd::STOP_FILE), "");
        }
    }

    fn executor_model(
        &self,
        spec: &str,
    ) -> Result<Box<dyn makingrest_models::ModelProvider>, String> {
        crate::build_executor(spec, &self.models, 0)
    }

    fn planner_model(&self, spec: &str) -> Result<makingrest_core::parallel::PlannerModel, String> {
        crate::build_planner(spec, &self.models)
    }
}

/// The command line that starts `launch` as a run of its own.
fn arguments(
    launch: &ExecutorLaunch,
    state_dir: &std::path::Path,
    config: Option<&PathBuf>,
) -> Result<Vec<std::ffi::OsString>, String> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "run".into(),
        "--quiet".into(),
        "--no-executor".into(),
        "--no-default-checks".into(),
        "--no-allow-control".into(),
        "--goal".into(),
        launch.goal.clone().into(),
        "--workdir".into(),
        launch.workdir.clone().into(),
        "--max-steps".into(),
        launch.max_steps.to_string().into(),
        "--max-time".into(),
        format!("{}s", launch.max_secs).into(),
        "--project".into(),
        launch.project.clone().into(),
        "--state-dir".into(),
        state_dir.into(),
        "--run-id".into(),
        launch.run_id.clone().into(),
        "--executor-of".into(),
        launch.parent_run.clone().into(),
        "--executor-number".into(),
        launch.number.to_string().into(),
    ];
    for check in &launch.checks {
        args.push("--verify".into());
        args.push(check.clone().into());
    }
    if let Some(model) = &launch.executor_spec {
        args.push("--model".into());
        args.push(model.clone().into());
    }
    if let Some(planner) = &launch.planner_spec {
        args.push("--planner".into());
        args.push(planner.clone().into());
    }
    if let Some(mode) = &launch.workbench_mode {
        args.push("--mode".into());
        args.push(mode.as_str().into());
    }
    if let Some(game) = &launch.game_id {
        args.push("--game".into());
        args.push(game.clone().into());
    }
    if let Some(dir) = &launch.game_dir {
        args.push("--game-dir".into());
        args.push(dir.clone().into_os_string());
    }
    if let Some(template) = &launch.menu_template_snapshot {
        args.push("--menu-template".into());
        args.push(template.clone().into_os_string());
    } else if let Some(template) = &launch.menu_template {
        args.push("--menu-template".into());
        args.push(template.clone().into());
    }
    if let Some(profile) = &launch.profile {
        args.push("--workbench-profile".into());
        args.push(
            serde_json::to_string(profile)
                .map_err(|e| format!("could not encode the tool profile: {e}"))?
                .into(),
        );
    }
    if launch.workbench_mode.is_none() && launch.profile.is_none() {
        args.push("--no-workbench".into());
    }
    if launch.compact_at > 0 {
        args.push("--compact-at".into());
        args.push(launch.compact_at.to_string().into());
    }
    for path in &launch.keep_out {
        args.push("--keep-out".into());
        args.push(path.clone().into());
    }
    for path in &launch.owns {
        args.push("--owns".into());
        args.push(path.clone().into());
    }
    if let Some(config) = config {
        args.push("--config".into());
        args.push(config.clone().into());
    }
    Ok(args)
}

/// Keeps a console window from opening for each executor when the app starts the run.
fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

struct ExecutorChild {
    child: Child,
    events: PathBuf,
    stop_file: PathBuf,
    asked_to_stop: Option<Instant>,
    ended: bool,
}

impl ExecutorProcess for ExecutorChild {
    fn events_path(&self) -> PathBuf {
        self.events.clone()
    }

    fn finished(&mut self) -> bool {
        if self.ended {
            return true;
        }
        if self
            .asked_to_stop
            .is_some_and(|at| at.elapsed() > STOP_GRACE)
        {
            let _ = self.child.kill();
        }
        self.ended = !matches!(self.child.try_wait(), Ok(None));
        self.ended
    }

    fn stop(&mut self) {
        let _ = fs::write(&self.stop_file, "");
        self.asked_to_stop.get_or_insert_with(Instant::now);
    }
}

impl Drop for ExecutorChild {
    /// A planner that ends early, on an error, takes its executors with it.
    fn drop(&mut self) {
        if !self.finished() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_executor_gets_its_own_run_with_the_planner_to_ask() {
        let launch = ExecutorLaunch {
            run_id: "r1-x2".into(),
            number: 2,
            parent_run: "r1".into(),
            goal: "Write \"a.txt\"\nwith two lines".into(),
            checks: vec!["test -f a.txt".into()],
            max_steps: 12,
            max_secs: 600,
            workdir: PathBuf::from("trees/x2"),
            executor_spec: Some("openrouter:small".into()),
            planner_spec: Some("openrouter:big".into()),
            project: "demo".into(),
            workbench_mode: Some(makingrest_wbcore::Mode::Dma),
            game_id: Some("game-1".into()),
            game_dir: Some(PathBuf::from("D:/Games/Demo")),
            menu_template: Some("default".into()),
            menu_template_snapshot: Some(PathBuf::from("runs/planner/workbench/menu.json")),
            profile: Some(makingrest_wbcore::resolve(
                &makingrest_wbcore::ProfileInputs {
                    mode: makingrest_wbcore::Mode::Dma,
                    ..makingrest_wbcore::ProfileInputs::default()
                },
            )),
            compact_at: 64_000,
            keep_out: vec!["report.py".into()],
            owns: vec!["calc.py".into()],
        };
        let args: Vec<String> = arguments(&launch, std::path::Path::new("state"), None)
            .unwrap()
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let after = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(args[0], "run");
        assert_eq!(after("--goal"), launch.goal);
        assert_eq!(after("--verify"), "test -f a.txt");
        assert_eq!(after("--model"), "openrouter:small");
        assert_eq!(after("--planner"), "openrouter:big");
        assert_eq!(after("--run-id"), "r1-x2");
        assert_eq!(after("--executor-of"), "r1");
        assert_eq!(after("--keep-out"), "report.py");
        assert_eq!(after("--owns"), "calc.py");
        assert_eq!(after("--max-time"), "600s");
        assert_eq!(after("--compact-at"), "64000");
        assert!(args.contains(&"--no-executor".to_string()));
        assert!(!args.contains(&"--config".to_string()));
        assert_eq!(after("--mode"), "dma");
        assert_eq!(after("--game"), "game-1");
        assert_eq!(after("--game-dir"), "D:/Games/Demo");
        assert_eq!(after("--menu-template"), "runs/planner/workbench/menu.json");
        assert!(args.contains(&"--workbench-profile".to_string()));
        assert!(!args.contains(&"--no-workbench".to_string()));
        assert!(!args.contains(&"--re".to_string()));
        assert!(!args.contains(&"--no-re".to_string()));
        let profile_arg = after("--workbench-profile");
        let profile: makingrest_wbcore::ToolProfile = serde_json::from_str(&profile_arg).unwrap();
        assert_eq!(profile.mode, makingrest_wbcore::Mode::Dma);
    }
}
