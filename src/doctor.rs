use crate::fs_tools;
use crate::runner::{run_batch, run_command, RunOptions};
use anyhow::Result;
use std::time::Instant;

/// Run quick self-checks and micro-benchmarks on macOS.
pub async fn run_doctor() -> Result<()> {
    println!("fastsh-mac doctor (macOS native)");
    println!(
        "Hardware parallelism: {} logical cores",
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    );

    let t0 = Instant::now();
    let single = run_command("echo ok", &RunOptions::default()).await?;
    println!(
        "1. Single shell run (`echo ok`): {} ms (exit={})",
        t0.elapsed().as_millis(),
        single.exit_code
    );

    let t1 = Instant::now();
    let batch_cmds: Vec<String> = (1..=8).map(|i| format!("echo job_{i}")).collect();
    let batch = run_batch(&batch_cmds, &RunOptions::default()).await?;
    println!(
        "2. Parallel run_batch (8 jobs): {} ms ({} completed)",
        t1.elapsed().as_millis(),
        batch.len()
    );

    let t2 = Instant::now();
    let out = fs_tools::outline(".", None, Some(4096))?;
    println!(
        "3. Zero-spawn outline (`.`): {} ms ({} bytes)",
        t2.elapsed().as_millis(),
        out.len()
    );

    println!("Status: OK");
    Ok(())
}
