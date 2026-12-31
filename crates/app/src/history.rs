//! Browser-style back/forward over visited tabs.

/// Visits in order; `at` is the current one. Generic so it can be tested without GPUI.
pub struct History<T> {
    visits: Vec<T>,
    at: usize,
}

const LIMIT: usize = 200;

impl<T: PartialEq + Copy> History<T> {
    pub fn new() -> Self {
        Self { visits: Vec::new(), at: 0 }
    }

    /// A new visit drops the forward entries, as in a browser. Revisiting the current
    /// entry is a no-op.
    pub fn visit(&mut self, item: T) {
        if self.visits.get(self.at) == Some(&item) {
            return;
        }
        self.visits.truncate(self.at + 1);
        self.visits.push(item);
        if self.visits.len() > LIMIT {
            self.visits.remove(0);
        }
        self.at = self.visits.len() - 1;
    }

    /// Step back (`dir` < 0) or forward (> 0) to the nearest entry that `is_open` and
    /// is not `current`; closed ones are skipped. `None` at either end.
    pub fn step(&mut self, dir: isize, current: Option<T>, is_open: impl Fn(T) -> bool) -> Option<T> {
        let mut at = self.at as isize;
        loop {
            at += dir.signum();
            let item = *usize::try_from(at).ok().and_then(|i| self.visits.get(i))?;
            if Some(item) != current && is_open(item) {
                self.at = at as usize;
                return Some(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::History;

    #[test]
    fn back_forward_and_branching() {
        let mut h = History::new();
        for t in [1, 2, 3] {
            h.visit(t);
        }
        let open = |_| true;
        assert_eq!(h.step(-1, Some(3), open), Some(2));
        assert_eq!(h.step(-1, Some(2), open), Some(1));
        assert_eq!(h.step(-1, Some(1), open), None);
        assert_eq!(h.step(1, Some(1), open), Some(2));
        // A new visit from the middle drops 3 from the forward list.
        h.visit(4);
        assert_eq!(h.step(1, Some(4), open), None);
        assert_eq!(h.step(-1, Some(4), open), Some(2));
    }

    #[test]
    fn skips_closed_and_current() {
        let mut h = History::new();
        for t in [1, 2, 1, 3] {
            h.visit(t);
        }
        // 2 was closed; 1 is shown twice in a row after skipping it.
        assert_eq!(h.step(-1, Some(3), |t| t != 2), Some(1));
        assert_eq!(h.step(-1, Some(1), |t| t != 2), None);
    }
}
