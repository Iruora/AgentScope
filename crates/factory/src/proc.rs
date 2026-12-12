//! Child processes that can be stopped with everything they started.
//!
//! A verify command such as `cargo test`, or a harness, starts its own
//! children. Killing only the direct child leaves those running and holding
//! the output pipes open, so a time limit would never end. Each child gets
//! its own process group (Unix) and the whole tree is killed (Unix and
//! Windows).

use std::process::{Child, Command};

pub fn own_group(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

pub fn kill_tree(child: &mut Child) {
    let pid = child.id().to_string();
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .status();
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid])
        .status();
    let _ = child.kill();
}
