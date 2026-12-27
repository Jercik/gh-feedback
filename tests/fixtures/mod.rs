use anyhow::{Result, bail};
use std::process::{Child, Output};
use std::time::Duration;
use wait_timeout::ChildExt;

pub mod terminal;

pub fn finish(mut child: Child) -> Result<Output> {
    if child.wait_timeout(Duration::from_secs(10))?.is_none() {
        child.kill()?;
        child.wait()?;
        bail!("Child process did not exit before the timeout");
    }
    Ok(child.wait_with_output()?)
}
