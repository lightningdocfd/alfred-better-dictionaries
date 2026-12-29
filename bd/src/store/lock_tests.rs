//! Contention on the job locks.
use super::*;

#[test]
fn a_starting_job_outlasts_a_lookups_probe() {
    let data =
        DataDir::create(std::env::temp_dir().join(format!("bd-probe-{}", uuid::Uuid::new_v4())))
            .unwrap();
    // what `is_running` holds for an instant, held long enough that the job is sure to meet it
    let probe = try_lock_exclusive(&Job::Setup.lock_path(&data))
        .unwrap()
        .unwrap();
    let prober = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(25));
        drop(probe);
    });
    assert!(Job::Setup.acquire(&data).unwrap().is_some());
    prober.join().unwrap();
    std::fs::remove_dir_all(data.path()).unwrap();
}
