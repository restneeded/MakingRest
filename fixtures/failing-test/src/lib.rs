//! Fixture for the Phase 2 exit test. `add` has a bug, so `cargo test` fails until the
//! agent fixes it.

pub fn add(a: i32, b: i32) -> i32 {
    a - b
}

#[cfg(test)]
mod tests {
    use super::add;

    #[test]
    fn test_adds() {
        assert_eq!(add(2, 3), 5);
    }
}
