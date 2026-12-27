//! One dialog at a time: the request on screen, and the ones behind it.

use std::collections::VecDeque;

/// More waiting requests than this and new ones are refused.
const MAX_WAITING: usize = 16;
/// Cancellations remembered for requests that have not arrived yet.
const MAX_EARLY: usize = 16;

/// What to do with a request that just arrived.
#[derive(Debug, PartialEq)]
pub enum Begin<T> {
    /// Nothing is on screen: show this one.
    Show(T),
    Queued,
    /// It was cancelled already.
    Cancelled(T),
    Refused(T, Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A request with the same cookie is on screen or waiting.
    Duplicate,
    /// Too many are waiting.
    Full,
}

#[derive(Debug, PartialEq)]
pub enum Cancel<T> {
    /// The one on screen. Close it, then call [`Queue::next`].
    Active,
    Waiting(T),
    Unknown,
}

pub struct Queue<T> {
    active: Option<String>,
    waiting: VecDeque<(String, T)>,
    /// D-Bus calls run as separate tasks, so a cancellation can overtake the
    /// request it cancels. Cookies are never reused, so remembering is safe.
    early: VecDeque<String>,
}

impl<T> Queue<T> {
    pub fn new() -> Self {
        Self {
            active: None,
            waiting: VecDeque::new(),
            early: VecDeque::new(),
        }
    }

    pub fn begin(&mut self, cookie: &str, item: T) -> Begin<T> {
        if let Some(i) = self.early.iter().position(|c| c == cookie) {
            self.early.remove(i);
            return Begin::Cancelled(item);
        }
        let known =
            self.active.as_deref() == Some(cookie) || self.waiting.iter().any(|(c, _)| c == cookie);
        if known {
            return Begin::Refused(item, Refusal::Duplicate);
        }
        if self.waiting.len() >= MAX_WAITING {
            return Begin::Refused(item, Refusal::Full);
        }
        if self.active.is_some() {
            self.waiting.push_back((cookie.to_owned(), item));
            return Begin::Queued;
        }
        self.active = Some(cookie.to_owned());
        Begin::Show(item)
    }

    pub fn cancel(&mut self, cookie: &str) -> Cancel<T> {
        if self.active.as_deref() == Some(cookie) {
            return Cancel::Active;
        }
        if let Some(i) = self.waiting.iter().position(|(c, _)| c == cookie)
            && let Some((_, item)) = self.waiting.remove(i)
        {
            return Cancel::Waiting(item);
        }
        if self.early.len() >= MAX_EARLY {
            self.early.pop_front();
        }
        self.early.push_back(cookie.to_owned());
        Cancel::Unknown
    }

    /// The one on screen is over; the next to show, if any.
    pub fn next(&mut self) -> Option<T> {
        let (cookie, item) = self.waiting.pop_front().unzip();
        self.active = cookie;
        item
    }

    /// Everything still waiting, for when polkitd or this agent goes away.
    pub fn drain_waiting(&mut self) -> Vec<T> {
        self.waiting.drain(..).map(|(_, item)| item).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_request_waits_for_the_first() {
        let mut q = Queue::new();
        assert_eq!(q.begin("a", 1), Begin::Show(1));
        assert_eq!(q.begin("b", 2), Begin::Queued);
        assert_eq!(q.begin("c", 3), Begin::Queued);
        assert_eq!(q.cancel("b"), Cancel::Waiting(2));
        assert_eq!(q.cancel("a"), Cancel::Active);
        assert_eq!(q.next(), Some(3));
        assert_eq!(q.next(), None);
        assert_eq!(q.begin("d", 4), Begin::Show(4));
    }

    #[test]
    fn a_cancellation_that_overtakes_its_request_still_counts() {
        let mut q = Queue::new();
        assert_eq!(q.cancel("a"), Cancel::Unknown);
        assert_eq!(q.begin("a", 1), Begin::Cancelled(1));
        assert_eq!(q.begin("b", 2), Begin::Show(2));
    }

    #[test]
    fn refuses_a_cookie_in_use_and_a_flood() {
        let mut q = Queue::new();
        assert_eq!(q.begin("a", 0), Begin::Show(0));
        assert_eq!(q.begin("a", 1), Begin::Refused(1, Refusal::Duplicate));
        for i in 0..MAX_WAITING {
            assert_eq!(q.begin(&format!("w{i}"), 2), Begin::Queued);
        }
        assert_eq!(q.begin("more", 3), Begin::Refused(3, Refusal::Full));
    }
}
