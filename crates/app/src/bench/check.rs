//! `otterbase --bench --check` fails when a number is worse than its limit
//! here, so that a build can notice when the app got slower or larger.

use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

/// The most a measurement may be before the check fails.
pub struct Limit {
    /// As the bench prints it.
    pub name: &'static str,
    pub unit: &'static str,
    /// What docs/ROADMAP.md asks for.
    pub target: f64,
    pub most: f64,
}

const fn limit(name: &'static str, unit: &'static str, target: f64, most: f64) -> Limit {
    Limit {
        name,
        unit,
        target,
        most,
    }
}

/// All limits of the check. They are loose on purpose: machines that build
/// are shared and slow, and most draw without a graphics card. Times get
/// four times their target and the start six, as it also waits for the disk.
/// For frames it is the time the interface thread is busy with one.
pub const LIMITS: &[Limit] = &[
    limit("window usable after", "ms", 300., 1800.),
    limit("first rows on screen", "ms", 50., 200.),
    limit("typing", "ms", 16., 64.),
    limit("scrolling by lines", "ms", 16., 64.),
    limit("jumping anywhere", "ms", 16., 64.),
    limit("diagram, all in view", "ms", 16., 64.),
    limit("diagram, moving a hub", "ms", 16., 64.),
    limit("diagram, going around", "ms", 16., 64.),
    limit("diagram, zooming", "ms", 16., 64.),
    limit("completion, slowest", "ms", 50., 200.),
    limit("search by name, slowest", "ms", 50., 200.),
    limit("typing, long script", "ms", 16., 64.),
    limit("the same, with checks", "ms", 16., 64.),
];

/// The memory hardly depends on how fast the machine is, so its limit is
/// close to what is measured: 185 to 189 MB on 2026-12-29, which is over the
/// target. Lower it when that number goes down.
pub const MEMORY: Limit = limit("memory, connected idle", "MB", 150., 210.);

/// The same where the processor draws. The graphics library then compiles its
/// drawing code inside the program: 267 MB on 2026-12-29.
pub const MEMORY_IN_SOFTWARE: Limit = limit("memory, connected idle", "MB", 150., 320.);

const _: () = assert!(MEMORY.most > MEMORY.target && MEMORY_IN_SOFTWARE.most > MEMORY.most);

static MEASURED: Mutex<Vec<(String, f64)>> = Mutex::new(Vec::new());
static FAILED: AtomicBool = AtomicBool::new(false);

/// Whether the run was started with `--check`.
pub fn is_wanted() -> bool {
    std::env::args().any(|arg| arg == "--check")
}

/// Keeps a number for the check. The name is the one of its limit.
pub fn note(name: &str, value: f64) {
    let mut measured = MEASURED.lock().unwrap_or_else(PoisonError::into_inner);
    measured.push((name.to_owned(), value));
}

/// Compares what was noted with the limits and prints how it went. `stopped`
/// is why the bench ended early, if it did. `in_software` says that no
/// graphics card draws the window.
pub fn finish(stopped: Option<&str>, in_software: bool) {
    let measured = MEASURED.lock().unwrap_or_else(PoisonError::into_inner);
    let memory = match in_software {
        true => MEMORY_IN_SOFTWARE,
        false => MEMORY,
    };
    let mut failures = failures(&measured, LIMITS);
    failures.extend(self::failures(&measured, &[memory]));
    if let Some(stopped) = stopped {
        failures.insert(0, format!("the bench stopped: {stopped}"));
    }
    if failures.is_empty() {
        println!(
            "check passed: {} numbers within their limits",
            LIMITS.len() + 1
        );
        return;
    }
    println!("check failed:");
    for failure in &failures {
        println!("  {failure}");
    }
    FAILED.store(true, Ordering::Release);
}

/// Whether [`finish`] found something. The program then ends with a failure.
pub fn has_failed() -> bool {
    FAILED.load(Ordering::Acquire)
}

/// What is wrong with the measurements, one line for each limit that isn't
/// met. A number that is missing is wrong too: nobody knows how it would be.
pub fn failures(measured: &[(String, f64)], limits: &[Limit]) -> Vec<String> {
    let mut failures = Vec::new();
    for limit in limits {
        let Limit { name, unit, .. } = limit;
        // A number that was measured more than once counts with its worst.
        let values = measured.iter().filter(|(of, _)| of == name);
        let worst = values.map(|(_, value)| *value).reduce(f64::max);
        match worst {
            None => failures.push(format!("{name}: not measured")),
            Some(value) if !value.is_finite() => {
                failures.push(format!("{name}: not a number"));
            }
            Some(value) if value > limit.most => failures.push(format!(
                "{name}: {value:.1} {unit}, the limit is {:.0} {unit} and the target {:.0} {unit}",
                limit.most, limit.target
            )),
            Some(_) => {}
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &[Limit] = &[
        limit("start", "ms", 300., 1800.),
        limit("memory", "MB", 150., 165.),
    ];

    fn measured(numbers: &[(&str, f64)]) -> Vec<(String, f64)> {
        let numbers = numbers.iter();
        numbers
            .map(|(name, value)| ((*name).to_owned(), *value))
            .collect()
    }

    #[test]
    fn passes_up_to_the_limit() {
        let numbers = measured(&[("start", 1800.), ("memory", 120.), ("other", 1e9)]);
        assert_eq!(failures(&numbers, TWO), Vec::<String>::new());
    }

    #[test]
    fn names_what_is_over_its_limit() {
        let numbers = measured(&[("start", 250.), ("memory", 165.1)]);
        assert_eq!(
            failures(&numbers, TWO),
            ["memory: 165.1 MB, the limit is 165 MB and the target 150 MB"]
        );
    }

    #[test]
    fn the_worst_of_several_counts() {
        let numbers = measured(&[("start", 100.), ("start", 2000.), ("memory", 100.)]);
        assert_eq!(
            failures(&numbers, TWO),
            ["start: 2000.0 ms, the limit is 1800 ms and the target 300 ms"]
        );
    }

    #[test]
    fn what_is_missing_fails() {
        let numbers = measured(&[("memory", f64::NAN)]);
        assert_eq!(
            failures(&numbers, TWO),
            ["start: not measured", "memory: not a number"]
        );
    }

    #[test]
    fn limits_are_looser_than_targets_and_named_once() {
        for (ix, limit) in LIMITS.iter().enumerate() {
            assert!(limit.most > limit.target, "{}", limit.name);
            let twice = LIMITS[..ix].iter().any(|other| other.name == limit.name);
            assert!(!twice && limit.name != MEMORY.name, "{}", limit.name);
        }
    }
}
