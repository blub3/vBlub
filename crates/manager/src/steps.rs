//! Work with several steps calls [`step`] between them, so that tests can end it
//! anywhere, as if the manager was killed.

#[cfg(not(test))]
pub fn step() -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    static LEFT: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

#[cfg(test)]
pub fn step() -> Result<(), String> {
    let left = LEFT.get();
    if left == 0 {
        return Err("killed".into());
    }
    LEFT.set(left - 1);
    Ok(())
}

/// Lets `action` end after so many steps.
#[cfg(test)]
pub fn kill_after<T>(steps: u32, action: impl FnOnce() -> T) -> T {
    LEFT.set(steps);
    let result = action();
    LEFT.set(u32::MAX);
    result
}
