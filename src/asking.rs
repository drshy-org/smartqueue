//! Asking the processes of a run to end, and ending those that do not.
//!
//! Everybody is asked before anybody is killed, and has the whole grace period
//! from that moment. Whatever somebody starts after being asked is most likely
//! there to clean up, so it is left in peace for as long as there is time.

use std::collections::{HashMap, HashSet};

use crate::ports::Ident;

/// If somebody could not be asked, try again after this.
const AGAIN_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Terms {
    pub deadline_ms: u64,
    pub grace_ms: u64,
    /// Kill whoever is left after that.
    pub force: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Ask,
    Kill,
}

/// Who has been asked to end, and when.
#[derive(Clone, Debug, Default)]
pub struct Asked {
    at_ms: HashMap<Ident, u64>,
    failed_ms: HashMap<Ident, u64>,
}

impl Asked {
    /// What to do now, in the order of `members`, which has the oldest first.
    /// `creators` names, for each member, the member that has created it.
    pub fn next(
        &self,
        members: &[Ident],
        creators: &HashMap<u64, u64>,
        terms: Terms,
        now_ms: u64,
    ) -> Vec<(Ident, Act)> {
        let late = now_ms >= terms.deadline_ms;
        // Those that have been asked, and whatever they have started since.
        let mut informed: HashSet<u64> = self.at_ms.keys().map(|who| who.unique).collect();
        let there: HashSet<u64> = members.iter().map(|who| who.unique).collect();
        let mut acts = Vec::new();
        for who in members {
            let act = if let Some(at_ms) = self.at_ms.get(who) {
                (late && terms.force && now_ms >= at_ms + terms.grace_ms).then_some(Act::Kill)
            } else if creators
                .get(&who.unique)
                .is_some_and(|c| there.contains(c) && informed.contains(c))
            {
                informed.insert(who.unique);
                (late && terms.force).then_some(Act::Kill)
            } else {
                Some(Act::Ask)
            };
            let failed_ms = self.failed_ms.get(who);
            if let Some(act) = act
                && failed_ms.is_none_or(|at| now_ms >= at + AGAIN_MS)
            {
                acts.push((who.clone(), act));
            }
        }
        acts
    }

    /// Whether the signal could be sent.
    pub fn done(&mut self, who: &Ident, act: Act, sent: bool, now_ms: u64) {
        if !sent {
            self.failed_ms.insert(who.clone(), now_ms);
        } else if act == Act::Ask {
            self.at_ms.insert(who.clone(), now_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TERMS: Terms = Terms {
        deadline_ms: 10_000,
        grace_ms: 10_000,
        force: true,
    };

    fn who(unique: u64) -> Ident {
        Ident {
            pid: unique as i32 + 100,
            unique,
        }
    }

    struct Scene {
        asked: Asked,
        creators: HashMap<u64, u64>,
        terms: Terms,
    }

    impl Scene {
        fn new(creators: &[(u64, u64)]) -> Self {
            Scene {
                asked: Asked::default(),
                creators: creators.iter().copied().collect(),
                terms: TERMS,
            }
        }

        fn look(&mut self, members: &[u64], now_ms: u64) -> Vec<(u64, Act)> {
            let members: Vec<_> = members.iter().map(|&u| who(u)).collect();
            let acts = self
                .asked
                .next(&members, &self.creators, self.terms, now_ms);
            for (who, act) in &acts {
                self.asked.done(who, *act, true, now_ms);
            }
            acts.into_iter().map(|(w, act)| (w.unique, act)).collect()
        }
    }

    use Act::{Ask, Kill};

    #[test]
    fn all_are_asked_once_and_killed_in_the_end() {
        let mut scene = Scene::new(&[(2, 1), (3, 1)]);
        assert_eq!(scene.look(&[1, 2, 3], 0), [(1, Ask), (2, Ask), (3, Ask)]);
        assert_eq!(scene.look(&[1, 2, 3], 200), []);
        assert_eq!(scene.look(&[2, 3], 9_999), []);
        assert_eq!(scene.look(&[2], 10_000), [(2, Kill)]);
        assert_eq!(scene.look(&[2], 10_050), [(2, Kill)], "it may take a while");
        scene.terms.force = false;
        assert_eq!(scene.look(&[2], 60_000), []);
    }

    #[test]
    fn whatever_cleans_up_is_left_in_peace_until_time_is_up() {
        let mut scene = Scene::new(&[(2, 1), (3, 2)]);
        assert_eq!(scene.look(&[1], 0), [(1, Ask)]);
        assert_eq!(scene.look(&[1, 2, 3], 200), []);
        assert_eq!(scene.look(&[1, 2, 3], 9_999), []);
        let all = [(1, Kill), (2, Kill), (3, Kill)];
        assert_eq!(scene.look(&[1, 2, 3], 10_000), all);

        // If nobody waits for it any more, it is asked.
        let mut scene = Scene::new(&[(2, 1), (3, 2)]);
        scene.look(&[1], 0);
        assert_eq!(scene.look(&[1, 2, 3], 200), []);
        assert_eq!(scene.look(&[2, 3], 400), [(2, Ask), (3, Ask)]);
    }

    #[test]
    fn whoever_turns_up_late_has_as_much_time_as_the_others() {
        let mut scene = Scene::new(&[]);
        assert_eq!(scene.look(&[1], 0), [(1, Ask)]);
        assert_eq!(scene.look(&[1, 9], 10_000), [(1, Kill), (9, Ask)]);
        assert_eq!(scene.look(&[9], 19_999), []);
        assert_eq!(scene.look(&[9], 20_000), [(9, Kill)]);
    }

    #[test]
    fn whoever_could_not_be_asked_is_asked_again() {
        let mut asked = Asked::default();
        let next = |asked: &Asked, now_ms| asked.next(&[who(1)], &HashMap::new(), TERMS, now_ms);
        assert_eq!(next(&asked, 0), [(who(1), Ask)]);
        asked.done(&who(1), Ask, false, 0);
        assert_eq!(next(&asked, 999), []);
        assert_eq!(
            next(&asked, 11_000),
            [(who(1), Ask)],
            "never killed unasked"
        );
        asked.done(&who(1), Ask, true, 11_000);
        assert_eq!(next(&asked, 21_000), [(who(1), Kill)]);
    }
}
