//! What a panic may print.
//!
//! Rust's own panic hook writes the panic's message to the process's
//! standard error, whether or not the panic is caught. That write passes
//! neither the Redactor nor `output::sanitize`, and the message of a panic
//! in a reader can quote the text it was reading: slicing a string off a
//! character boundary quotes up to 256 bytes of the string. The readers of
//! exported items catch their panics so that one item costs one record
//! (`caught`); the hook `install` sets makes those panics print nothing,
//! and any other print one line of fixed text with the place in this
//! program's source, never the message. Two panics at once, one while
//! the other unwinds, end the process, and Rust may then print a line of
//! its own.

use std::cell::Cell;
use std::io::Write;
use std::panic::{catch_unwind, PanicHookInfo, UnwindSafe};

thread_local! {
    /// How many `caught` calls this thread is inside.
    static CATCHING: Cell<usize> = const { Cell::new(0) };
}

/// Lowers `CATCHING` when `caught` ends, by return or by unwinding.
struct Catching;

impl Catching {
    fn begin() -> Self {
        CATCHING.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for Catching {
    fn drop(&mut self) {
        CATCHING.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Runs `work` and catches its panic, as `std::panic::catch_unwind` does.
/// Under the hook of `install`, a panic inside it prints nothing: the
/// caller reports the item it could not read.
pub fn caught<R>(work: impl FnOnce() -> R + UnwindSafe) -> std::thread::Result<R> {
    let _catching = Catching::begin();
    catch_unwind(work)
}

/// The one line a panic prints, or `None` inside `caught`. It holds the
/// source file's name and the line, never the panic's message, and not
/// the file's path, which is the build machine's.
fn line(info: &PanicHookInfo<'_>) -> Option<String> {
    if CATCHING.with(Cell::get) > 0 {
        return None;
    }
    Some(match info.location() {
        Some(location) => format!(
            "Error: purview stopped on an internal error at {}:{}; this is a bug, please report it",
            location
                .file()
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default(),
            location.line()
        ),
        None => "Error: purview stopped on an internal error; this is a bug, please report it"
            .to_owned(),
    })
}

/// Replaces Rust's panic hook for the life of the process. `main` calls
/// it once, before anything else runs.
pub fn install() {
    std::panic::set_hook(Box::new(|info| {
        if let Some(line) = line(info) {
            // The only write to the process's own stderr outside `Env`:
            // a panic has no `Env`, and the line holds no text read from
            // a file or the tenant.
            let _ = writeln!(std::io::stderr(), "{line}");
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A panic caught any other way would print under `install`'s hook.
    #[test]
    fn only_this_module_catches_a_panic() {
        fn scan(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    scan(&path, found);
                } else if path.extension().is_some_and(|kind| kind == "rs")
                    && !path.ends_with("panics.rs")
                    && std::fs::read_to_string(&path)
                        .unwrap()
                        .contains(concat!("catch_", "unwind"))
                {
                    found.push(path.display().to_string());
                }
            }
        }
        let mut found = Vec::new();
        scan(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(found.is_empty(), "use panics::caught in {found:?}");
    }

    type Hook = Arc<dyn Fn(&PanicHookInfo<'_>) + Send + Sync>;

    /// Puts the hook that was set before the test back, however it ends.
    struct Restore(Option<Hook>);

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(before) = self.0.take() {
                std::panic::set_hook(Box::new(move |info| before(info)));
            }
        }
    }

    thread_local! {
        /// Set on the one thread whose panics the test records.
        static RECORDED: Cell<bool> = const { Cell::new(false) };
    }

    /// One test, since the hook is the whole process's: a caught panic
    /// gives no line, one that is not caught gives the fixed line with no
    /// word of its message, and `caught` nests. A panic of any other
    /// thread, which another test may raise meanwhile, goes to the hook
    /// that was set before.
    #[test]
    fn a_caught_panic_prints_nothing_and_any_other_never_its_message() {
        const SECRET: &str = "text-read-from-an-item";
        let lines: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let seen = Arc::clone(&lines);
        let before: Hook = Arc::from(std::panic::take_hook());
        let _restore = Restore(Some(Arc::clone(&before)));
        std::panic::set_hook(Box::new(move |info| {
            if RECORDED.with(Cell::get) {
                seen.lock().unwrap().push(line(info));
            } else {
                before(info);
            }
        }));
        let run = std::thread::spawn(|| {
            RECORDED.with(|recorded| recorded.set(true));
            assert!(caught(|| panic!("{SECRET}")).is_err());
            assert!(caught(|| {
                let _ = caught(|| panic!("{SECRET}"));
                panic!("{SECRET}")
            })
            .is_err());
            assert_eq!(caught(|| 7).ok(), Some(7));
            panic!("{SECRET}");
        })
        .join();
        assert!(run.is_err());
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[..3].iter().all(Option::is_none), "{lines:?}");
        let last = lines[3].as_deref().unwrap();
        assert!(last.starts_with("Error: purview stopped on an internal error at "));
        assert!(last.contains(" at panics.rs:"), "{last}");
        assert!(!last.contains(SECRET), "{last}");
    }
}
