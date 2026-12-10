use crate::planner::FlashPlan;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct RunResult {
    pub succeeded: bool,
    pub steps_executed: usize,
}

/// Executes a validated `FlashPlan` (or prints exact commands cleanly in `dry_run` mode).
pub fn execute_plan<F>(plan: &FlashPlan, dry_run: bool, mut on_log: F) -> Result<RunResult, String>
where
    F: FnMut(&str),
{
    if plan.has_blockers() {
        return Err("Refusing to execute plan with preflight blockers.".into());
    }

    let mut executed = 0usize;
    for cmd in &plan.commands {
        let rendered = format!("{} {}", cmd.program, cmd.args.join(" "));
        on_log(&format!("==> [{}] {}", cmd.label, rendered));
        if dry_run {
            executed += 1;
            continue;
        }

        let mut child = Command::new(&cmd.program)
            .args(&cmd.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed launching '{}': {e}", cmd.program))?;

        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                on_log(&format!("  {line}"));
            }
        }
        if let Some(stderr) = child.stderr.take() {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                on_log(&format!("  [stderr] {line}"));
            }
        }

        let status = child
            .wait()
            .map_err(|e| format!("Failed waiting on '{}': {e}", cmd.program))?;
        if !status.success() {
            return Err(format!(
                "Step '{}' exited with code {:?}",
                cmd.label,
                status.code()
            ));
        }
        executed += 1;
    }

    Ok(RunResult {
        succeeded: true,
        steps_executed: executed,
    })
}
