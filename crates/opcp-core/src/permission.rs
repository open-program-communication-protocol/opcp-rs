//! Permissions (core, "Permissions").
//!
//! The receiver decides, for each program of a sender and each operation,
//! whether to allow it, deny it or ask the user. When the user has not
//! decided otherwise, it applies the defaults of the core, or a stricter
//! decision; a profile determines whether a sender is of the same user and
//! not confined.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::port::Op;

/// A decision, from least to most strict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    /// The stricter of the two.
    pub fn and(self, other: Decision) -> Decision {
        self.max(other)
    }
}

/// The default of the core. To a sender of the same user that the profile
/// determines is not confined, every operation is allowed. To any other,
/// `describe`, `targets` and `deliver` are allowed, and each program
/// operation asks the user. `read_only` does not change it.
pub fn default_decision(same_user_unconfined: bool, op: &Op<'_>) -> Decision {
    match op {
        _ if same_user_unconfined => Decision::Allow,
        Op::Describe | Op::Targets | Op::Deliver => Decision::Allow,
        Op::Call(_) => Decision::Ask,
    }
}

/// The answers of the user, kept for each sender and operation so that a
/// sender cannot make the receiver ask again and again. The sender is a key
/// that the profile gives, such as its program; a sender without one is
/// asked every time.
#[derive(Debug, Default)]
pub struct Answers {
    kept: Mutex<HashMap<(String, String), bool>>,
}

impl Answers {
    pub fn get(&self, sender: &str, op: &Op<'_>) -> Option<bool> {
        let kept = self.kept.lock().expect("answers poisoned");
        kept.get(&(sender.to_owned(), op.key())).copied()
    }
    pub fn keep(&self, sender: &str, op: &Op<'_>, allowed: bool) {
        let mut kept = self.kept.lock().expect("answers poisoned");
        kept.insert((sender.to_owned(), op.key()), allowed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::name::Name;

    #[test]
    fn defaults() {
        let name = Name::new("export").unwrap();
        let ops = [Op::Describe, Op::Targets, Op::Deliver, Op::Call(&name)];
        for op in &ops {
            assert_eq!(default_decision(true, op), Decision::Allow);
        }
        for op in &ops[..3] {
            assert_eq!(default_decision(false, op), Decision::Allow);
        }
        assert_eq!(default_decision(false, &ops[3]), Decision::Ask);
    }

    #[test]
    fn only_stricter() {
        assert_eq!(Decision::Allow.and(Decision::Ask), Decision::Ask);
        assert_eq!(Decision::Ask.and(Decision::Allow), Decision::Ask);
        assert_eq!(Decision::Deny.and(Decision::Allow), Decision::Deny);
        assert_eq!(Decision::Ask.and(Decision::Deny), Decision::Deny);
    }

    #[test]
    fn answers_by_sender_and_operation() {
        let (a, b) = (Name::new("a").unwrap(), Name::new("b").unwrap());
        let answers = Answers::default();
        assert_eq!(answers.get("org.example.X", &Op::Call(&a)), None);
        answers.keep("org.example.X", &Op::Call(&a), true);
        assert_eq!(answers.get("org.example.X", &Op::Call(&a)), Some(true));
        assert_eq!(answers.get("org.example.X", &Op::Call(&b)), None);
        assert_eq!(answers.get("org.example.Y", &Op::Call(&a)), None);
    }
}
