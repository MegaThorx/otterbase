//! The only test in its program, because it stops every job there is.

use std::{thread, time::Duration};

use otterbase_core::transfer::{Running, stop_all};

#[test]
fn jobs_clean_up_before_the_program_ends() {
    let folder = tempfile::tempdir().unwrap();
    let half = folder.path().join("half");
    std::fs::write(&half, "").unwrap();
    let path = half.clone();
    let job = Running::start(move |control| {
        let result = control.wait(std::future::pending::<()>());
        thread::sleep(Duration::from_millis(50));
        std::fs::remove_file(path).unwrap();
        result
    });
    assert!(stop_all(Duration::from_secs(10)));
    assert!(!half.exists());
    assert!(job.result_blocking().is_err());

    // One that doesn't listen can't hold up the end.
    let deaf = Running::start(|_| {
        thread::sleep(Duration::from_secs(1));
        Ok(())
    });
    assert!(!stop_all(Duration::from_millis(20)));
    drop(deaf);
}
