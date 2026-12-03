use std::time::Duration;

use crate::l7::response::LocalResponse;

#[allow(clippy::large_enum_variant)]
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

    #[inline]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Respond(_))
    }

    #[inline]
    pub fn is_delay(&self) -> bool {
        matches!(self, Self::Delay { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_variants() {
        assert!(Action::Continue.is_continue());
        let resp = Action::respond(LocalResponse::empty(403));
        assert!(resp.is_terminal());
        let delayed = Action::delay(Duration::from_millis(50), Action::Continue);
        assert!(delayed.is_delay());
    }
}
