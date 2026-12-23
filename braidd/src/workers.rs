//! Chooses the worker for each copy of a fork, and chooses again when a worker can't take one.

use virtax::NodeName;

/// The workers that copies of one fork can go to.
pub struct Workers {
    /// Its name, how many processors it has, and how many machines of this fork it has.
    left: Vec<(NodeName, u64, u64)>,
    home: Option<NodeName>,
}

/// Where a copy goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub on: NodeName,
    /// Whether it is the one that may stay there for the next fork.
    pub stays: bool,
}

impl Workers {
    /// Each worker with its number of processors. The program itself is on `home`.
    pub fn new(all: Vec<(NodeName, u64)>, home: Option<NodeName>) -> Self {
        let left = all.into_iter().map(|(name, cpus)| (name.clone(), cpus, u64::from(Some(name) == home)));
        Self { left: left.collect(), home }
    }

    /// The worker that has the most processors for every machine of this fork. Of equals it is the first.
    /// There is none once all have been given up.
    pub fn choose(&mut self) -> Option<Place> {
        // The fewest machines for each processor, compared as whole numbers.
        let best = self.left.iter_mut().min_by(|a, b| ((a.2 + 1) * b.1).cmp(&((b.2 + 1) * a.1)))?;
        best.2 += 1;
        Some(Place { on: best.0.clone(), stays: best.2 == 1 && Some(&best.0) != self.home.as_ref() })
    }

    /// Copies go there only if no other worker takes them.
    pub fn avoid(&mut self, worker: &NodeName) {
        self.left.iter_mut().filter(|it| it.0 == *worker).for_each(|it| it.2 += 1_000_000);
    }

    /// Whether there is another worker to turn to when the one that was chosen can't take a copy.
    pub fn has_others(&self) -> bool {
        self.left.len() > 1
    }

    /// No more copies go there.
    pub fn give_up(&mut self, worker: &NodeName) {
        self.left.retain(|it| it.0 != *worker);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workers(all: &[(&str, u64)], home: &str) -> Workers {
        let all = all.iter().map(|(name, cpus)| (NodeName::from(*name), *cpus)).collect();
        Workers::new(all, Some(NodeName::from(home)))
    }

    fn next(from: &mut Workers, copies: usize) -> Vec<String> {
        let places = std::iter::from_fn(|| from.choose()).take(copies);
        places.map(|it| format!("{}{}", it.on, if it.stays { "*" } else { "" })).collect()
    }

    #[test]
    fn copies_go_where_most_processors_are_free() {
        assert_eq!(next(&mut workers(&[("a", 2), ("b", 2), ("c", 2)], "a"), 2), ["b*", "c*"]);
        assert_eq!(next(&mut workers(&[("a", 2), ("b", 2), ("c", 2)], "a"), 5), ["b*", "c*", "a", "b", "c"]);
        assert_eq!(next(&mut workers(&[("a", 2), ("b", 6)], "a"), 6), ["b*", "b", "b", "b", "b", "a"]);
    }

    #[test]
    fn a_worker_to_avoid_is_the_last_resort() {
        let mut all = workers(&[("a", 2), ("b", 8), ("c", 2)], "a");
        all.avoid(&NodeName::from("b"));
        assert_eq!(next(&mut all, 4), ["c*", "a", "c", "a"]);
        all.give_up(&NodeName::from("a"));
        assert!(all.has_others());
        all.give_up(&NodeName::from("c"));
        assert!(!all.has_others());
        assert_eq!(next(&mut all, 1), ["b"]);
    }

    #[test]
    fn on_the_programs_own_worker_no_copy_stays() {
        assert_eq!(next(&mut workers(&[("a", 4)], "a"), 3), ["a", "a", "a"]);
        // It may take no more machines, and still the program is there.
        assert_eq!(next(&mut workers(&[("b", 2)], "a"), 2), ["b*", "b"]);
    }

    #[test]
    fn a_worker_that_was_given_up_gets_no_more_copies() {
        let mut all = workers(&[("a", 2), ("b", 2), ("c", 2)], "a");
        assert_eq!(next(&mut all, 2), ["b*", "c*"]);
        all.give_up(&NodeName::from("c"));
        all.give_up(&NodeName::from("c"));
        // The copy that was on c goes elsewhere, and so do all after it.
        assert_eq!(next(&mut all, 3), ["a", "b", "a"]);
        all.give_up(&NodeName::from("b"));
        assert_eq!(next(&mut all, 2), ["a", "a"]);
        all.give_up(&NodeName::from("a"));
        assert_eq!(all.choose(), None);
    }

    #[test]
    fn without_workers_there_is_no_place() {
        assert_eq!(workers(&[], "a").choose(), None);
    }
}
