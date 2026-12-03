use std::time::Duration;

use crate::l7::response::LocalResponse;

#[derive(Debug)]
pub enum Action {
    Continue,
    Respond(LocalResponse),
    Delay {
        duration: Duration,
        and_then: Box<Action>,
    },
}

impl Action {
    #[inline]
    pub fn respond(response: LocalResponse) -> Self {
        Self::Respond(response)
    }

    #[inline]
    pub fn delay(duration: Duration, and_then: Action) -> Self {
        Self::Delay {
            duration,
            and_then: Box::new(and_then),
        }
    }

    #[inline]
    pub fn is_continue(&self) -> bool {
        matches!(self, Self::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action() {
        assert!(Action::Continue.is_continue());
        assert!(!Action::respond(LocalResponse::empty(403)).is_continue());
        assert!(!Action::delay(Duration::from_millis(50), Action::Continue).is_continue());
    }
}
