//! Keep this Mac awake while a job needs it. Whisk does this at both ends of a
//! connection, because nobody may be using the other Mac.
#[cfg(target_os = "macos")]
use std::process::{Child, Command, Stdio};

/// `caffeinate`, running until this is dropped. A closed lid still wins.
#[derive(Debug)]
pub(crate) struct Awake {
    #[cfg(target_os = "macos")]
    caffeinate: Option<Child>,
}

impl Awake {
    /// A job goes ahead even if `caffeinate` cannot start.
    pub(crate) fn begin() -> Self {
        Self {
            // -i holds on battery too, and -s also covers a Mac that woke only
            // for the network. With -w it ends even if Whisk is killed. It must
            // not hold on to the pipes of an SSH session.
            #[cfg(target_os = "macos")]
            caffeinate: Command::new("/usr/bin/caffeinate")
                .args(["-i", "-s", "-w", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok(),
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(caffeinate) = &mut self.caffeinate {
            let _ = caffeinate.kill();
            let _ = caffeinate.wait();
        }
    }
}

#[test]
#[cfg(target_os = "macos")]
fn this_mac_stays_awake_until_the_job_ends() {
    let held = |id: u32| {
        let report = Command::new("/usr/bin/pmset")
            .args(["-g", "assertions"])
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&report.stdout).into_owned();
        let owner = format!("pid {id}(caffeinate)");
        let held = |kind| {
            report
                .lines()
                .any(|l| l.contains(&owner) && l.contains(kind))
        };
        held("PreventUserIdleSystemSleep") && held("PreventSystemSleep")
    };
    let awake = Awake::begin();
    let id = awake.caffeinate.as_ref().unwrap().id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !held(id) {
        assert!(std::time::Instant::now() < deadline);
    }
    drop(awake);
    assert!(!held(id));
}
